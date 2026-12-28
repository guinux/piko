//! Changing why packages are installed, outside a transaction.

use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};

use alpm_types::PackageInstallReason;
use piko_db::local::LocalDatabase;
use piko_db::{EntryName, Limits};
use piko_db_write::{DbLock, LocalDbWriter};

use crate::Error;
use crate::history::{self, Entry, Marked, Outcome, Problem, Recording};

/// What [`mark`] did.
#[derive(Debug, Default)]
#[non_exhaustive]
#[must_use = "`stopped` holds the failure of a write"]
pub struct Marking {
    /// The names of the packages whose install reason changed.
    pub changed: Vec<String>,
    /// The names of the packages that already had the reason. Nothing was written for them.
    pub unchanged: Vec<String>,
    /// The name of the package whose entry could not be written, and why. The packages after it
    /// were not tried, and are in neither list.
    pub stopped: Option<(String, Error)>,
    /// Why the history does not hold this change. An undo can then bring the old reason back.
    pub history_problem: Option<Problem>,
    /// As [`super::Executed::lock_not_removed`].
    pub lock_not_removed: Option<piko_db_write::Error>,
}

/// Records `reason` as the install reason of each installed package `names` holds, under
/// `db.lck`: `pacman -D --asdeps` and `--asexplicit`.
///
/// A refusal comes before the first write, so it changes nothing. Each entry is then replaced
/// whole, one after the other: a write that fails leaves the packages before it changed, and
/// [`Marking::stopped`] says so.
///
/// `recording` names the history store, where the change goes for a later undo. `root` is the
/// installation root the store records. Nothing is written to the log.
///
/// # Errors
///
/// [`Error::Database`] if the lock cannot be taken or the database cannot be written to,
/// [`Error::UnfinishedTransaction`] or [`Error::JournalUnreadable`] if a transaction stopped
/// part-way, [`Error::LocalDatabaseUnreadable`] if the database cannot be opened,
/// [`Error::NotInstalled`] with every name that no package has, and [`Error::UnreadableEntry`] if
/// the reason of a package cannot be read.
pub fn mark(
    root: &Path,
    dbpath: &Path,
    names: &[String],
    reason: PackageInstallReason,
    recording: &Recording,
) -> crate::Result<Marking> {
    let lock = DbLock::acquire(dbpath).map_err(Error::Database)?;
    let mut marking = self::mark_locked(root, dbpath, &lock, names, reason, recording)?;
    marking.lock_not_removed = lock.release().err();
    Ok(marking)
}

/// [`mark`] once `db.lck` is held.
fn mark_locked(
    root: &Path,
    dbpath: &Path,
    lock: &DbLock,
    names: &[String],
    reason: PackageInstallReason,
    recording: &Recording,
) -> crate::Result<Marking> {
    // The commands that finish such a transaction give each package the reason its journal holds.
    crate::journal::refuse_if_present(dbpath)?;
    let path = dbpath.join("local");
    let local = LocalDatabase::open(&path).map_err(|error| Error::local_db(path.clone(), error))?;

    let mut marking = Marking::default();
    let entries = self::entries_to_change(&local, names, reason, &mut marking.unchanged)?;
    if entries.is_empty() {
        return Ok(marking);
    }

    let writer = LocalDbWriter::new(dbpath, lock, Limits::default()).map_err(Error::Database)?;
    let started = history::now();
    for entry in entries {
        let name = entry.name_str().to_owned();
        if let Err(error) = writer.set_install_reason(entry, reason) {
            marking.stopped = Some((name, Error::Database(error)));
            break;
        }
        marking.changed.push(name);
    }
    if !marking.changed.is_empty() {
        marking.history_problem =
            self::record(root, dbpath, started, &marking, reason, recording).err();
    }
    Ok(marking)
}

/// The entries of `names` that do not have `reason` yet, each once, in the order named. The names
/// of the others go to `unchanged`.
fn entries_to_change<'a>(
    local: &'a LocalDatabase,
    names: &[String],
    reason: PackageInstallReason,
    unchanged: &mut Vec<String>,
) -> crate::Result<Vec<&'a EntryName>> {
    let mut seen = std::collections::HashSet::new();
    let mut missing = Vec::new();
    let mut entries = Vec::new();
    for name in names.iter().filter(|name| seen.insert(name.as_str())) {
        let Some(package) = local.get_str(name) else {
            missing.push(name.clone());
            continue;
        };
        let recorded = package.eager().map_err(|error| Error::UnreadableEntry {
            entry: package.entry().as_str().to_owned(),
            reason: piko_db::with_causes(&error),
        })?;
        if recorded.recorded_install_reason() == Some(reason) {
            unchanged.push(name.clone());
        } else {
            entries.push(package.entry());
        }
    }
    if missing.is_empty() { Ok(entries) } else { Err(Error::NotInstalled { names: missing }) }
}

/// Appends the packages `marking` changed to the history store, if `recording` names one.
fn record(
    root: &Path,
    dbpath: &Path,
    started: i64,
    marking: &Marking,
    reason: PackageInstallReason,
    recording: &Recording,
) -> Result<(), Problem> {
    /// Tells apart two calls of one process in the same second: a reader joins records by id.
    static CALLS: AtomicU32 = AtomicU32::new(0);

    let Some(path) = &recording.store else { return Ok(()) };
    let call = CALLS.fetch_add(1, Ordering::Relaxed);
    let entry = Entry {
        id: format!("{started}-{}-mark{call}", std::process::id()),
        started,
        finished: Some(history::now()),
        root: root.to_path_buf(),
        dbpath: dbpath.to_path_buf(),
        command: recording.command.clone(),
        undoes: None,
        set_before: None,
        actions: Vec::new(),
        former: Vec::new(),
        marked: marking.changed.iter().map(|name| Marked { name: name.clone(), reason }).collect(),
        destroyed: Some(Vec::new()),
        pacnew: Vec::new(),
        pacnew_replaced: Some(Vec::new()),
        pacsave: Vec::new(),
        hooks: Vec::new(),
        outcome: match &marking.stopped {
            None => Outcome::Completed,
            Some((_, error)) => Outcome::Failed { reason: piko_db::with_causes(error) },
        },
    };
    history::store::append(path, &entry, recording.zone).map_err(|error| Problem::Store {
        path: path.clone(),
        reason: piko_db::with_causes(&error),
    })
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;
    use crate::history::LocalZone;
    use PackageInstallReason::{Depend, Explicit};

    /// A database with `aaa` and `bbb` explicit, and `ccc` a dependency.
    fn database() -> tempfile::TempDir {
        let db = tempfile::tempdir().unwrap();
        let local = db.path().join("local");
        std::fs::create_dir(&local).unwrap();
        std::fs::write(local.join("ALPM_DB_VERSION"), "9\n").unwrap();
        for (name, reason) in [("aaa", Explicit), ("bbb", Explicit), ("ccc", Depend)] {
            let package = piko_db::fixture::PackageSpec::new(name, "1.0.0-1").reason(reason);
            let entry = local.join(package.entry());
            std::fs::create_dir(&entry).unwrap();
            std::fs::write(entry.join("desc"), package.local_desc()).unwrap();
        }
        db
    }

    fn run(
        db: &tempfile::TempDir,
        names: &[&str],
        reason: PackageInstallReason,
    ) -> crate::Result<Marking> {
        let names: Vec<String> = names.iter().map(ToString::to_string).collect();
        let recording = Recording::new(db.path(), None, LocalZone::UTC);
        mark(Path::new("/"), db.path(), &names, reason, &recording)
    }

    fn reason_of(db: &tempfile::TempDir, name: &str) -> PackageInstallReason {
        let local = LocalDatabase::open(db.path().join("local")).unwrap();
        local.get_str(name).unwrap().eager().unwrap().install_reason()
    }

    fn marks(db: &tempfile::TempDir) -> Vec<Vec<Marked>> {
        let store = history::store::path(db.path());
        history::read(None, Some(&store), &history::Query::default())
            .unwrap()
            .into_iter()
            .map(|record| record.marked)
            .collect()
    }

    #[test]
    fn a_mark_changes_the_reason_and_is_recorded() {
        let db = database();

        let marking = run(&db, &["aaa", "ccc", "aaa"], Depend).unwrap();
        assert_eq!(marking.changed, ["aaa"]);
        assert_eq!(marking.unchanged, ["ccc"]);
        assert!(marking.stopped.is_none() && marking.history_problem.is_none());
        assert_eq!((reason_of(&db, "aaa"), reason_of(&db, "bbb")), (Depend, Explicit));

        // In the same second, and still two records.
        assert_eq!(run(&db, &["aaa"], Explicit).unwrap().changed, ["aaa"]);
        assert_eq!(reason_of(&db, "aaa"), Explicit);
        let marked = |reason| vec![Marked { name: "aaa".to_owned(), reason }];
        assert_eq!(marks(&db), [marked(Depend), marked(Explicit)]);
        assert!(!db.path().join(piko_db_write::LOCK_FILE).exists(), "the lock was not released");
    }

    /// Every missing name is given at once, and no package before the first is changed.
    #[test]
    fn a_name_that_is_not_installed_refuses_the_whole_mark() {
        let db = database();
        let refused = run(&db, &["aaa", "nosuch", "bbb", "other"], Depend);
        assert!(
            matches!(&refused, Err(Error::NotInstalled { names }) if *names == ["nosuch", "other"]),
            "{refused:?}"
        );
        assert_eq!((reason_of(&db, "aaa"), reason_of(&db, "bbb")), (Explicit, Explicit));
        assert!(marks(&db).is_empty());
        assert!(!db.path().join(piko_db_write::LOCK_FILE).exists(), "the lock was not released");
    }

    /// An unusable reason reads as explicit, but the entry does not record it, so a mark as
    /// explicit writes it.
    #[test]
    fn a_mark_as_explicit_repairs_an_unusable_reason() {
        let db = database();
        let desc = db.path().join("local/ccc-1.0.0-1/desc");
        let text = std::fs::read_to_string(&desc).unwrap();
        std::fs::write(&desc, text.replace("%REASON%\n1\n", "%REASON%\n7\n")).unwrap();
        assert_eq!(reason_of(&db, "ccc"), Explicit);

        assert_eq!(run(&db, &["ccc"], Explicit).unwrap().changed, ["ccc"]);
        assert!(!std::fs::read_to_string(&desc).unwrap().contains("%REASON%"));
    }

    #[test]
    fn a_package_that_has_the_reason_is_not_written_again() {
        use std::os::unix::fs::MetadataExt as _;

        let db = database();
        let desc = db.path().join("local/ccc-1.0.0-1/desc");
        let before = std::fs::metadata(&desc).unwrap().ino();

        assert_eq!(run(&db, &["ccc"], Depend).unwrap().unchanged, ["ccc"]);

        assert_eq!(std::fs::metadata(&desc).unwrap().ino(), before);
        assert!(marks(&db).is_empty());
    }

    #[test]
    fn a_held_lock_or_an_unfinished_transaction_refuses_the_mark() {
        let db = database();
        let held = DbLock::acquire(db.path()).unwrap();
        assert!(matches!(run(&db, &["aaa"], Depend), Err(Error::Database(_))));
        held.release().unwrap();

        std::fs::write(db.path().join(crate::journal::JOURNAL_FILE), "not a journal\n").unwrap();
        assert!(matches!(
            run(&db, &["aaa"], Depend),
            Err(Error::UnfinishedTransaction { .. } | Error::JournalUnreadable { .. })
        ));
        assert_eq!(reason_of(&db, "aaa"), Explicit);
    }

    /// The first package is changed for good, so the report and the history both say so.
    #[test]
    fn a_write_that_fails_reports_the_packages_already_marked() {
        use std::os::unix::fs::PermissionsExt as _;

        // Root writes to a directory whatever its mode.
        if rustix::process::geteuid().is_root() {
            return;
        }
        let db = database();
        let locked = db.path().join("local/bbb-1.0.0-1");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();

        let marking = run(&db, &["aaa", "bbb"], Depend).unwrap();

        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(marking.changed, ["aaa"]);
        assert_eq!(marking.stopped.unwrap().0, "bbb");
        assert_eq!(marks(&db), [vec![Marked { name: "aaa".to_owned(), reason: Depend }]]);
    }
}
