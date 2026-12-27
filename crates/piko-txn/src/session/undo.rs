//! Undoing the newest transaction that is not undone yet.
//!
//! An undo is an ordinary transaction whose steps the history gives: it installs from the package
//! cache each version the transaction replaced or removed, and removes each package it installed.
//!
//! # Newest first, and nothing skipped
//!
//! Most Arch packages name their dependencies without a version. A package installed after an
//! upgrade can be built against the new version of a library, and no relation says so. An undo
//! of the upgrade alone would break it, and the solver would see nothing. So an undo always takes
//! the newest transaction, which leads back to a set of packages that was installed together. A
//! second undo takes the one before.
//!
//! For the same reason it refuses when it cannot know that set: a transaction of another tool, a
//! transaction the store does not describe, or a package that changed outside the history.
//!
//! # What does not come back
//!
//! The data a new version migrated and what a scriptlet did. A file that `--overwrite` replaced or
//! `--nosave` deleted comes back when [`crate::stash`] holds it.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use alpm_types::{Architecture, PackageFileName, PackageInstallReason};
use piko_db::local::LocalDatabase;
use piko_db::repo::RepoDatabase;
use piko_db::solve::{self, FilePackage, InstallFailure, Plan, Request, Universe, UniverseOptions};
use piko_db::{EntryName, Limits, config::DbUsage};
use piko_sig::Policy;

use super::{PrepareFailure, Settings, held};
use piko_i18n::Message;

use crate::extract::PackageLimits;
use crate::file_target::{self, FileTarget};
use crate::history::{Action, CALLER, LocalZone, Record, render_timestamp, undone};
use crate::source::{KeptCache, MAX_CACHE_ENTRIES, cached_packages};
use crate::stash::with_paths;
use crate::{Error, PackageOrigins, PackageSource, ReasonPolicy, TransactionPlan};

/// The transaction to undo, and what brings back the packages it replaced or removed.
///
/// [`find_undo`] returns it, and [`prepare_undo`] plans it.
#[derive(Debug)]
#[non_exhaustive]
pub struct Undo {
    /// The transaction this undoes.
    pub transaction: Record,
    /// Its id.
    id: String,
    /// The package files to install again, from the cache.
    pub files: Vec<FileTarget>,
    /// The names of the packages to remove.
    pub removals: Vec<String>,
    /// The names of the removed packages whose install reason the history does not hold. Each
    /// comes back as explicitly installed: a package wrongly marked as a dependency could be
    /// removed later as an orphan.
    pub assumed_explicit: Vec<String>,
    /// The files the transaction destroyed that come back from the stash, relative to the root.
    pub restored: Vec<PathBuf>,
    /// The files the transaction destroyed that the stash does not hold, relative to the root. An
    /// undo cannot bring them back.
    pub lost: Vec<PathBuf>,
    /// Whether the transaction can have destroyed files that the history does not name. Its
    /// command line allowed it, and the build of piko that ran it kept no copy.
    pub lost_unnamed: bool,
    /// The `.pacnew` and `.pacsave` files the transaction left and that are still there, inside
    /// the root. An undo changes none of them.
    pub left: Vec<PathBuf>,
    /// The install reason of each file in [`Undo::files`] that the history holds, by name. A
    /// package marked since is left out.
    reasons: HashMap<String, PackageInstallReason>,
}

impl Undo {
    /// The solver's view of each package file. The universe of [`prepare_undo`] borrows them.
    #[must_use]
    pub fn candidates(&self) -> Vec<&FilePackage> {
        self.files.iter().map(FileTarget::candidate).collect()
    }

    /// The sentence that names the transaction by its date, for a frontend that shows it beside a
    /// plan. `None` when the history does not date it.
    #[must_use]
    pub fn subject(&self, zone: LocalZone) -> Option<UndoNote> {
        let when = render_timestamp(self.transaction.started?, zone);
        Some(UndoNote::note(Message::new("txn-undo-subject").arg("when", when)))
    }

    /// What the undo does not bring back, and what follows it, to show before it is confirmed.
    ///
    /// The paths are joined onto `root`.
    #[must_use]
    pub fn notes(&self, root: &Path) -> Vec<UndoNote> {
        let files = |id, files: &[PathBuf]| with_paths(Message::new(id), files, root);
        let mut notes = Vec::new();
        if !self.assumed_explicit.is_empty() {
            let packages = self.assumed_explicit.join(", ");
            let message = Message::new("txn-undo-assumed-explicit").arg("packages", packages);
            notes.push(UndoNote::warning(message));
        }
        if !self.restored.is_empty() {
            notes.push(UndoNote::note(files("txn-undo-restored", &self.restored)));
        }
        if !self.lost.is_empty() {
            notes.push(UndoNote::warning(files("txn-undo-lost", &self.lost)));
        }
        if self.lost_unnamed {
            notes.push(UndoNote::warning(Message::new("txn-undo-lost-unnamed")));
        }
        if !self.left.is_empty() {
            notes.push(UndoNote::note(files("txn-undo-left", &self.left)));
        }
        notes.push(UndoNote::note(Message::new("txn-undo-limits")));
        if !self.files.is_empty() {
            notes.push(UndoNote::note(Message::new("txn-undo-partial-upgrade")));
        }
        notes
    }
}

/// One sentence of [`Undo::notes`].
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct UndoNote {
    /// Whether something does not come back as it was. Otherwise nothing is wrong.
    pub is_warning: bool,
    /// The sentence.
    pub message: Message,
}

impl UndoNote {
    const fn warning(message: Message) -> Self {
        Self { is_warning: true, message }
    }

    const fn note(message: Message) -> Self {
        Self { is_warning: false, message }
    }
}

/// The transaction that an undo takes now, and why it cannot be undone when it cannot.
///
/// [`next_undo`] returns it.
#[derive(Debug)]
#[non_exhaustive]
pub struct NextUndo<'a> {
    /// The transaction.
    pub transaction: &'a Record,
    /// Why it cannot be undone. `None` does not promise that it can: only [`find_undo`] looks for
    /// the packages.
    pub refused: Option<UndoFailure>,
}

/// Why no transaction can be undone. Nothing was changed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum UndoFailure {
    /// The history holds no transaction that changed a package and is not undone.
    #[error("there is no transaction to undo")]
    NothingToUndo,
    /// Another tool ran the transaction.
    #[error(
        "the last transaction was not run by piko ({}), and piko undoes only its own",
        piko_db::printable(tool)
    )]
    OtherTool {
        /// The tool, as the log names it.
        tool: String,
    },
    /// The log names the transaction, and the history store does not describe it: it was
    /// interrupted, its record could not be written, or it changed another database.
    #[error("the last transaction has no record in the history of this database")]
    NotRecorded,
    /// A package is not in the state the transaction left it in.
    #[error("{name} changed after the transaction, and the history does not say how")]
    Changed {
        /// The package.
        name: String,
    },
    /// The cache holds no usable copy of these packages, `<name>-<version>` each.
    #[error("the package cache does not hold {}", packages.join(", "))]
    NotCached {
        /// Every package that is missing.
        packages: Vec<String>,
    },
    /// The cache holds the package for several architectures, and the history does not say which
    /// one was installed.
    #[error("the package cache holds {package} for several architectures: {}", architectures.join(", "))]
    SeveralArchitectures {
        /// The package, `<name>-<version>`.
        package: String,
        /// The architectures.
        architectures: Vec<String>,
    },
    /// A package file of the cache, or the installed set, cannot be used.
    #[error(transparent)]
    Package(#[from] Error),
}

/// What one package was before the transaction, and what it left.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Change<'a> {
    name: &'a str,
    before: Option<&'a str>,
    after: Option<&'a str>,
}

/// The newest transaction that is not undone, whoever ran it.
#[derive(Debug)]
struct Newest<'a> {
    record: &'a Record,
    /// Every record from the transaction on, itself included.
    since: &'a [Record],
    /// Whether an undo of it stopped part way.
    resumed: bool,
    changes: Vec<Change<'a>>,
}

/// The transaction to undo.
#[derive(Debug)]
struct Selected<'a> {
    record: &'a Record,
    id: &'a str,
    /// Every record from the transaction on, itself included.
    since: &'a [Record],
    /// Whether an undo of it stopped part way.
    resumed: bool,
    changes: Vec<Change<'a>>,
}

impl Selected<'_> {
    /// Whether the install reason of `name` was changed outside a transaction since.
    fn marked(&self, name: &str) -> bool {
        self.since.iter().flat_map(|record| &record.marked).any(|marked| marked.name == name)
    }
}

/// The packages `records` changed, in the order first met, with the version each had before the
/// first record and after the last one. A package that ended where it started is left out.
fn net_changes<'a>(records: impl Iterator<Item = &'a Record>) -> Vec<Change<'a>> {
    let mut order: Vec<&str> = Vec::new();
    let mut changes: HashMap<&str, Change<'_>> = HashMap::new();
    for action in records.flat_map(|record| &record.actions) {
        let name = action.name();
        let after = match action {
            Action::Removed { .. } => None,
            _ => Some(action.version()),
        };
        changes.entry(name).and_modify(|change| change.after = after).or_insert_with(|| {
            order.push(name);
            let before = match action {
                Action::Installed { .. } => None,
                _ => action.previous().or_else(|| Some(action.version())),
            };
            Change { name, before, after }
        });
    }
    order
        .into_iter()
        .filter_map(|name| changes.remove(name))
        .filter(|change| change.before != change.after)
        .collect()
}

/// The newest transaction of `records`, oldest first, that changed a package and is not undone.
///
/// An undo that stopped part way leaves its transaction to undo. The steps it ran count as part of
/// that transaction, so the next undo makes only the changes that remain. A killed undo can have
/// removed a package and not recorded it: `is_installed` tells, and nothing remains to do for it.
fn newest(records: &[Record], is_installed: impl Fn(&str) -> bool) -> Option<Newest<'_>> {
    let undone = undone(records);
    for (index, record) in records.iter().enumerate().rev() {
        let is_undone = record.id.as_deref().is_some_and(|id| undone.contains(id));
        if is_undone || record.undoes.is_some() {
            continue;
        }
        let since = records.get(index..).unwrap_or_default();
        let partly =
            since.iter().filter(|later| later.undoes.is_some() && later.undoes == record.id);
        let resumed = partly.clone().next().is_some();
        let mut changes = net_changes(std::iter::once(record).chain(partly));
        if resumed {
            changes.retain(|change| change.before.is_some() || is_installed(change.name));
        }
        if changes.is_empty() {
            continue;
        }
        return Some(Newest { record, since, resumed, changes });
    }
    None
}

/// Refuses a transaction that piko did not run, or that the store does not describe.
fn accept(newest: Newest<'_>) -> Result<Selected<'_>, UndoFailure> {
    let Newest { record, since, resumed, changes } = newest;
    if record.tool != CALLER {
        return Err(UndoFailure::OtherTool { tool: record.tool.clone() });
    }
    let Some(id) = record.id.as_deref().filter(|_| record.detailed) else {
        return Err(UndoFailure::NotRecorded);
    };
    Ok(Selected { record, id, since, resumed, changes })
}

/// The transaction of `records` to undo.
fn select(
    records: &[Record],
    is_installed: impl Fn(&str) -> bool,
) -> Result<Selected<'_>, UndoFailure> {
    self::newest(records, is_installed).ok_or(UndoFailure::NothingToUndo).and_then(self::accept)
}

/// Refuses an installed set that is not the one `selected` left.
///
/// Each package it changed must have the version it left. After an undo that stopped part way, it
/// can also have the version to bring back: a killed undo completes a step before it records it. Each other package that no later record
/// names must have been installed before it ended: a later date is a transaction that no record
/// describes, of a tool that writes to another log.
fn check_unchanged(selected: &Selected<'_>, local: &LocalDatabase) -> Result<(), UndoFailure> {
    let changed = |name: &str| Err(UndoFailure::Changed { name: name.to_owned() });
    for change in &selected.changes {
        let installed = local.get_str(change.name).map(|package| package.version().to_string());
        let restored = selected.resumed && installed.as_deref() == change.before;
        if installed.as_deref() != change.after && !restored {
            return changed(change.name);
        }
    }

    let Some(finished) = selected.record.finished else { return Ok(()) };
    let named: HashSet<&str> =
        selected.since.iter().flat_map(|record| &record.actions).map(Action::name).collect();
    for package in local.iter() {
        let name = package.name().to_string();
        if !named.contains(name.as_str())
            && let Ok(desc) = package.desc()
            && let Ok(installed) = desc.install_date()
            && installed > finished
        {
            return changed(&name);
        }
    }
    Ok(())
}

/// Whether `command`, a recorded command line, let the transaction overwrite a file of the system
/// or delete an edited configuration file.
fn loses_files(command: &str) -> bool {
    command
        .split_whitespace()
        .any(|word| word == "--nosave" || word == "--overwrite" || word.starts_with("--overwrite="))
}

/// The cached file of each package in `wanted`, in the same order.
///
/// `architecture` is `None` when the history does not hold it.
fn cached_files(
    cache_dirs: &[PathBuf],
    wanted: &[(EntryName, Option<&Architecture>)],
) -> Result<Vec<(PathBuf, PackageFileName)>, UndoFailure> {
    let named: HashMap<&alpm_types::Name, usize> =
        wanted.iter().enumerate().map(|(index, (entry, _))| (entry.name(), index)).collect();
    let mut found: Vec<Vec<(PathBuf, PackageFileName)>> = vec![Vec::new(); wanted.len()];
    let position = |file: &PackageFileName| {
        let index = *named.get(file.name())?;
        let (entry, architecture) = wanted.get(index)?;
        let same = file.version() == entry.version()
            && architecture.is_none_or(|architecture| file.architecture() == architecture);
        same.then_some(index)
    };
    for (path, file) in
        cached_packages(cache_dirs, MAX_CACHE_ENTRIES, |file| position(file).is_some())
    {
        if let Some(files) = position(&file).and_then(|index| found.get_mut(index)) {
            files.push((path, file));
        }
    }

    let mut missing = Vec::new();
    let mut files = Vec::with_capacity(wanted.len());
    for ((entry, _), candidates) in wanted.iter().zip(found) {
        let mut architectures: Vec<String> =
            candidates.iter().map(|(_, file)| file.architecture().to_string()).collect();
        architectures.sort_unstable();
        architectures.dedup();
        if architectures.len() > 1 {
            let package = entry.as_str().to_owned();
            return Err(UndoFailure::SeveralArchitectures { package, architectures });
        }
        match candidates.into_iter().next() {
            Some(file) => files.push(file),
            None => missing.push(entry.as_str().to_owned()),
        }
    }
    if missing.is_empty() { Ok(files) } else { Err(UndoFailure::NotCached { packages: missing }) }
}

/// The transaction of `records` that an undo takes now, for a frontend that shows the history.
/// `None` when there is nothing to undo.
///
/// `records` is the whole history, as for [`find_undo`]. This reads no package of the cache.
#[must_use]
pub fn next_undo<'a>(records: &'a [Record], local: &LocalDatabase) -> Option<NextUndo<'a>> {
    let newest = self::newest(records, |name| local.get_str(name).is_some())?;
    let transaction = newest.record;
    let refused =
        self::accept(newest).and_then(|selected| self::check_unchanged(&selected, local)).err();
    Some(NextUndo { transaction, refused })
}

/// Finds the transaction to undo in `records`, and the cached packages that undo it.
///
/// `records` is the whole history, as [`crate::history::read`] returns it for a default
/// [`crate::history::Query`]: a filtered one hides the transaction that must be undone first.
/// `root` is where the transaction installed, and `dbpath` holds the stash.
///
/// Each cached package is held to `SigLevel`, and a missing signature is never accepted, even when
/// `SigLevel` accepts one: the cache holds whatever was downloaded into it. A signature is checked
/// when the undo runs, as for an install.
///
/// # Errors
///
/// [`UndoFailure`], naming the first thing that stops the undo. [`UndoFailure::NotCached`] names
/// every missing package.
pub fn find_undo(
    records: &[Record],
    local: &LocalDatabase,
    root: &Path,
    dbpath: &Path,
    settings: &Settings,
) -> Result<Undo, UndoFailure> {
    let selected = self::select(records, |name| local.get_str(name).is_some())?;
    self::check_unchanged(&selected, local)?;

    let record = selected.record;
    let mut removals = Vec::new();
    let mut wanted = Vec::new();
    let mut reasons = HashMap::new();
    let mut assumed_explicit = Vec::new();
    for change in &selected.changes {
        let Some(before) = change.before else {
            removals.push(change.name.to_owned());
            continue;
        };
        let entry = EntryName::parse(&format!("{}-{before}", change.name))
            .map_err(|_| UndoFailure::NotRecorded)?;
        let former = record.former.iter().find(|former| former.entry == entry);
        match former {
            // The user marked it after the transaction, so the installed version has the reason
            // to keep.
            Some(_) if change.after.is_some() && selected.marked(change.name) => {}
            Some(former) => {
                reasons.insert(change.name.to_owned(), former.reason);
            }
            // The installed version still has the reason, unless the transaction changed it.
            None if change.after.is_some() => {}
            None => assumed_explicit.push(change.name.to_owned()),
        }
        wanted.push((entry, former.map(|former| &former.architecture)));
    }

    let policy = Policy { optional: false, ..Policy::for_package(settings.signing.sig_level) };
    let limits = PackageLimits::default();
    let mut files = Vec::with_capacity(wanted.len());
    for (path, name) in self::cached_files(&settings.cache_dirs, &wanted)? {
        let file = file_target::load(&path, policy, &limits)?;
        // The transaction finds the file again by the name its `.PKGINFO` gives.
        if *file.file_name() != name {
            let reason = format!("its .PKGINFO describes {}", file.file_name());
            return Err(Error::UnusableSource { path, reason }.into());
        }
        files.push(file);
    }
    file_target::check_architecture(&files, &settings.architecture)?;

    let restored = crate::stash::files(dbpath, selected.id);
    let lost = record
        .destroyed
        .iter()
        .flatten()
        .filter(|path| !restored.contains(path))
        .cloned()
        .collect();

    Ok(Undo {
        transaction: record.clone(),
        id: selected.id.to_owned(),
        files,
        removals,
        assumed_explicit,
        restored,
        lost,
        lost_unnamed: record.destroyed.is_none()
            && record.command.as_deref().is_some_and(self::loses_files),
        left: record
            .pacnew
            .iter()
            .chain(&record.pacsave)
            .filter(|path| root.join(path).symlink_metadata().is_ok())
            .cloned()
            .collect(),
        reasons,
    })
}

/// A planned undo, for a frontend to show and confirm.
#[derive(Debug)]
#[non_exhaustive]
pub struct PreparedUndo<'a> {
    /// The installed packages and the cached ones. [`PreparedUndo::plan`] indexes it.
    pub universe: Universe<'a>,
    /// The steps.
    pub plan: Plan,
    /// The packages removed that a `HoldPkg` pattern covers. See [`super::Removable::held`].
    pub held: Vec<String>,
    undo: &'a Undo,
}

/// Plans `undo`. `candidates` is [`Undo::candidates`].
///
/// The solver sees the installed packages and the cached ones, never a repository. It can remove
/// no package the undo does not name, so a relation that would need one refuses the plan.
///
/// # Errors
///
/// [`PrepareFailure::Universe`] when the databases cannot be indexed, and
/// [`PrepareFailure::Install`] when the packages do not fit together.
pub fn prepare_undo<'a>(
    local: &'a LocalDatabase,
    undo: &'a Undo,
    candidates: &'a [&'a FilePackage],
    hold_pkg: &[String],
) -> Result<PreparedUndo<'a>, PrepareFailure> {
    let limits = Limits::default();
    let universe = Universe::build(
        local,
        std::iter::empty::<(DbUsage, &RepoDatabase)>(),
        UniverseOptions::new().limits(limits).files(candidates),
    )
    .map_err(PrepareFailure::Universe)?;

    let targets = universe.file_candidates();
    if targets.len() != undo.files.len() {
        return Err(PrepareFailure::Install(InstallFailure::LostFileCandidate));
    }
    let mut request = Request::new().allow_removals(false);
    for name in &undo.removals {
        if let Some(package) = universe.installed_named(name) {
            request = request.remove(package.id());
        }
    }
    for id in &targets {
        request = request.target(*id);
    }
    let planned = match solve::solve_with_removals(&universe, &request, &limits) {
        Ok(Ok(planned)) => planned,
        Ok(Err(encoded)) => {
            let diagnosis = Box::new(encoded.diagnose(&universe, &limits));
            return Err(PrepareFailure::Install(InstallFailure::Unsatisfiable(diagnosis)));
        }
        Err(error) => {
            return Err(PrepareFailure::Install(InstallFailure::Planner(Box::new(error))));
        }
    };
    // Every target is a named one here, so a package whose reason is unknown is explicit.
    let plan = Plan::assemble(&universe, &planned, &targets, &limits, &solve::NoCache);
    Ok(PreparedUndo { universe, plan, held: held(&undo.removals, hold_pkg), undo })
}

impl PreparedUndo<'_> {
    /// The transaction that makes the undo, for [`super::execute`]. It is recorded as the undo, and
    /// brings back [`Undo::restored`].
    ///
    /// Each package takes the install reason it had. When the history does not hold it, or the
    /// user marked the package since, a package that is still installed keeps the reason it has.
    ///
    /// # Errors
    ///
    /// As [`TransactionPlan::new`].
    pub fn transaction(&self, settings: &Settings) -> crate::Result<TransactionPlan> {
        let origins = PackageOrigins {
            repos: &[],
            sig_level: settings.signing.sig_level,
            files: &self.undo.files,
            gpg_dir: &settings.signing.gpg_dir,
            architectures: &settings.architecture,
        };
        let plan = TransactionPlan::new(
            &self.universe,
            &self.plan,
            &[],
            ReasonPolicy::AsResolved,
            origins,
        )?;
        Ok(plan.undoing(&self.undo.id, &self.undo.reasons))
    }

    /// The source the packages are read from: the cache directories.
    ///
    /// It downloads nothing. It also keeps a package that the transaction refuses, where an
    /// install deletes it to download it again: this copy can be the only one left.
    ///
    /// # Errors
    ///
    /// As [`crate::CacheDirSource::new`].
    pub fn source(&self, settings: &Settings) -> crate::Result<Box<dyn PackageSource>> {
        Ok(Box::new(KeptCache::new(settings.cache_dirs.iter().cloned())?))
    }
}

#[cfg(test)]
#[expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a failing assertion in a test should abort it loudly"
)]
mod tests {
    use super::*;
    use crate::history::Outcome;

    fn installed(name: &str, version: &str) -> Action {
        Action::Installed { name: name.to_owned(), version: version.to_owned() }
    }

    fn upgraded(name: &str, from: &str, to: &str) -> Action {
        Action::Upgraded { name: name.to_owned(), from: from.to_owned(), to: to.to_owned() }
    }

    fn removed(name: &str, version: &str) -> Action {
        Action::Removed { name: name.to_owned(), version: version.to_owned() }
    }

    /// A completed transaction of piko.
    fn record(id: &str, actions: Vec<Action>) -> Record {
        Record {
            id: Some(id.to_owned()),
            tool: CALLER.to_owned(),
            started: Some(0),
            finished: Some(0),
            command: None,
            undoes: None,
            actions,
            former: Vec::new(),
            marked: Vec::new(),
            destroyed: None,
            hooks: Vec::new(),
            pacnew: Vec::new(),
            pacnew_replaced: None,
            pacsave: Vec::new(),
            outcome: Outcome::Completed,
            detailed: true,
        }
    }

    fn undo_of(id: &str, undone: &str, actions: Vec<Action>) -> Record {
        Record { undoes: Some(undone.to_owned()), ..record(id, actions) }
    }

    fn selected(records: &[Record]) -> &str {
        select(records, |_| true).unwrap().id
    }

    #[test]
    fn each_undo_takes_the_newest_transaction_that_is_left() {
        let mut records = vec![
            record("a", vec![installed("foo", "1-1")]),
            record("b", vec![upgraded("foo", "1-1", "2-1")]),
        ];
        assert_eq!(selected(&records), "b");

        records.push(undo_of("c", "b", vec![upgraded("foo", "2-1", "1-1")]));
        assert_eq!(selected(&records), "a");

        records.push(record("d", vec![installed("bar", "1-1")]));
        assert_eq!(selected(&records), "d");

        records.push(undo_of("e", "d", vec![removed("bar", "1-1")]));
        records.push(undo_of("f", "a", vec![removed("foo", "1-1")]));
        assert!(matches!(select(&records, |_| true), Err(UndoFailure::NothingToUndo)));
    }

    /// The first undo restored `foo` and stopped. The next one has only `bar` to restore, and
    /// `foo` must be expected at the version the first one restored.
    #[test]
    fn an_undo_that_stopped_part_way_leaves_the_rest_to_undo() {
        let upgrade = vec![upgraded("foo", "1-1", "2-1"), upgraded("bar", "1-1", "2-1")];
        let stopped = Record {
            outcome: Outcome::Cancelled,
            ..undo_of("b", "a", vec![upgraded("foo", "2-1", "1-1")])
        };
        let records = [record("a", upgrade), stopped];

        let selected = select(&records, |_| true).unwrap();

        assert_eq!(selected.id, "a");
        let change = Change { name: "bar", before: Some("1-1"), after: Some("2-1") };
        assert_eq!(selected.changes, [change]);
    }

    /// A killed undo removed `bar` and did not record it. An undo with no step to run would never
    /// complete, and would hide every older transaction.
    #[test]
    fn a_removal_that_a_killed_undo_did_not_record_is_not_left_to_do() {
        let killed = Record {
            outcome: Outcome::Interrupted,
            detailed: false,
            ..undo_of("c", "b", Vec::new())
        };
        let records = [
            record("a", vec![installed("foo", "1-1")]),
            record("b", vec![installed("bar", "1-1")]),
            killed,
        ];
        assert_eq!(select(&records, |name| name != "bar").unwrap().id, "a");
        assert_eq!(selected(&records), "b");
    }

    /// A transaction that only reinstalled packages has no version to bring back.
    #[test]
    fn a_transaction_that_changed_no_version_is_passed_over() {
        let reinstalled = Action::Reinstalled { name: "foo".to_owned(), version: "1-1".to_owned() };
        let records = [
            record("a", vec![installed("foo", "1-1")]),
            record("b", vec![reinstalled]),
            record("c", Vec::new()),
        ];
        assert_eq!(selected(&records), "a");
    }

    /// Skipping it would undo an older transaction under packages built for the newer one.
    #[test]
    fn a_transaction_of_another_tool_is_never_skipped() {
        let mut records = vec![
            record("a", vec![installed("foo", "1-1")]),
            Record {
                id: None,
                tool: "ALPM".to_owned(),
                detailed: false,
                ..record("", vec![installed("bar", "1-1")])
            },
        ];
        assert!(
            matches!(select(&records, |_| true), Err(UndoFailure::OtherTool { tool }) if tool == "ALPM")
        );

        // An undone transaction after it does not hide it.
        records.push(record("c", vec![installed("baz", "1-1")]));
        records.push(undo_of("d", "c", vec![removed("baz", "1-1")]));
        assert!(matches!(select(&records, |_| true), Err(UndoFailure::OtherTool { .. })));
    }

    #[test]
    fn a_transaction_the_store_does_not_describe_is_refused() {
        let records = [Record { detailed: false, ..record("a", vec![installed("foo", "1-1")]) }];
        assert!(matches!(select(&records, |_| true), Err(UndoFailure::NotRecorded)));
    }

    #[test]
    fn a_command_line_that_can_lose_a_file_is_recognized() {
        assert!(loses_files("piko install foo --overwrite /usr/bin/foo"));
        assert!(loses_files("piko install --overwrite=* foo"));
        assert!(loses_files("piko remove --nosave foo"));
        assert!(!loses_files("piko remove -s overwrite nosave"));
    }

    fn cache(files: &[&str]) -> (tempfile::TempDir, Vec<PathBuf>) {
        let dir = tempfile::tempdir().unwrap();
        for file in files {
            std::fs::write(dir.path().join(file), b"").unwrap();
        }
        let path = dir.path().to_path_buf();
        (dir, vec![path])
    }

    /// Guessing would install a build this system never had.
    #[test]
    fn an_unknown_architecture_is_not_guessed() {
        let (_dir, dirs) = cache(&["foo-1-1-any.pkg.tar.zst", "foo-1-1-x86_64.pkg.tar.zst"]);
        let entry = EntryName::parse("foo-1-1").unwrap();

        let Err(UndoFailure::SeveralArchitectures { architectures, .. }) =
            cached_files(&dirs, &[(entry.clone(), None)])
        else {
            panic!("an architecture was guessed");
        };
        assert_eq!(architectures, ["any", "x86_64"]);

        let recorded: Architecture = "x86_64".parse().unwrap();
        let found = cached_files(&dirs, &[(entry, Some(&recorded))]).unwrap();
        assert_eq!(found.first().unwrap().1.to_string(), "foo-1-1-x86_64.pkg.tar.zst");
    }

    #[test]
    fn every_missing_package_is_named() {
        let (_dir, dirs) = cache(&["foo-1-1-any.pkg.tar.zst", "bar-2-1-any.pkg.tar.zst"]);
        let wanted: Vec<_> = ["foo-1-1", "bar-1-1", "baz-1-1"]
            .map(|entry| (EntryName::parse(entry).unwrap(), None))
            .into();

        let Err(UndoFailure::NotCached { packages }) = cached_files(&dirs, &wanted) else {
            panic!("a missing package was not refused");
        };
        assert_eq!(packages, ["bar-1-1", "baz-1-1"]);
    }
}
