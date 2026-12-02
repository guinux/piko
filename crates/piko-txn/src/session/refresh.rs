//! Downloading the repository databases again, as `pacman -Sy` does.

use std::path::Path;

use piko_db::config::PacmanConfig;
use piko_db_write::DbLock;
use piko_net::{
    Cancel, Concurrency, DatabaseKind, DownloadSettings, Event, FreshnessPolicy, RefreshTargets,
    Refreshed, Refresher,
};

/// The directory below `DBPath` that holds the repository databases.
const SYNC_DIR: &str = "sync";

/// What a caller asks of a refresh.
#[derive(Clone, Copy, Debug)]
pub struct RefreshRequest<'a> {
    /// The repositories to refresh. Empty: every configured one, as `pacman -Sy`.
    pub only: &'a [String],
    /// Also fetch each selected repository's `<repo>.files`, as `pacman -Fy`.
    pub files: bool,
    /// Skip the conditional request, so a server always sends the whole file, as `-Syy`.
    pub force: bool,
    /// Whether an older database is accepted, and how old one may be before a note says so.
    pub freshness: FreshnessPolicy,
}

/// One archive of a refresh, and what happened to it.
#[derive(Debug)]
#[non_exhaustive]
pub struct DatabaseRefresh {
    /// The repository's name.
    pub repository: String,
    /// Which of its archives.
    pub kind: DatabaseKind,
    /// The outcome and its notes, or why the archive could not be refreshed.
    pub result: piko_net::Result<Refreshed>,
}

impl DatabaseRefresh {
    /// The archive's file name: `core.db`, `core.files`.
    #[must_use]
    pub fn file_name(&self) -> String {
        self.kind.file_name(&self.repository)
    }
}

/// What [`refresh`] did.
#[derive(Debug)]
#[non_exhaustive]
pub struct RefreshReport {
    /// One entry per archive, in the order the configuration lists the repositories.
    pub databases: Vec<DatabaseRefresh>,
    /// The names in [`RefreshRequest::only`] that no repository section configures. A caller
    /// reports each one as a failure.
    pub unknown: Vec<String>,
    /// The names in [`RefreshRequest::only`] whose `Usage` excludes `Sync`, which are skipped.
    pub unsynced: Vec<String>,
    /// Why `db.lck` is still on disk after the lock was released. See
    /// [`super::Executed::lock_not_removed`].
    pub lock_not_removed: Option<piko_db_write::Error>,
}

impl RefreshReport {
    /// Whether every archive was refreshed, and every name named a repository.
    #[must_use]
    pub fn complete(&self) -> bool {
        self.unknown.is_empty() && self.databases.iter().all(|database| database.result.is_ok())
    }
}

/// What a frontend is told while [`refresh`] runs.
///
/// Called from the download workers, so it is `Sync`, and takes `&self`. Every method has an
/// empty default.
pub trait RefreshObserver: Sync {
    /// The archives about to be refreshed, by repository name and kind, before any download.
    /// An event's index is a position in this list.
    fn selected(&self, _databases: &[(&str, DatabaseKind)]) {}

    /// One download event of the archive at `index`.
    fn event(&self, _index: usize, _event: Event) {}
}

/// Why [`refresh`] did not start. It reads as the error it holds.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RefreshFailure {
    /// `db.lck` is held, or cannot be taken.
    #[error(transparent)]
    Lock(piko_db_write::Error),
    /// The targets could not be selected: the keyring a policy needs cannot be opened.
    #[error(transparent)]
    Targets(piko_net::Error),
}

impl piko_i18n::Localize for RefreshFailure {
    fn message(&self) -> piko_i18n::Message {
        match self {
            Self::Lock(error) => error.message(),
            Self::Targets(error) => error.message(),
        }
    }
}

/// Downloads the selected repository databases into `<dbpath>/sync`, each checked against its
/// repository's `SigLevel` before it replaces the one in place.
///
/// `db.lck` is taken before anything else and held for the whole refresh, as libalpm's
/// `alpm_db_update` does (`be_sync.c:163`). It is released before this returns, so a
/// transaction can take it next, as pacman's `-Syu` does.
///
/// `ParallelDownloads` archives are fetched at once. A repository that fails does not stop the
/// others; [`RefreshReport::complete`] says whether one did. `observer` is told which archives
/// are selected, then gets the download events of each. `cancel` stops the downloads between
/// two chunks.
///
/// # Errors
///
/// [`RefreshFailure::Lock`] when `db.lck` cannot be taken, and [`RefreshFailure::Targets`] when
/// the keyring a policy needs cannot be opened. Nothing is downloaded in either case.
pub fn refresh(
    config: &PacmanConfig,
    dbpath: &Path,
    request: RefreshRequest<'_>,
    cancel: &Cancel,
    observer: &dyn RefreshObserver,
) -> Result<RefreshReport, RefreshFailure> {
    let lock = DbLock::acquire(dbpath).map_err(RefreshFailure::Lock)?;
    let refreshed = refresh_locked(config, dbpath, &lock, request, cancel, observer);
    let lock_not_removed = lock.release().err();
    refreshed.map(|(databases, unknown, unsynced)| RefreshReport {
        databases,
        unknown,
        unsynced,
        lock_not_removed,
    })
}

/// The lists of a [`RefreshReport`]: the archives, the unknown names, the skipped names.
type Lists = (Vec<DatabaseRefresh>, Vec<String>, Vec<String>);

/// [`refresh`] once `db.lck` is held. The caller releases the lock, whatever this returns.
fn refresh_locked(
    config: &PacmanConfig,
    dbpath: &Path,
    lock: &DbLock,
    request: RefreshRequest<'_>,
    cancel: &Cancel,
    observer: &dyn RefreshObserver,
) -> Result<Lists, RefreshFailure> {
    let targets = RefreshTargets::new(config, request.only, request.files, request.freshness)
        .map_err(RefreshFailure::Targets)?;
    let refresher = Refresher::from_settings(DownloadSettings::from_options(&config.options));
    let requests = targets.requests();
    let selected: Vec<(&str, DatabaseKind)> =
        requests.iter().map(|each| (each.name, each.kind)).collect();
    observer.selected(&selected);
    let progress = |index: usize, event: Event| observer.event(index, event);
    let results = refresher.refresh_all(
        &dbpath.join(SYNC_DIR),
        lock,
        requests,
        targets.keyring(),
        Concurrency::new(config.options.parallel_downloads),
        request.force,
        cancel,
        &progress,
    );
    let databases = requests
        .iter()
        .zip(results)
        .map(|(each, result)| DatabaseRefresh {
            repository: each.name.to_owned(),
            kind: each.kind,
            result,
        })
        .collect();
    let unsynced = targets.unsynced().iter().map(|name| (*name).to_owned()).collect();
    Ok((databases, targets.unknown().to_vec(), unsynced))
}

#[cfg(test)]
#[expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a failing assertion in a test should abort it loudly"
)]
mod tests {
    use super::*;

    impl RefreshObserver for () {}

    /// A `pacman.conf` beside an empty `DBPath`, parsed.
    fn parse(text: &str) -> (tempfile::TempDir, PacmanConfig) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("db/sync")).unwrap();
        let path = dir.path().join("pacman.conf");
        std::fs::write(&path, text).unwrap();
        let config = PacmanConfig::open(&path).unwrap();
        (dir, config)
    }

    fn request(only: &[String]) -> RefreshRequest<'_> {
        RefreshRequest {
            only,
            files: false,
            force: false,
            freshness: FreshnessPolicy::new(std::time::SystemTime::now()),
        }
    }

    /// A held lock refuses the refresh before anything is selected or downloaded.
    #[test]
    fn a_held_lock_refuses_the_refresh() {
        let (dir, config) = parse("[options]\nSigLevel = Never\n[core]\n");
        let dbpath = dir.path().join("db");
        let held = DbLock::acquire(&dbpath).unwrap();

        let refused = refresh(&config, &dbpath, request(&[]), &Cancel::new(), &());

        let Err(RefreshFailure::Lock(_)) = refused else { panic!("{refused:?}") };
        held.release().unwrap();
    }

    /// A name no section configures is reported, makes the refresh incomplete, and the lock is
    /// released.
    #[test]
    fn an_unknown_repository_is_reported_and_the_lock_released() {
        let (dir, config) = parse("[options]\nSigLevel = Never\n[core]\n");
        let dbpath = dir.path().join("db");
        let only = ["nowhere".to_owned()];

        let report = refresh(&config, &dbpath, request(&only), &Cancel::new(), &()).unwrap();

        assert_eq!(report.unknown, ["nowhere"]);
        assert!(report.databases.is_empty());
        assert!(!report.complete());
        assert!(report.lock_not_removed.is_none());
        assert!(!dbpath.join(piko_db_write::LOCK_FILE).exists());
    }
}
