//! Running a planned transaction from the database lock to its report: the sequence every
//! frontend drives the same way.
//!
//! The [`Transaction`] typestate makes the order of `verify`, `stage` and `commit` impossible
//! to get wrong. Three decisions sit outside it. Something must take `db.lck` and release it on
//! every path. Something must read the cancel flag between the last check and the journal. And
//! something must tell a user what a failed commit left on disk. [`execute`] makes all three, so
//! a terminal frontend and a service frontend make them the same way.
//!
//! [`refresh`] downloads the repository databases again, as `pacman -Sy` does.
//!
//! [`UpdateCheck`] downloads them beside the system's, to find the available updates and change
//! nothing a transaction reads.
//!
//! [`open_repositories`] opens the configured repositories, each checked against its own
//! `SigLevel` before it is read.
//!
//! [`prepare_install`] and [`prepare_removal`] plan a transaction for a frontend to show and
//! confirm, before [`execute`] runs it. [`find_undo`] and [`prepare_undo`] do the same for the undo
//! of the newest transaction. [`clear_stash`] deletes the files kept for one.
//!
//! [`mark`] changes why packages are installed, with no transaction.
//!
//! [`clean_kept_modules`] deletes the modules of a kernel that does not run any more.
//!
//! [`Settings::from_config`] reads what `pacman.conf` decides about a transaction, with
//! pacman's command-line rules in [`Overrides`]. Every frontend then starts from the same
//! values.
//!
//! # Example
//!
//! ```rust,no_run
//! use std::path::{Path, PathBuf};
//!
//! use piko_txn::session::{self, Left};
//! use piko_txn::{CacheDirSource, Step, Transaction, Verification};
//! use alpm_types::{PackageFileName, PackageInstallReason};
//!
//! let steps = vec![Step::Install {
//!     package: "tree-2.2.1-1-x86_64.pkg.tar.zst".parse::<PackageFileName>()?,
//!     reason: PackageInstallReason::Explicit,
//! }];
//! let source = CacheDirSource::new([PathBuf::from("/var/cache/pacman/pkg")])?;
//! let verification = Verification::Enabled {
//!     keyring: piko_sig::Keyring::open(Path::new("/etc/pacman.d/gnupg"))?,
//!     policy: piko_sig::Policy::for_package(piko_db::config::SigLevel::PACKAGE),
//! };
//! let transaction =
//!     Transaction::new(Path::new("/"), Path::new("/var/lib/pacman"), steps, verification);
//!
//! let executed = session::execute(transaction, &source, &mut ());
//! match executed.outcome {
//!     Ok(report) => println!("{} installed", report.installed.len()),
//!     Err(stopped) if stopped.left == Left::PartWay => eprintln!("stopped part way"),
//!     Err(stopped) => eprintln!("{}", stopped.error),
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod check;
mod mark;
mod prepare;
mod refresh;
mod repositories;
mod settings;
mod undo;

use std::path::Path;

use piko_db::local::LocalDatabase;
use piko_db_write::DbLock;

pub use check::{CheckFailure, UpdateCheck};
pub use mark::{Marking, mark};
pub use prepare::{
    Catalog, InstallRequest, PrepareFailure, PreparedInstall, PreparedRemoval, Refusal, Removable,
    RemovalRefusal, RemovalRequest, Solved, held, prepare_install, prepare_removal,
};
pub use refresh::{
    DatabaseRefresh, RefreshFailure, RefreshObserver, RefreshReport, RefreshRequest, refresh,
};
pub use repositories::{
    RepositoryOpening, RepositorySet, UnopenedRepository, open_repositories, open_repository,
};
pub use settings::{Overrides, Settings, Signing, cache_dirs};
pub use undo::{
    NextUndo, PreparedUndo, Undo, UndoFailure, UndoNote, find_undo, next_undo, prepare_undo,
};

use crate::progress::{Event, VerifyEvent};
use crate::{Error, PackageSource, Planned, Report, Transaction, Verified};

/// What a frontend is told while [`execute`] runs.
///
/// Every method has an empty default, so a frontend implements only what it shows. `()` shows
/// nothing.
///
/// The calls come in this order: [`Observer::locked`] once, [`Observer::verify`] for each
/// verification event, [`Observer::verified`] once, then [`Observer::commit`] for each commit
/// event. A run that stops skips the calls that come after the stop.
pub trait Observer {
    /// `db.lck` is held. Verification starts next.
    fn locked(&mut self) {}

    /// One verification event. See [`Transaction::verify_with_progress`].
    fn verify(&mut self, _event: VerifyEvent) {}

    /// Verification passed. `transaction` holds the warnings it found:
    /// [`Transaction::space_problems`], [`Transaction::package_problems`],
    /// [`Transaction::stash_problems`] and [`Transaction::link_problems`].
    ///
    /// This is called before the journal is written. So a warning shown here is shown while
    /// nothing has changed yet.
    fn verified(&mut self, _transaction: &Transaction<Verified<'_>>) {}

    /// One commit event. See [`Transaction::commit_with_progress`].
    fn commit(&mut self, _event: Event<'_>) {}
}

impl Observer for () {}

/// What [`clear_stash`] deleted.
#[derive(Debug)]
#[non_exhaustive]
pub struct ClearedStash {
    /// How many transactions had files in the stash.
    pub transactions: usize,
    /// How many bytes were freed.
    pub bytes: u64,
    /// As [`Executed::lock_not_removed`].
    pub lock_not_removed: Option<piko_db_write::Error>,
}

/// Deletes every file the stash of `dbpath` holds, under `db.lck`. See [`crate::stash`].
///
/// An undo still works after this, and cannot bring these files back.
///
/// # Errors
///
/// [`Error::Database`] if the lock cannot be taken, and [`Error::Io`] if a file cannot be deleted.
pub fn clear_stash(dbpath: &Path) -> crate::Result<ClearedStash> {
    let lock = DbLock::acquire(dbpath).map_err(Error::Database)?;
    let (transactions, bytes) = crate::stash::clear(dbpath)?;
    Ok(ClearedStash { transactions, bytes, lock_not_removed: lock.release().err() })
}

/// What [`clean_kept_modules`] did.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct CleanedModules {
    /// The kernels whose modules are gone, by release.
    pub deleted: Vec<String>,
    /// Why the modules of each other kernel are still there.
    pub problems: Vec<crate::kept_modules::Problem>,
    /// As [`Executed::lock_not_removed`].
    pub lock_not_removed: Option<piko_db_write::Error>,
}

/// Deletes the modules that a transaction kept for a kernel that does not run any more, under
/// `db.lck`. See [`crate::kept_modules`].
///
/// It does nothing when `root` is not the root of the running system. It takes no lock when there
/// is nothing to delete.
///
/// # Errors
///
/// [`Error::Database`] if the lock cannot be taken. [`Error::UnfinishedTransaction`] or
/// [`Error::JournalUnreadable`] if a transaction stopped part-way: the database does not say yet
/// which files have an owner. [`Error::LocalDatabaseUnreadable`] or [`Error::UnreadableEntry`] if
/// the database does not say it either, and [`Error::Io`] if the records or the root cannot be read.
pub fn clean_kept_modules(root: &Path, dbpath: &Path) -> crate::Result<CleanedModules> {
    match crate::restart::running(root) {
        Some(running) => self::clean_modules_except(root, dbpath, &running),
        None => Ok(CleanedModules::default()),
    }
}

/// [`clean_kept_modules`] while the kernel `running` runs.
pub(crate) fn clean_modules_except(
    root: &Path,
    dbpath: &Path,
    running: &str,
) -> crate::Result<CleanedModules> {
    if crate::kept_modules::stale(root, running)?.is_empty() {
        return Ok(CleanedModules::default());
    }
    let lock = DbLock::acquire(dbpath).map_err(Error::Database)?;
    crate::journal::refuse_if_present(dbpath)?;
    let path = dbpath.join("local");
    let local = LocalDatabase::open(&path).map_err(|error| Error::local_db(path.clone(), error))?;
    // Read again under the lock: a transaction can have written a record since.
    let releases = crate::kept_modules::stale(root, running)?;
    let (deleted, problems) = crate::kept_modules::delete(root, &local, &releases)?;
    Ok(CleanedModules { deleted, problems, lock_not_removed: lock.release().err() })
}

/// What [`execute`] did.
#[derive(Debug)]
#[non_exhaustive]
pub struct Executed {
    /// The commit's report, or why the transaction stopped and what it left on disk.
    pub outcome: Result<Report, Stopped>,
    /// Why `db.lck` is still on disk after the lock was released.
    ///
    /// This does not change the outcome: the transaction is over. But the next transaction is
    /// refused until a user removes the file, so a frontend must say so. `None` when the lock
    /// file was removed, and when the lock was never taken.
    pub lock_not_removed: Option<piko_db_write::Error>,
}

/// Why [`execute`] did not finish, and what it left on disk.
#[derive(Debug)]
#[non_exhaustive]
pub struct Stopped {
    /// What stopped the transaction.
    pub error: Error,
    /// What the stop left on disk.
    pub left: Left,
    /// What the steps that ran did, empty when none did.
    ///
    /// A frontend shows its [`Report::warnings`], its failed scriptlets, and the `.pacnew` and
    /// `.pacsave` files it names, as for a transaction that completed. Those steps are not run
    /// again, so nothing says it later.
    pub report: Report,
}

impl Stopped {
    /// A stop before the journal was written.
    fn refused(error: Error) -> Self {
        Self { error, left: Left::Refused, report: Report::default() }
    }

    /// A stop inside the commit, classed by what the database directory holds now.
    ///
    /// The journal is read rather than the error matched. A commit removes its journal when it
    /// stops before its first step, and only then. One that could not be removed says that its
    /// first step never started. A journal that cannot be read counts as present: the commit may
    /// have applied a step.
    fn in_commit(error: Error, dbpath: &Path, report: Report) -> Self {
        let left = match crate::journal::read(dbpath) {
            Ok(None) => Left::Unchanged,
            Ok(Some(record)) if record.stopped == Some(0) => Left::Unchanged,
            _ if matches!(error, Error::Cancelled { .. }) => Left::Cancelled,
            _ => Left::PartWay,
        };
        Self { error, left, report }
    }
}

/// What a stopped [`execute`] left on disk.
///
/// A closed set: each value calls for a different message, so a new one must break the build
/// of each frontend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Left {
    /// Refused before the journal was written. The lock, verification, a stop requested before
    /// staging, or staging itself refused the transaction. Nothing changed.
    Refused,
    /// The commit started, and stopped before its first step. Nothing changed. A
    /// `PreTransaction` hook that aborts the transaction stops here. The journal is gone, unless
    /// the error is [`Error::JournalNotRemoved`].
    Unchanged,
    /// The user asked for a stop, and the commit stopped between two steps. The journal names
    /// the steps that ran.
    Cancelled,
    /// The commit failed part way. The journal names the steps that ran, and
    /// [`crate::journal::Record::recovery`] says what is left to do.
    PartWay,
}

/// Takes `db.lck`, verifies, stages and commits `transaction`, and releases the lock.
///
/// `transaction` carries its configuration and its cancel flag, both set through the
/// [`Transaction`] builder. Verification and the commit read that flag themselves. This reads
/// it once more between them, after the last check and before the journal is written. That is
/// the last point where a stop leaves nothing on disk.
///
/// A transaction with no step takes no lock and commits nothing. It returns an empty
/// [`Report`].
///
/// The lock is released on every path, before this returns.
#[must_use]
pub fn execute(
    transaction: Transaction<Planned>,
    source: &dyn PackageSource,
    observer: &mut dyn Observer,
) -> Executed {
    if transaction.has_no_step() {
        return Executed { outcome: Ok(Report::default()), lock_not_removed: None };
    }
    let dbpath = transaction.dbpath().to_path_buf();
    let lock = match DbLock::acquire(&dbpath) {
        Ok(lock) => lock,
        Err(error) => {
            return Executed {
                outcome: Err(Stopped::refused(Error::Database(error))),
                lock_not_removed: None,
            };
        }
    };
    observer.locked();
    let outcome =
        run_locked(transaction, &lock, source, observer, &dbpath).map_err(|stopped| *stopped);
    Executed { outcome, lock_not_removed: lock.release().err() }
}

/// [`execute`] once `db.lck` is held. The caller releases the lock, whatever this returns.
fn run_locked(
    transaction: Transaction<Planned>,
    lock: &DbLock,
    source: &dyn PackageSource,
    observer: &mut dyn Observer,
    dbpath: &Path,
) -> Result<Report, Box<Stopped>> {
    let verified = transaction
        .verify_with_progress(lock, source, &mut |event| observer.verify(event))
        .map_err(|error| Box::new(Stopped::refused(error)))?;
    observer.verified(&verified);
    if let Some(error) = verified.cancelled() {
        return Err(Box::new(Stopped::refused(error)));
    }
    let staged = verified.stage().map_err(|error| Box::new(Stopped::refused(error)))?;
    let mut report = Report::default();
    match staged.commit_into(&mut report, &mut |event| observer.commit(event)) {
        Ok(()) => Ok(report),
        Err(error) => Err(Box::new(Stopped::in_commit(error, dbpath, report))),
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use alpm_types::PackageInstallReason;

    use super::*;
    use crate::extract::Ownership;
    use crate::transaction::tests::{cache_with_named, cache_with_package, dbpath};
    use crate::{CacheDirSource, Step, Verification};

    const NAME: &str = "foo-1.0.0-1-x86_64.pkg.tar";

    /// A transaction installing `NAME` from a fresh cache, into a fresh root and database.
    struct Setup {
        cache: tempfile::TempDir,
        db: tempfile::TempDir,
        root: tempfile::TempDir,
    }

    impl Setup {
        fn new() -> Self {
            Self {
                cache: cache_with_package(NAME, &[("usr/bin/foo", b"binary")]),
                db: dbpath(),
                root: tempfile::tempdir().unwrap(),
            }
        }

        fn source(&self) -> CacheDirSource {
            CacheDirSource::new([self.cache.path().to_path_buf()]).unwrap()
        }

        fn transaction(&self) -> Transaction<Planned> {
            let step = Step::Install {
                package: NAME.parse().unwrap(),
                reason: PackageInstallReason::Explicit,
            };
            Transaction::new(self.root.path(), self.db.path(), vec![step], Verification::Disabled)
                .ownership(Ownership::Inherit)
        }

        fn lock_path(&self) -> std::path::PathBuf {
            self.db.path().join(piko_db_write::LOCK_FILE)
        }
    }

    /// Records the order of the observer calls.
    #[derive(Default)]
    struct Calls(Vec<&'static str>);

    impl Observer for Calls {
        fn locked(&mut self) {
            self.0.push("locked");
        }
        fn verify(&mut self, _event: VerifyEvent) {
            if self.0.last() != Some(&"verify") {
                self.0.push("verify");
            }
        }
        fn verified(&mut self, _transaction: &Transaction<Verified<'_>>) {
            self.0.push("verified");
        }
        fn commit(&mut self, _event: Event<'_>) {
            if self.0.last() != Some(&"commit") {
                self.0.push("commit");
            }
        }
    }

    #[test]
    fn a_transaction_is_committed_and_the_lock_released() {
        let setup = Setup::new();
        let mut calls = Calls::default();

        let executed = execute(setup.transaction(), &setup.source(), &mut calls);

        let report = executed.outcome.unwrap();
        assert_eq!(report.installed.len(), 1);
        assert!(executed.lock_not_removed.is_none());
        assert_eq!(calls.0, ["locked", "verify", "verified", "commit"]);
        assert!(setup.root.path().join("usr/bin/foo").exists());
        assert!(!setup.lock_path().exists(), "the lock was not released");
    }

    #[test]
    fn a_transaction_with_no_step_takes_no_lock() {
        let setup = Setup::new();
        let empty = Transaction::new(
            setup.root.path(),
            setup.db.path(),
            Vec::new(),
            Verification::Disabled,
        );
        // A lock held elsewhere would refuse any transaction that asked for it.
        let held = DbLock::acquire(setup.db.path()).unwrap();
        let mut calls = Calls::default();

        let executed = execute(empty, &setup.source(), &mut calls);

        assert!(executed.outcome.unwrap().installed.is_empty());
        assert!(calls.0.is_empty());
        held.release().unwrap();
    }

    #[test]
    fn a_lock_held_elsewhere_refuses_the_transaction() {
        let setup = Setup::new();
        let held = DbLock::acquire(setup.db.path()).unwrap();
        let mut calls = Calls::default();

        let executed = execute(setup.transaction(), &setup.source(), &mut calls);

        let stopped = executed.outcome.unwrap_err();
        assert_eq!(stopped.left, Left::Refused);
        assert!(matches!(stopped.error, Error::Database(_)), "{:?}", stopped.error);
        assert!(calls.0.is_empty(), "the observer heard of a lock never taken: {:?}", calls.0);
        assert!(!setup.root.path().join("usr/bin/foo").exists());
        held.release().unwrap();
    }

    /// The window verification's own reads cannot cover: a stop requested once the last check
    /// is over. `execute` refuses before `stage` writes a journal.
    #[test]
    fn a_stop_requested_after_verification_is_refused_before_the_journal() {
        struct StopWhenVerified(piko_net::Cancel, usize);
        impl Observer for StopWhenVerified {
            fn verified(&mut self, _transaction: &Transaction<Verified<'_>>) {
                self.0.request();
            }
            fn commit(&mut self, _event: Event<'_>) {
                self.1 = self.1.saturating_add(1);
            }
        }

        let setup = Setup::new();
        let cancel = piko_net::Cancel::new();
        let transaction = setup.transaction().cancel(cancel.clone());

        let mut observer = StopWhenVerified(cancel, 0);
        let executed = execute(transaction, &setup.source(), &mut observer);

        let stopped = executed.outcome.unwrap_err();
        assert!(
            matches!(stopped.error, Error::Cancelled { completed: 0, total: 1 }),
            "{:?}",
            stopped.error
        );
        assert_eq!(stopped.left, Left::Refused);
        assert_eq!(observer.1, 0, "the commit started after the stop");
        assert!(crate::journal::read(setup.db.path()).unwrap().is_none(), "a journal was left");
        assert!(!setup.lock_path().exists(), "the lock was not released");
    }

    /// A stop between two steps leaves the journal, and is told apart from a failure.
    #[test]
    fn a_stop_between_two_steps_leaves_the_journal_and_says_so() {
        struct StopAtSecondStep(piko_net::Cancel);
        impl Observer for StopAtSecondStep {
            fn commit(&mut self, event: Event<'_>) {
                if matches!(event, Event::StepStarted { index: 1, .. }) {
                    self.0.request();
                }
            }
        }

        let setup = Setup::new();
        let names = ["aaa", "bbb", "ccc"];
        let caches: Vec<_> = names.iter().map(|name| cache_with_named(name, None)).collect();
        let source =
            CacheDirSource::new(caches.iter().map(|(cache, _)| cache.path().to_path_buf()))
                .unwrap();
        let steps = caches
            .iter()
            .map(|(_, file)| Step::Install {
                package: file.parse().unwrap(),
                reason: PackageInstallReason::Explicit,
            })
            .collect();
        let cancel = piko_net::Cancel::new();
        let transaction =
            Transaction::new(setup.root.path(), setup.db.path(), steps, Verification::Disabled)
                .ownership(Ownership::Inherit)
                .recording(crate::history::Recording::new(
                    setup.db.path(),
                    Some(setup.root.path().join("missing/pacman.log")),
                    crate::history::LocalZone::UTC,
                ))
                .cancel(cancel.clone());

        let executed = execute(transaction, &source, &mut StopAtSecondStep(cancel));

        let stopped = executed.outcome.unwrap_err();
        assert!(
            matches!(stopped.error, Error::Cancelled { completed: 2, total: 3 }),
            "{:?}",
            stopped.error
        );
        assert_eq!(stopped.left, Left::Cancelled);
        // What the two steps that ran did, and what went wrong, still reach the frontend.
        assert_eq!(stopped.report.installed.len(), 2);
        assert_eq!(stopped.report.warnings().len(), 1, "{:?}", stopped.report);
        assert!(crate::journal::read(setup.db.path()).unwrap().is_some());
        assert!(!setup.lock_path().exists(), "the lock was not released");
    }

    /// What a stopped commit left is read from the database directory, not from the error.
    #[test]
    fn what_a_commit_left_is_read_from_the_journal() {
        let cancelled = || Error::Cancelled { completed: 0, total: 1 };
        let failed = || Error::Io {
            path: std::path::PathBuf::from("/x"),
            action: crate::IoAction::Write,
            source: std::io::Error::other("full"),
        };

        let db = dbpath();
        let left = |error| Stopped::in_commit(error, db.path(), Report::default()).left;
        assert_eq!(left(cancelled()), Left::Unchanged);
        assert_eq!(left(failed()), Left::Unchanged);

        let root = tempfile::tempdir().unwrap();
        let mut journal =
            crate::journal::Journal::begin(db.path(), root.path(), &[], None).unwrap();
        assert_eq!(left(cancelled()), Left::Cancelled);
        assert_eq!(left(failed()), Left::PartWay);

        // A journal that could not be removed, of a commit whose first step never started.
        journal.stopped(0).unwrap();
        assert_eq!(left(cancelled()), Left::Unchanged);
        assert_eq!(left(failed()), Left::Unchanged);

        // A journal that cannot be read may name a step that ran.
        std::fs::write(db.path().join(crate::journal::JOURNAL_FILE), "hello\n").unwrap();
        assert_eq!(left(failed()), Left::PartWay);
    }
}
