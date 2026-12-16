//! Checking for updates beside the system databases, as `checkupdates` of `pacman-contrib` does.

use std::fs::File;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use piko_db::config::PacmanConfig;
use piko_db::repo::freshness::{Comparison, compare};
use piko_db::repo::{RepoDatabase, RepoName};
use piko_db_write::LOCK_FILE;
use piko_net::{Cancel, FreshnessPolicy};
use rustix::fs::{FlockOperation, flock};

use super::refresh::{RefreshFailure, RefreshObserver, RefreshReport, RefreshRequest, refresh};
use super::repositories::{RepositoryOpening, SYNC_DIR, open_repositories, open_repository};
use crate::history::{LastRefresh, last_recorded_refresh};

/// The directory of the copies, below the cache directory of the user.
const USER_DIR: &str = "piko/updates";

/// The file whose `flock` one check holds, inside the directory of the copies.
const RUNNING_FILE: &str = "check.lock";

/// The user's own copies of the repository databases, which a check for updates downloads.
///
/// A refresh of the system databases that no upgrade follows leaves the system open to a
/// partial upgrade: the next `pacman -S` installs a package built against libraries the system
/// does not have yet. So a check that nobody asked an upgrade of writes to copies of its own,
/// which no transaction reads. It needs no root: it reads `pacman.conf` and the keyring, and
/// writes below the cache directory of the user.
///
/// [`UpdateCheck::refresh`] downloads the copies. [`UpdateCheck::open_repositories`] opens each
/// repository with its copy when the copy is newer than the system's database, so a frontend
/// compares the installed packages with the newest database it has.
#[derive(Clone, Debug)]
pub struct UpdateCheck {
    dir: PathBuf,
}

/// Why [`UpdateCheck::refresh`] did not start.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum CheckFailure {
    /// Another check of the same copies runs.
    #[error("another check for updates runs")]
    Running,
    /// The directory of the copies cannot be prepared.
    #[error("cannot prepare {}: {source}", path.display())]
    Directory {
        /// The path that failed.
        path: PathBuf,
        /// Why it failed.
        source: std::io::Error,
    },
    /// The refresh did not start.
    #[error(transparent)]
    Refresh(#[from] RefreshFailure),
}

/// Tells nobody about the downloads.
struct Quiet;

impl RefreshObserver for Quiet {}

impl UpdateCheck {
    /// The copies below `dir`.
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The copies of the user who runs this process: below `$XDG_CACHE_HOME`, or
    /// `$HOME/.cache`. `None` when neither names an absolute path.
    ///
    /// Every frontend of one user then reads the copies that one check downloaded.
    #[must_use]
    pub fn of_user() -> Option<Self> {
        user_dir(std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from), std::env::home_dir())
            .map(Self::new)
    }

    /// The directory of the copies.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Downloads each database `config` registers that a server has newer than its copy, each
    /// checked against its own `SigLevel`.
    ///
    /// A repository that fails does not stop the others, as for [`fn@refresh`]. The date and the
    /// result of each are recorded for [`UpdateCheck::last`]. Nothing is written to the
    /// `LogFile`: the package lists of the system are not synchronized.
    ///
    /// # Errors
    ///
    /// [`CheckFailure::Running`] when another process checks, [`CheckFailure::Directory`] when
    /// the directory cannot be made, and [`CheckFailure::Refresh`] when the refresh does not
    /// start.
    pub fn refresh(
        &self,
        config: &PacmanConfig,
        cancel: &Cancel,
    ) -> Result<RefreshReport, CheckFailure> {
        let _running = self.hold()?;
        let request = RefreshRequest {
            only: &[],
            files: false,
            force: false,
            freshness: FreshnessPolicy::new(SystemTime::now()),
            recording: None,
        };
        Ok(refresh(config, &self.dir, request, cancel, &Quiet)?)
    }

    /// Opens every repository `config` registers, in priority order, as [`open_repositories`]
    /// opens it, each with its copy when the copy is newer than the system's database below
    /// `dbpath`, or when that one cannot be opened.
    ///
    /// The copy is checked against the `SigLevel` of the repository, as the system's is. It is
    /// `None` when there is no copy, when it cannot be opened, and when it is not newer.
    ///
    /// The copies open on a thread of their own, while the system's databases open on this one.
    /// A copy costs as much to open as the database it copies, and only an open copy has a date
    /// to compare.
    #[must_use]
    pub fn open_repositories(
        &self,
        config: &PacmanConfig,
        dbpath: &Path,
    ) -> Vec<(RepositoryOpening, Option<RepoDatabase>)> {
        std::thread::scope(|scope| {
            let copies = std::thread::Builder::new()
                .name("piko-copies".to_owned())
                .spawn_scoped(scope, || self.open_copies(config, dbpath));
            let openings = open_repositories(config, dbpath);
            // With no thread, each copy opens below, after the system's databases.
            let mut copies =
                copies.ok().and_then(|copies| copies.join().ok()).unwrap_or_default().into_iter();
            openings
                .into_iter()
                .map(|opening| {
                    let copy = copies.next().flatten();
                    let copy = self.newer(config, dbpath, &opening, copy);
                    (opening, copy)
                })
                .collect()
        })
    }

    /// The copy of each repository `config` registers, in priority order. `None` for a copy that
    /// cannot be opened, and for one that is the same file as the system's database.
    fn open_copies(&self, config: &PacmanConfig, dbpath: &Path) -> Vec<Option<RepoDatabase>> {
        config
            .registered_repositories()
            .map(|repo| {
                if self.is_the_system_s(dbpath, &repo.name) {
                    return None;
                }
                open_repository(config, &self.dir, &repo.name).ok()
            })
            .collect()
    }

    /// Whether the copy of `repo` is the same file as the system's database below `dbpath`.
    fn is_the_system_s(&self, dbpath: &Path, repo: &RepoName) -> bool {
        let file = Path::new(SYNC_DIR).join(format!("{repo}.db"));
        same_file(&self.dir.join(&file), &dbpath.join(&file))
    }

    /// `copy`, the copy of the repository of `opening`, when it is newer than the system's
    /// database that `opening` opened below `dbpath`, or when that one could not be opened.
    ///
    /// A copy [`UpdateCheck::open_copies`] did not open gets one more try, unless the system's
    /// database opened and is the same file.
    fn newer(
        &self,
        config: &PacmanConfig,
        dbpath: &Path,
        opening: &RepositoryOpening,
        copy: Option<RepoDatabase>,
    ) -> Option<RepoDatabase> {
        let copy = match copy {
            Some(copy) => copy,
            None if opening.database.is_ok() && self.is_the_system_s(dbpath, &opening.name) => {
                return None;
            }
            None => open_repository(config, &self.dir, &opening.name).ok()?,
        };
        let installed = opening.database.as_ref().ok().and_then(RepoDatabase::publication);
        match compare(copy.publication(), installed) {
            Comparison::NoBaseline | Comparison::Newer | Comparison::GainedAuthentication => {
                Some(copy)
            }
            Comparison::Same
            | Comparison::Older
            | Comparison::LostAuthentication
            | Comparison::Undated => None,
        }
    }

    /// The last check, and the repositories it could not check. `None` when none ran.
    #[must_use]
    pub fn last(&self) -> Option<LastRefresh> {
        last_recorded_refresh(&self.dir)
    }

    /// Makes the directory, and holds the `flock` that keeps a second check out until the file
    /// returned is dropped.
    ///
    /// The kernel releases a `flock` when its process ends, whatever the way. So the process
    /// that holds it knows that a `db.lck` still in the directory belongs to a check that was
    /// killed, and removes it. No other tool writes to this directory: this is why the rule
    /// that a `db.lck` is never removed for the user does not apply here.
    fn hold(&self) -> Result<File, CheckFailure> {
        let failed = |path: &Path| {
            let path = path.to_owned();
            move |source| CheckFailure::Directory { path, source }
        };
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.dir)
            .map_err(failed(&self.dir))?;
        let path = self.dir.join(RUNNING_FILE);
        let file = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&path)
            .map_err(failed(&path))?;
        match flock(&file, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => {}
            Err(rustix::io::Errno::WOULDBLOCK) => return Err(CheckFailure::Running),
            Err(error) => return Err(failed(&path)(error.into())),
        }
        let left = self.dir.join(LOCK_FILE);
        match std::fs::remove_file(&left) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(failed(&left)(error)),
            _ => Ok(file),
        }
    }
}

/// The directory of the copies, from the cache directory and the home directory of the user. A
/// relative `$XDG_CACHE_HOME` is ignored, as the XDG base directory specification says.
fn user_dir(cache: Option<PathBuf>, home: Option<PathBuf>) -> Option<PathBuf> {
    cache
        .filter(|path| path.is_absolute())
        .or_else(|| home.filter(|path| path.is_absolute()).map(|home| home.join(".cache")))
        .map(|cache| cache.join(USER_DIR))
}

/// Whether the two databases have the same size and the same date, which a refresh sets to the
/// server's `Last-Modified`. The comparison of two such databases is known without a read.
fn same_file(one: &Path, other: &Path) -> bool {
    let stamp = |path: &Path| {
        let metadata = std::fs::metadata(path).ok()?;
        Some((metadata.len(), metadata.modified().ok()?))
    };
    stamp(one).is_some_and(|one| stamp(other) == Some(one))
}

#[cfg(test)]
#[expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a failing assertion in a test should abort it loudly"
)]
mod tests {
    use piko_db::fixture::RepoFixture;

    use super::*;

    /// A system database path, the copies beside it, and a configuration with one repository.
    struct Setup {
        _dir: tempfile::TempDir,
        dbpath: PathBuf,
        check: UpdateCheck,
        config: PacmanConfig,
    }

    impl Setup {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let conf = dir.path().join("pacman.conf");
            std::fs::write(&conf, "[options]\nSigLevel = Never\n[core]\n").unwrap();
            let dbpath = dir.path().join("db");
            let check = UpdateCheck::new(dir.path().join("cache/piko/updates"));
            for root in [&dbpath, check.dir()] {
                std::fs::create_dir_all(root.join(SYNC_DIR)).unwrap();
            }
            let config = PacmanConfig::open(&conf).unwrap();
            Self { _dir: dir, dbpath, check, config }
        }

        /// Writes `core.db` below `root`, with `foo` at `version`, published at `published`.
        fn write(&self, root: &Path, version: &str, published: u64) {
            let desc = format!(
                "%FILENAME%\nfoo-{version}-any.pkg.tar.zst\n\n%NAME%\nfoo\n\n%BASE%\nfoo\n\n\
                 %VERSION%\n{version}\n\n%DESC%\nfoo\n\n%CSIZE%\n1\n\n%ISIZE%\n1\n\n\
                 %SHA256SUM%\n{}\n\n%URL%\nhttps://example.org\n\n%LICENSE%\nMIT\n\n\
                 %ARCH%\nany\n\n%BUILDDATE%\n1\n\n%PACKAGER%\nFoo <foo@example.org>\n\n",
                "0".repeat(64)
            );
            let fixture = RepoFixture::new();
            let entry = format!("foo-{version}/desc");
            let path = fixture.write_gzip_archive_at(
                "core.db",
                &[(entry.as_str(), desc.as_bytes())],
                published,
            );
            std::fs::copy(path, root.join(SYNC_DIR).join("core.db")).unwrap();
        }

        /// The version of `foo` in the copy, when the copy is newer.
        fn newer(&self) -> Option<String> {
            let mut opened = self.check.open_repositories(&self.config, &self.dbpath);
            assert_eq!(opened.len(), 1);
            let copy = opened.pop().unwrap().1?;
            Some(copy.get_str("foo").unwrap().version().to_string())
        }
    }

    /// A refresh of the system after a check makes the copy the older one, and the check then
    /// says nothing more than the system does.
    #[test]
    fn a_copy_is_used_only_when_it_is_newer_than_the_system_s() {
        let setup = Setup::new();
        setup.write(&setup.dbpath, "1.0.0-1", 1_000);
        assert_eq!(setup.newer(), None, "there is no copy");

        setup.write(setup.check.dir(), "2.0.0-1", 2_000);
        assert_eq!(setup.newer().as_deref(), Some("2.0.0-1"));

        setup.write(&setup.dbpath, "3.0.0-1", 3_000);
        assert_eq!(setup.newer(), None, "the system is newer");
    }

    #[test]
    fn a_copy_stands_in_for_a_system_database_that_is_missing() {
        let setup = Setup::new();
        setup.write(setup.check.dir(), "2.0.0-1", 2_000);
        assert_eq!(setup.newer().as_deref(), Some("2.0.0-1"));
    }

    /// The copies open apart from the system's databases, and each one still goes to its own
    /// repository, when an earlier one has no copy too.
    #[test]
    fn each_copy_goes_to_its_own_repository() {
        let mut setup = Setup::new();
        let conf = setup.dbpath.join("pacman.conf");
        std::fs::write(&conf, "[options]\nSigLevel = Never\n[core]\n[extra]\n").unwrap();
        setup.config = PacmanConfig::open(&conf).unwrap();
        setup.write(setup.check.dir(), "2.0.0-1", 2_000);
        let copies = setup.check.dir().join(SYNC_DIR);
        std::fs::rename(copies.join("core.db"), copies.join("extra.db")).unwrap();
        setup.write(&setup.dbpath, "1.0.0-1", 1_000);

        let opened = setup.check.open_repositories(&setup.config, &setup.dbpath);

        let found: Vec<(String, bool)> =
            opened.iter().map(|(each, copy)| (each.name.to_string(), copy.is_some())).collect();
        assert_eq!(found, [("core".to_owned(), false), ("extra".to_owned(), true)]);
    }

    /// The copy with the size and the date of the system's database is not read beside it. It
    /// is read once the system's turns out to be unusable.
    #[test]
    fn a_copy_stands_in_for_a_system_database_of_its_size_and_date_that_is_unusable() {
        let setup = Setup::new();
        setup.write(setup.check.dir(), "2.0.0-1", 2_000);
        let metadata = std::fs::metadata(setup.check.dir().join(SYNC_DIR).join("core.db")).unwrap();
        let system = setup.dbpath.join(SYNC_DIR).join("core.db");
        std::fs::write(&system, vec![b'x'; usize::try_from(metadata.len()).unwrap()]).unwrap();
        let file = File::options().write(true).open(&system).unwrap();
        file.set_modified(metadata.modified().unwrap()).unwrap();

        assert_eq!(setup.newer().as_deref(), Some("2.0.0-1"));
    }

    /// A check that was killed leaves its `db.lck`. The next one removes it, because it holds
    /// the `flock` no other check can hold.
    #[test]
    fn a_lock_a_killed_check_left_does_not_stop_the_next_one() {
        let setup = Setup::new();
        let left = setup.check.dir().join(LOCK_FILE);
        std::fs::write(&left, "").unwrap();

        // No server is configured, so the repository fails and the check itself runs.
        let report = setup.check.refresh(&setup.config, &Cancel::new()).unwrap();

        assert_eq!(report.databases.len(), 1);
        assert!(!left.exists());
        assert_eq!(setup.check.last().unwrap().failed, ["core"]);
    }

    #[test]
    fn a_second_check_is_refused_while_one_runs() {
        let setup = Setup::new();
        let held = setup.check.hold().unwrap();
        let refused = setup.check.refresh(&setup.config, &Cancel::new());
        let Err(CheckFailure::Running) = refused else { panic!("{refused:?}") };
        drop(held);
        assert!(setup.check.refresh(&setup.config, &Cancel::new()).is_ok());
    }

    #[test]
    fn a_relative_cache_directory_is_ignored() {
        let path = |text: &str| Some(PathBuf::from(text));
        assert_eq!(user_dir(path("/c"), path("/h")), path("/c/piko/updates"));
        assert_eq!(user_dir(path("c"), path("/h")), path("/h/.cache/piko/updates"));
        assert_eq!(user_dir(None, path("/h")), path("/h/.cache/piko/updates"));
        assert_eq!(user_dir(None, None), None);
    }
}
