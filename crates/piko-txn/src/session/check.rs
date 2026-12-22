//! Checking for updates beside the system databases, as `checkupdates` of `pacman-contrib` does.

use std::fs::File;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use piko_db::config::PacmanConfig;
use piko_db::fs_util::ensure_trusted_directory;
use piko_db::repo::freshness::{Comparison, compare};
use piko_db::repo::{RepoDatabase, RepoName};
use piko_db_write::LOCK_FILE;
use piko_net::{Cancel, FreshnessPolicy};
use rustix::fs::{FlockOperation, flock};

use super::refresh::{RefreshFailure, RefreshObserver, RefreshReport, RefreshRequest, refresh};
use super::repositories::{RepositoryOpening, SYNC_DIR, open_repositories, open_repository};
use crate::history::{LastRefresh, last_recorded_refresh, last_refresh};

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
///
/// # As root
///
/// Root uses copies only in a directory that no other user can change: see
/// [`UpdateCheck::usable`]. `HOME` and `XDG_CACHE_HOME` can still name the directory of the user
/// who became root. The files root creates there would stop every later check of that user, and
/// a link that user placed there would send the writes of root elsewhere.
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
    /// This process runs as root, and another user could change the directory of the copies.
    /// See [`UpdateCheck::usable`].
    #[error(transparent)]
    Untrusted(piko_db::Error),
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

    /// Whether this process may use the copies: [`CheckFailure::Untrusted`] when it runs as root
    /// and another user could change their directory, or any directory above it.
    ///
    /// A directory that does not exist yet is judged by the first one above it that does. Every
    /// method of this type makes the same test: [`UpdateCheck::refresh`] fails, and the others
    /// answer as if there were no copy. A frontend calls this to say why.
    ///
    /// # Errors
    ///
    /// [`CheckFailure::Untrusted`], which holds the directory and the reason.
    pub fn usable(&self) -> Result<(), CheckFailure> {
        if rustix::process::geteuid().is_root() { self.trusted() } else { Ok(()) }
    }

    /// The test [`UpdateCheck::usable`] makes for root.
    fn trusted(&self) -> Result<(), CheckFailure> {
        let missing = |path: &Path| {
            std::fs::symlink_metadata(path)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        };
        // Any other failure stops here too, and the test below reports it. No ancestor exists
        // only for a relative path, which starts at the current directory.
        let existing =
            self.dir.ancestors().find(|path| !missing(path)).unwrap_or_else(|| Path::new("."));
        ensure_trusted_directory(existing).map_err(CheckFailure::Untrusted)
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
    /// [`CheckFailure::Untrusted`] when [`UpdateCheck::usable`] refuses,
    /// [`CheckFailure::Running`] when another process checks, [`CheckFailure::Directory`] when
    /// the directory cannot be made, and [`CheckFailure::Refresh`] when the refresh does not
    /// start.
    pub fn refresh(
        &self,
        config: &PacmanConfig,
        cancel: &Cancel,
    ) -> Result<RefreshReport, CheckFailure> {
        self.refresh_with(config, FreshnessPolicy::new(SystemTime::now()), cancel, &Quiet)
    }

    /// [`UpdateCheck::refresh`], with the caller's `freshness`, and an `observer` told about the
    /// downloads.
    ///
    /// # Errors
    ///
    /// As [`UpdateCheck::refresh`].
    pub fn refresh_with(
        &self,
        config: &PacmanConfig,
        freshness: FreshnessPolicy,
        cancel: &Cancel,
        observer: &dyn RefreshObserver,
    ) -> Result<RefreshReport, CheckFailure> {
        self.usable()?;
        let _running = self.hold()?;
        let request =
            RefreshRequest { only: &[], files: false, force: false, freshness, recording: None };
        Ok(refresh(config, &self.dir, request, cancel, observer)?)
    }

    /// Opens every repository `config` registers, in priority order, as [`open_repositories`]
    /// opens it, each with its copy when the copy is newer than the system's database below
    /// `dbpath`, or when that one cannot be opened.
    ///
    /// The copy is checked against the `SigLevel` of the repository, as the system's is. It is
    /// `None` when there is no copy, when it cannot be opened, when it is not newer, and when
    /// [`UpdateCheck::usable`] refuses the copies.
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
        if self.usable().is_err() {
            let openings = open_repositories(config, dbpath);
            return openings.into_iter().map(|opening| (opening, None)).collect();
        }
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

    /// The last check, and the repositories it could not check. `None` when none ran, and when
    /// [`UpdateCheck::usable`] refuses the copies.
    #[must_use]
    pub fn last(&self) -> Option<LastRefresh> {
        self.usable().ok()?;
        last_recorded_refresh(&self.dir)
    }

    /// The later of the last check and the last refresh of the system's databases, which
    /// [`fn@last_refresh`] reads from `log_file` and `dbpath`.
    ///
    /// It dates the databases [`UpdateCheck::open_repositories`] opens.
    #[must_use]
    pub fn last_refresh(&self, log_file: &Path, dbpath: &Path) -> Option<LastRefresh> {
        [last_refresh(log_file, dbpath), self.last()]
            .into_iter()
            .flatten()
            .max_by_key(|refresh| refresh.at)
    }

    /// Makes the directory, and holds the `flock` that keeps a second check out until the value
    /// returned is dropped.
    ///
    /// The kernel releases a `flock` when its process ends, whatever the way. So the process
    /// that holds it knows that a `db.lck` still in the directory belongs to a check that was
    /// killed, and removes it. No other tool writes to this directory: this is why the rule
    /// that a `db.lck` is never removed for the user does not apply here.
    fn hold(&self) -> Result<Running, CheckFailure> {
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
            _ => Ok(Running(file)),
        }
    }
}

/// The `flock` that one check holds on [`RUNNING_FILE`], released when this is dropped.
#[derive(Debug)]
struct Running(File);

impl Drop for Running {
    /// Unlocks the file rather than only closing it. A process that another thread starts holds a
    /// copy of the descriptor until it runs its program, and the lock lasts as long as any copy.
    fn drop(&mut self) {
        let _ = flock(&self.0, FlockOperation::Unlock);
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
    use std::os::unix::fs::PermissionsExt as _;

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

    /// The test root makes, run here by a user over directories of their own: one that others can
    /// write fails as one another user owns does. A directory that does not exist yet is judged
    /// by the one above it.
    #[test]
    fn root_refuses_copies_another_user_could_change() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        std::fs::create_dir(&cache).unwrap();
        let check = UpdateCheck::new(cache.join("piko/updates"));
        let mode = |path: &Path, mode| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        let refused = |check: &UpdateCheck| match check.trusted() {
            Err(CheckFailure::Untrusted(piko_db::Error::Untrusted { path, .. })) => Some(path),
            Err(other) => panic!("{other:?}"),
            Ok(()) => None,
        };

        mode(&cache, 0o700);
        assert_eq!(refused(&check), None);
        mode(&cache, 0o777);
        assert_eq!(refused(&check), Some(cache.clone()), "the copies do not exist yet");
        assert!(!check.dir().exists(), "the test creates nothing");

        std::fs::create_dir_all(check.dir()).unwrap();
        assert_eq!(refused(&check), Some(cache.clone()), "the copies exist");

        // The link is followed: the directory it names is the one that counts.
        mode(check.dir(), 0o777);
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(check.dir(), &link).unwrap();
        mode(&cache, 0o700);
        assert_eq!(refused(&UpdateCheck::new(&link)), Some(check.dir().to_owned()));
    }

    /// The later of the two refreshes dates the databases, whichever one it is.
    #[test]
    fn the_later_of_the_check_and_the_system_s_refresh_is_the_last_one() {
        let setup = Setup::new();
        let log = setup.dbpath.join("pacman.log");
        let last = || setup.check.last_refresh(&log, &setup.dbpath).map(|last| last.tool);
        assert_eq!(last(), None);

        std::fs::write(&log, "[2026-01-03T00:00:00+0000] [PAMAC] synchronizing package lists\n")
            .unwrap();
        assert_eq!(last().as_deref(), Some("pamac"));

        setup.check.refresh(&setup.config, &Cancel::new()).unwrap();
        assert_eq!(last().as_deref(), Some("piko"));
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
