//! Where `check-updates` finds the available versions, and the download of the user's own copies
//! of the databases.
//!
//! [`piko_txn::session::UpdateCheck`] holds the copies and every rule about them. This module
//! decides when the command line asks for them, and prints what the download found.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use piko_db::config::PacmanConfig;
use piko_net::{Cancel, FreshnessPolicy};
use piko_txn::history::LocalZone;
use piko_txn::session::{CheckFailure, UpdateCheck};

use piko_db::resolve::IgnoreList;

use crate::cli::{Cli, DEFAULT_CONFIG_PATH};
use crate::cmd::{freshness, refresh};
use crate::context::{
    ConfigCache, ignore_lists, open_all_repos, open_local_db, open_newest_repos, open_repo_db,
    require_pacman_config, resolve_dbpath, resolve_log_file,
};
use crate::error::Error;
use crate::output::{describe, report};

#[derive(Clone, Copy, Debug)]
pub struct Options<'a> {
    /// The archives to read instead of the configured repositories.
    pub archives: &'a [PathBuf],
    /// `--norefresh`: compare with what is on disk, and download nothing.
    pub norefresh: bool,
    /// `--quiet`: one name per line, and no download rows.
    pub quiet: bool,
    /// `--max-age`, in days.
    pub max_age: u64,
    pub zone: LocalZone,
}

/// Runs `piko check-updates`: finds the available versions where [`source`] says, then lists
/// the installed packages that have a newer one.
///
/// Every source but named archives needs `pacman.conf`, so it is read before anything else is
/// opened. A configuration that cannot be read then fails the command at once, rather than after
/// the local database opened on a fallback path.
///
/// # Errors
///
/// [`Error`] when the configuration, the local database or a named archive cannot be read.
pub fn run(
    cli: &Cli,
    config: &ConfigCache,
    options: Options<'_>,
    out: &mut impl std::io::Write,
) -> Result<ExitCode, Error> {
    let Options { archives, norefresh, quiet, max_age, zone } = options;
    let source = source(cli, archives, norefresh);
    if source != Source::Archives {
        require_pacman_config(cli, config)?;
    }
    let local = open_local_db(cli, config)?;
    // Archives the user names are not the ones a refresh keeps, so no refresh dates them.
    let mut refreshed = None;
    let mut complete = true;
    let mut copies = Vec::new();
    let repos = match source {
        Source::Archives => {
            let mut repos = Vec::with_capacity(archives.len());
            for path in archives {
                repos.push(open_repo_db(path)?);
            }
            repos
        }
        Source::Databases => {
            let dbpath = resolve_dbpath(cli, config);
            refreshed = if log_covers(cli, config, &dbpath) {
                piko_txn::history::last_refresh(&resolve_log_file(cli, config), &dbpath)
            } else {
                piko_txn::history::last_recorded_refresh(&dbpath)
            };
            open_all_repos(cli, config)?.into_iter().map(|(_, db)| db).collect()
        }
        Source::Copies { refresh } => {
            let parsed = require_pacman_config(cli, config)?;
            let mut check = UpdateCheck::of_user();
            if refresh {
                let (cancel, _mode) = crate::signal::install_cancel_handler()?;
                let policy = freshness::policy(false, max_age);
                complete = match download(parsed, check.as_ref(), policy, quiet, &cancel, zone) {
                    Ok(complete) => complete,
                    Err(code) => return Ok(code),
                };
            } else {
                check = readable(check);
                let log_file = resolve_log_file(cli, config);
                let dbpath = resolve_dbpath(cli, config);
                refreshed = match &check {
                    Some(check) => check.last_refresh(&log_file, &dbpath),
                    None => piko_txn::history::last_refresh(&log_file, &dbpath),
                };
            }
            let opened = open_newest_repos(cli, config, check.as_ref())?;
            copies = opened.copies;
            opened.databases
        }
    };
    // The refresh already judged the age of each database, and named each repository it could
    // not check.
    if source != (Source::Copies { refresh: true }) {
        // A frozen database makes this command answer "no updates" and nothing else. That is
        // exactly the harm an old database does, so it is said on stderr.
        freshness::report_stale_repos(repos.iter(), max_age, zone);
        if let Some(refreshed) = &refreshed {
            freshness::report_unchecked(refreshed);
        }
    }
    let mut provenance = Vec::new();
    if let Some(refreshed) = &refreshed {
        let now = std::time::SystemTime::now();
        provenance.push(freshness::render_last_refresh(refreshed, now, zone));
    }
    // After a download, a newer copy is the expected case, and says nothing.
    if source == (Source::Copies { refresh: false }) && !copies.is_empty() {
        provenance.push(crate::i18n::tr!(
            "updates-copies-used",
            count = copies.len(),
            names = copies.join(", ")
        ));
    }
    let (ignore_pkg, ignore_group) = ignore_lists(cli, config);
    let ignores = IgnoreList::new(&ignore_pkg, &ignore_group);
    let code = crate::cmd::sync::check_updates(&local, &repos, &ignores, quiet, &provenance, out);
    Ok(if complete { code } else { ExitCode::FAILURE })
}

/// Where `check-updates` reads the available versions from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Source {
    /// The archives the command line names.
    Archives,
    /// The databases of the system, or those of the `--dbpath` or the `--config` the command
    /// line names.
    Databases,
    /// The newer of the user's copy and the system's database, for each repository.
    Copies {
        /// Whether the copies are downloaded first.
        refresh: bool,
    },
}

/// The [`Source`] this command line asks for.
///
/// The copies are named after their repository alone, and belong to the databases of the running
/// system. With another `--dbpath` or `--config`, a copy can be of another repository with the
/// same name, so it is neither read nor downloaded.
pub fn source(cli: &Cli, archives: &[PathBuf], norefresh: bool) -> Source {
    if !archives.is_empty() {
        Source::Archives
    } else if cli.dbpath.is_some() || cli.config != Path::new(DEFAULT_CONFIG_PATH) {
        Source::Databases
    } else {
        Source::Copies { refresh: !norefresh }
    }
}

/// Whether the log dates the refreshes of `dbpath`: `--logfile` names it for this database, or the
/// configuration names both. The `LogFile` of the configuration says nothing about another
/// database that `--dbpath` names.
fn log_covers(cli: &Cli, config: &ConfigCache, dbpath: &Path) -> bool {
    let same = |configured: &Path| match (configured.canonicalize(), dbpath.canonicalize()) {
        (Ok(configured), Ok(dbpath)) => configured == dbpath,
        _ => configured == dbpath,
    };
    cli.log_file.is_some()
        || require_pacman_config(cli, config).is_ok_and(|parsed| same(&parsed.options.db_path))
}

/// Downloads the copies that a server has newer. `Ok` says whether every repository was checked:
/// the databases on disk can still be compared when one was not.
///
/// The rows and the notes are those of `piko refresh`. `quiet` draws no row, and keeps the
/// errors and the notes.
///
/// # Errors
///
/// [`ExitCode::FAILURE`], with the reason printed, when the download did not start or was
/// cancelled. The comparison would then answer a question the user did not ask.
pub fn download(
    config: &PacmanConfig,
    check: Option<&UpdateCheck>,
    freshness: FreshnessPolicy,
    quiet: bool,
    cancel: &Cancel,
    zone: LocalZone,
) -> Result<bool, ExitCode> {
    let Some(check) = check else {
        crate::i18n::print_error!("updates-no-cache-directory");
        return Err(ExitCode::FAILURE);
    };
    let rows = if quiet { refresh::Rows::hidden() } else { refresh::Rows::new() };
    match check.refresh_with(config, freshness, cancel, &rows) {
        Ok(refreshed) => {
            let complete = refresh::render(&refreshed, &rows, check.dir(), false, zone);
            if cancel.is_requested() { Err(ExitCode::FAILURE) } else { Ok(complete) }
        }
        Err(failure) => {
            report_failure(&failure);
            Err(ExitCode::FAILURE)
        }
    }
}

/// The copies `--norefresh` reads: `check`, unless this process may not use them. A note then
/// says why, and the databases of the system answer alone.
pub fn readable(check: Option<UpdateCheck>) -> Option<UpdateCheck> {
    let check = check?;
    match check.usable() {
        Ok(()) => Some(check),
        Err(CheckFailure::Untrusted(error)) => {
            crate::i18n::print_note!("updates-copies-ignored", reason = describe(&error));
            None
        }
        Err(other) => {
            report_failure(&other);
            None
        }
    }
}

fn report_failure(failure: &CheckFailure) {
    match failure {
        CheckFailure::Running => crate::i18n::print_error!("updates-check-running"),
        CheckFailure::Untrusted(error) => {
            report(error);
            crate::i18n::print_note!("updates-not-as-root");
        }
        CheckFailure::Directory { path, source } => crate::i18n::print_error!(
            "updates-cannot-prepare",
            path = path.display().to_string(),
            reason = source.to_string()
        ),
        CheckFailure::Refresh(failure) => refresh::report_failure(failure),
        // A failure this frontend does not know yet.
        other => {
            crate::i18n::print_error!("cli-unknown-failure", failure = format!("{other:?}"));
        }
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use std::io::{BufRead as _, BufReader, Write as _};

    use clap::Parser as _;
    use piko_db::fixture::RepoFixture;

    use super::*;
    use crate::context::{ConfigCache, open_newest_repos, require_pacman_config};

    fn parsed(arguments: &[&str]) -> Cli {
        Cli::try_parse_from(["piko"].iter().chain(arguments)).unwrap()
    }

    /// The copies belong to the running system: a command line that names other databases
    /// neither downloads nor reads them.
    #[test]
    fn the_copies_are_used_only_for_the_databases_of_the_system() {
        let of = |arguments: &[&str]| source(&parsed(arguments), &[], false);

        assert_eq!(of(&["check-updates"]), Source::Copies { refresh: true });
        assert_eq!(
            of(&["check-updates", "--config", "/etc/pacman.conf"]),
            Source::Copies { refresh: true }
        );
        assert_eq!(of(&["check-updates", "--dbpath", "/"]), Source::Databases);
        assert_eq!(of(&["check-updates", "--config", "/mnt/pacman.conf"]), Source::Databases);

        let cli = parsed(&["check-updates"]);
        assert_eq!(source(&cli, &[], true), Source::Copies { refresh: false });
        assert_eq!(source(&cli, &["core.db".into()], false), Source::Archives);
    }

    /// The bytes of a `test.db` that holds `app` at `version`, published at `published`.
    fn database(version: &str, published: u64) -> Vec<u8> {
        let desc = format!(
            "%FILENAME%\napp-{version}-any.pkg.tar.zst\n\n%NAME%\napp\n\n%BASE%\napp\n\n\
             %VERSION%\n{version}\n\n%DESC%\napp\n\n%CSIZE%\n1\n\n%ISIZE%\n1\n\n\
             %SHA256SUM%\n{}\n\n%URL%\nhttps://example.org\n\n%LICENSE%\nMIT\n\n\
             %ARCH%\nany\n\n%BUILDDATE%\n1\n\n%PACKAGER%\nFoo <foo@example.org>\n\n",
            "0".repeat(64)
        );
        let entry = format!("app-{version}/desc");
        let fixture = RepoFixture::new();
        let path = fixture.write_gzip_archive_at(
            "test.db",
            &[(entry.as_str(), desc.as_bytes())],
            published,
        );
        std::fs::read(path).unwrap()
    }

    /// Serves `body` for `/test.db`, and `404` for every other path.
    fn serve(body: Vec<u8>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                let request = lines.next().and_then(Result::ok).unwrap_or_default();
                while lines.next().and_then(Result::ok).is_some_and(|line| !line.is_empty()) {}
                let (status, body) = if request.starts_with("GET /test.db ") {
                    ("200 OK", body.as_slice())
                } else {
                    ("404 Not Found", &[][..])
                };
                let length = body.len();
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {length}\r\n\r\n"
                );
                let _ = stream.write_all(body);
            }
        });
        format!("http://{address}")
    }

    /// The download writes the copies and nothing else, and the comparison then reads them. A
    /// repository the download could not check is still compared, with what is on disk.
    #[test]
    fn a_check_downloads_copies_and_leaves_the_system_s_databases_alone() {
        let dir = tempfile::tempdir().unwrap();
        let system = dir.path().join("db");
        std::fs::create_dir_all(system.join("sync")).unwrap();
        let old = database("1.0.0-1", 1_700_000_000);
        std::fs::write(system.join("sync/test.db"), &old).unwrap();
        let conf = dir.path().join("pacman.conf");
        // A test binary cannot start itself as the download helper.
        let write_conf = |server: &str| {
            let text = format!(
                "[options]\nDBPath = {}\nDisableSandbox\nSigLevel = Never\n[test]\nServer = {server}\n",
                system.display()
            );
            std::fs::write(&conf, text).unwrap();
        };
        let check = UpdateCheck::new(dir.path().join("cache/piko/updates"));
        let cli = parsed(&["--config", conf.to_str().unwrap(), "check-updates"]);
        let download = |config: &ConfigCache| {
            let freshness = FreshnessPolicy::new(std::time::SystemTime::now());
            let config = require_pacman_config(&cli, config).unwrap();
            download(config, Some(&check), freshness, true, &Cancel::new(), LocalZone::UTC)
        };
        let newest = |config: &ConfigCache| {
            let newest = open_newest_repos(&cli, config, Some(&check)).unwrap();
            let database = newest.databases.first().unwrap();
            (database.get_str("app").unwrap().version().to_string(), newest.copies)
        };

        write_conf(&serve(database("2.0.0-1", 1_800_000_000)));
        let config = ConfigCache::default();
        assert_eq!(newest(&config), ("1.0.0-1".to_owned(), Vec::new()), "there is no copy yet");
        assert_eq!(download(&config), Ok(true));
        assert_eq!(newest(&config), ("2.0.0-1".to_owned(), vec!["test".to_owned()]));

        // A port nothing listens on.
        write_conf("http://127.0.0.1:1");
        let config = ConfigCache::default();
        assert_eq!(download(&config), Ok(false));
        assert_eq!(newest(&config), ("2.0.0-1".to_owned(), vec!["test".to_owned()]));

        assert_eq!(std::fs::read(system.join("sync/test.db")).unwrap(), old);
        let left: Vec<_> = std::fs::read_dir(&system).unwrap().collect();
        assert_eq!(left.len(), 1, "no lock and no record beside the system's databases: {left:?}");
    }

    /// With nowhere to keep the copies, nothing can be downloaded, and that is a failure.
    #[test]
    fn a_check_with_no_cache_directory_fails() {
        let dir = tempfile::tempdir().unwrap();
        let conf = dir.path().join("pacman.conf");
        std::fs::write(&conf, "[options]\n").unwrap();
        let config = PacmanConfig::open(&conf).unwrap();
        let freshness = FreshnessPolicy::new(std::time::SystemTime::now());

        let refused = download(&config, None, freshness, true, &Cancel::new(), LocalZone::UTC);

        assert_eq!(refused, Err(ExitCode::FAILURE));
    }
}
