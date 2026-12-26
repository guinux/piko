//! Applies one step of a staged transaction.
//!
//! [`Transaction<Staged>`](super::Transaction)'s `commit` decides *what* happens and in what
//! order. This module does one package's worth of it. This is where the typestate ends and the
//! work begins. Everything here runs with the lock already held, the journal already written,
//! and the plan already verified. Nothing here re-checks any of that.
//!
//! Three of these rules are libalpm's. They are the scriptlet ordering, the fake removal an
//! upgrade performs before extracting, and what a removal does with `%BACKUP%`. Each is cited
//! at the call site that implements it.

use std::{
    collections::{BTreeMap, BTreeSet},
    os::unix::ffi::OsStrExt as _,
    path::{Path, PathBuf},
};

use alpm_types::PackageInstallReason;
use piko_db::{EntryName, Limits};
use piko_db_write::{DbLock, LocalDbWriter};

use super::{
    BackupProblem, Doomed, Patterns, Prepared, RemovalProblem, Replacement, Report, ScriptletRun,
};
use crate::{
    Obstacle,
    error::{Error, Result},
    exec::Runner,
    extract::{Ownership, apply::Held},
    hash::MAX_BACKUP_BYTES,
    history::now,
    install::{Extraction, Filesystems, Filters},
    kept_modules::Kept,
    progress::Event,
    record::{self, InstallFacts},
    remove::{RemovalContext, RemovalDisposition, decide_removal},
    rootfs::{Resolved, RootDir},
    scriptlet,
};

/// Everything one install step needs, gathered so the function keeps a readable signature.
pub(super) struct InstallStep<'a> {
    pub(super) root: &'a RootDir,
    pub(super) dbpath: &'a Path,
    pub(super) lock: &'a DbLock,
    pub(super) package: &'a Prepared,
    pub(super) reason: PackageInstallReason,
    pub(super) ownership: Ownership,
    /// Paths the fake removal must leave alone because another step now owns them.
    pub(super) skip_remove: &'a BTreeSet<PathBuf>,
    /// The files that stay for the running kernel.
    pub(super) kept: Option<&'a Kept>,
    /// `NoExtract`/`NoUpgrade`, obeyed by both the fake removal and the extraction.
    pub(super) patterns: &'a Patterns,
    /// Whether each file of the old version stays until its new version takes its place. See
    /// [`crate::restart::needed_to_start`].
    pub(super) replace_in_place: bool,
    /// `None` when scriptlets are turned off.
    pub(super) runner: Option<&'a Runner>,
}

/// Installs one package's files, the first half of an install step.
///
/// The step has two halves, so that a transaction can flush the files of several packages with
/// one `syncfs`. This half runs `pre_install`/`pre_upgrade`, takes the old version apart, and
/// extracts the new one. It flushes nothing. It returns the filesystems it wrote into, which the
/// caller must flush before [`publish_step`] records the package.
///
/// The scriptlet sequence follows `add.c`: `pre_install`/`pre_upgrade` before a byte is
/// extracted, `post_install`/`post_upgrade` after the database entry is written. Which of each
/// pair runs depends on whether a version was already installed, not on whether the version is
/// going up. That is what libalpm passes, and what `alpm-hooks(5)` means by "upgrade".
///
/// An upgrade also takes the old version apart first. See the fake removal below.
pub(super) fn extract_step(
    step: &InstallStep<'_>,
    report: &mut Report,
    progress: &mut dyn FnMut(Event<'_>),
) -> Result<(Extraction, Filesystems)> {
    let old_version = step.replaced_version();
    let is_upgrade = old_version.is_some();

    // From the archive, before extraction (`add.c:495`). The version comes from the `.PKGINFO`
    // that `verify` already parsed, so nothing is read twice.
    let before = scriptlet::Kind::before_install(is_upgrade);
    step.scriptlets(old_version.as_deref()).run(before, report, progress);

    // The fake remove transaction runs at exactly libalpm's point in the sequence
    // (`add.c:508`): after `pre_upgrade`, before a single byte is extracted. Both edges
    // matter. Run it earlier and the scriptlet faces a half-dismantled package. Run it later
    // and it deletes the files the extraction just wrote.
    //
    // libalpm unlinks every file here, the ones the new version also ships included. Until the
    // extraction writes them again, `glibc` has no `ld-linux` and no `libc.so.6`: no program
    // starts, and a system stopped there does not boot. Measured for `glibc` on btrfs: about
    // 115 ms. So a package the system needs to start keeps those files, and each new one takes
    // the place of the old one with a rename.
    let mut left_to_replace = Vec::new();
    if let Some(old) = step.package.replaces.as_ref() {
        let removed = remove_files(
            step.root,
            report,
            &Removal {
                files: &old.files,
                backups: &old.backups,
                shared_directories: &old.shared_directories,
                skip_remove: step.skip_remove,
                kept: step.kept,
                replacement: Some(step.package.as_replacement(step.replace_in_place)),
                patterns: step.patterns,
                // libalpm reads `ALPM_TRANS_FLAG_NOSAVE` here. `-S` has no way to set it.
                no_save: false,
            },
        );
        report.pacsaves.extend(removed.pacsaves);
        left_to_replace = removed.left_to_replace;
    }

    // The configured policy and the two packages' own `%BACKUP%` declarations, turned into
    // the predicates extraction asks. `old_backup_hash` is the load-bearing one. It is the
    // only baseline that distinguishes a config file the user edited from one they never
    // touched. Without it, every upgrade would silently overwrite the former.
    let old_backups = step.package.replaces.as_ref().map(|old| &old.backups);
    let filters = Filters {
        no_extract: &|path| step.patterns.skips(path),
        no_upgrade: &|path| step.patterns.preserves(path),
        old_backup_hash: &|path| old_backups.and_then(|backups| backups.get(path).cloned()),
        is_backup: &|path| step.package.backups.contains(path.to_string_lossy().as_ref()),
    };

    let (extraction, written) = crate::install::install_unflushed(
        &step.package.path,
        step.root,
        &filters,
        step.ownership,
        &step.package.limits,
        if step.replace_in_place { Held::together(step.root) } else { Held::one_by_one(step.root) },
    )?;
    remove_unwritten(step.root, &left_to_replace, &extraction, &mut report.removal_problems);

    // The one place a `.pacnew` is collected. The recorder, the terminal and the transaction's
    // report all read this list rather than deriving it from the outcomes again.
    report.pacnews.extend(extraction.pacnews().map(Path::to_path_buf));
    Ok((extraction, written))
}

/// Records one installed package in the database, the second half of an install step.
///
/// The files [`extract_step`] wrote must be on disk already: the entry written here says the
/// package is installed. Then `post_install`/`post_upgrade` runs, as in `add.c`. The steps after
/// this one in its group are extracted by then, which is not so in libalpm.
pub(super) fn publish_step(
    step: &InstallStep<'_>,
    extraction: &Extraction,
    report: &mut Report,
    progress: &mut dyn FnMut(Event<'_>),
) -> Result<()> {
    let old_version = step.replaced_version();
    let is_upgrade = old_version.is_some();

    // The `.PKGINFO` was parsed at verify time, so nothing here can refuse the package on its
    // own metadata. Refusing it here would happen after the payload above is already written.
    let entry = &step.package.entry;

    let facts = InstallFacts {
        install_date: now(),
        reason: step.reason,
        // This records what was actually done, not what was configured. A package accepted
        // because the policy asked for nothing gets `none`, same as one nobody checked.
        validation: step.package.validation.recorded(),
    };

    let writer = LocalDbWriter::new(step.dbpath, step.lock, Limits::default())?;
    // The entry being replaced is the one installed **under this name**, whatever its version.
    // Removing only an entry with the *new* name and version leaves `foo-1.0.0-1` and
    // `foo-2.0.0-1` side by side after an upgrade. The reader then reports the older of the
    // two.
    let previous = step.package.replaces.as_ref().map(|old| &old.entry);

    // Staged rather than written one file at a time. An entry is three or four files, and
    // `write_record`/`write_raw` each pay an `fsync` of the data *and* of the directory. One
    // `EntryWrite` pays one directory `fsync` for the whole entry and overlaps the data ones.
    // Measured: 260 ms -> 113 ms for a 42-package upgrade on btrfs. It also gives a stronger
    // crash-safety property. The entry is built outside `local/` and moved in whole, after the
    // one it replaces is moved out. So an interruption leaves the old entry, no entry, or the
    // new one, and never an entry without its `desc`, which would refuse every later plan.
    let mut staged = writer.entry_write(entry, previous)?;
    // `verify` already refused a package whose entry cannot be written (`record::check`), so
    // these two fail only if that check and these builders disagree.
    let unwritable = |kind: &str, source| piko_db_write::Error::Record {
        path: writer.entry_path(entry).join(kind),
        source,
    };
    let desc =
        record::desc(&step.package.info, &facts).map_err(|source| unwritable("desc", source))?;
    let files = record::files(extraction).map_err(|source| unwritable("files", source))?;
    staged.record(&desc)?;
    staged.record(&files)?;

    // `.MTREE`, `.INSTALL` and `.CHANGELOG` belong in the entry under their libalpm names
    // (`add.c:194`), not in the root. These three are the whole list `extract_db_file`
    // redirects; every other `.`-prefixed member is reserved and skipped.
    //
    // Each keeps the time the archive gave it, so the entry agrees with the `ALPM-MTREE` data
    // that describes it. `pacman -Qc` reads `changelog`, and `piko check` reads the times.
    for (member, stored) in
        [(".MTREE", "mtree"), (".INSTALL", "install"), (".CHANGELOG", "changelog")]
    {
        if let Some(captured) = extraction.metadata.get(member) {
            staged.raw(stored, &captured.contents, captured.modified())?;
        }
    }
    staged.commit()?;

    // `add.c:667` runs this from the copy now in the database entry. piko runs the same bytes it
    // just wrote there, so this is the same file without a second read.
    let after = scriptlet::Kind::after_install(is_upgrade);
    step.scriptlets(old_version.as_deref()).run(after, report, progress);

    Ok(())
}

/// The `.INSTALL` scriptlet of one step's package, and how its functions are called.
struct Scriptlets<'a> {
    /// `None` when scriptlets are turned off.
    runner: Option<&'a Runner>,
    root: &'a RootDir,
    package: &'a str,
    /// `None` when the package ships none.
    script: Option<&'a [u8]>,
    version: &'a str,
    /// The version this one replaces, for an upgrade.
    old_version: Option<&'a str>,
}

impl Scriptlets<'_> {
    /// Runs one function, if the scriptlet declares it, recording the outcome and reporting it as
    /// it happens.
    fn run(&self, kind: scriptlet::Kind, report: &mut Report, progress: &mut dyn FnMut(Event<'_>)) {
        let &Self { runner, root, package, script, version, old_version } = self;
        let (Some(runner), Some(script)) = (runner, script) else { return };
        if !scriptlet::declares(script, kind.as_str()) {
            return;
        }
        progress(Event::ScriptletStarted { package, kind });
        let Some(outcome) =
            scriptlet::run(runner, root, script, kind, version, old_version, &mut |line| {
                progress(Event::ScriptletOutputLine { package, kind, line });
            })
        else {
            return;
        };
        progress(Event::ScriptletFinished { package, kind, outcome: &outcome });
        report.scriptlets.push(ScriptletRun { package: package.to_owned(), kind, outcome });
    }
}

impl<'a> InstallStep<'a> {
    /// The version this install replaces, if any.
    fn replaced_version(&self) -> Option<String> {
        self.package.replaces.as_ref().map(|old| old.entry.version().to_string())
    }

    /// The scriptlet of the package this step installs. `old_version` is [`Self::replaced_version`].
    fn scriptlets<'b>(&'b self, old_version: Option<&'b str>) -> Scriptlets<'b>
    where
        'a: 'b,
    {
        Scriptlets {
            runner: self.runner,
            root: self.root,
            package: &self.package.name,
            script: self.package.script.as_deref(),
            version: &self.package.version,
            old_version,
        }
    }
}

/// Everything one removal step needs, mirroring [`InstallStep`].
#[derive(Clone, Copy)]
pub(super) struct RemoveStep<'a> {
    pub(super) root: &'a RootDir,
    pub(super) dbpath: &'a Path,
    pub(super) lock: &'a DbLock,
    /// The installed entry to take away.
    pub(super) entry: &'a EntryName,
    /// Its `%FILES%`, `%BACKUP%` and scriptlet, read at `verify`.
    pub(super) doomed: &'a Doomed,
    /// `-Rn`: suppress `.pacsave` files.
    pub(super) no_save: bool,
    /// Paths an install step in this same transaction now owns.
    pub(super) skip_remove: &'a BTreeSet<PathBuf>,
    /// The files that stay for the running kernel.
    pub(super) kept: Option<&'a Kept>,
    /// `NoUpgrade` protects a file from removal too (`remove.c:592`).
    pub(super) patterns: &'a Patterns,
    /// `None` when scriptlets are turned off.
    pub(super) runner: Option<&'a Runner>,
}

/// Removes one installed package and its entry.
///
/// `skip_remove` names paths this same transaction has handed to another package. Deleting one
/// would remove a file the new owner has just installed and still claims. See
/// [`crate::conflict::Check::skip_remove`].
///
/// `pre_remove` runs before the first file goes, and `post_remove` runs after the entry is
/// gone, matching `remove.c:711` and `:731`. Both read the scriptlet from the database entry,
/// which is where the install put it. So `post_remove` is read *before* the entry is deleted.
pub(super) fn remove_step(
    step: &RemoveStep<'_>,
    report: &mut Report,
    progress: &mut dyn FnMut(Event<'_>),
) -> Result<(usize, Vec<PathBuf>)> {
    let &RemoveStep {
        root,
        dbpath,
        lock,
        entry,
        doomed,
        no_save,
        skip_remove,
        kept,
        patterns,
        runner,
    } = step;

    // Everything below was read at `verify`, so this function opens no database. A `-Rcs` of 35
    // packages would otherwise read the installed set 35 times.
    let (package, version) = (entry.name().to_string(), entry.version().to_string());
    let scriptlets = Scriptlets {
        runner,
        root,
        package: &package,
        script: doomed.script.as_deref(),
        version: &version,
        old_version: None,
    };
    scriptlets.run(scriptlet::Kind::PreRemove, report, progress);

    let removed = remove_files(
        root,
        report,
        &Removal {
            files: &doomed.installed.files,
            backups: &doomed.installed.backups,
            shared_directories: &doomed.installed.shared_directories,
            skip_remove,
            kept,
            // A real removal, so there is no `newpkg`. Nothing is spared for a successor.
            replacement: None,
            patterns,
            no_save,
        },
    );

    let writer = LocalDbWriter::new(dbpath, lock, Limits::default())?;
    writer.remove_entry(entry)?;
    scriptlets.run(scriptlet::Kind::PostRemove, report, progress);
    Ok((removed.touched, removed.pacsaves))
}

/// One package's files, and the rules that decide what happens to each.
///
/// Shared by the two callers `remove_package_files` (`remove.c:611`) has: a real removal, and
/// the fake one an upgrade runs first. The two differ only in `replacement`.
struct Removal<'a> {
    /// The paths to consider, in `%FILES%` order. The walk goes backwards through them.
    files: &'a [PathBuf],
    /// The removed package's `%BACKUP%` hashes — the baseline a `.pacsave` decision needs.
    backups: &'a BTreeMap<PathBuf, String>,
    /// Its directories another installed package also owns, without the trailing `/`.
    shared_directories: &'a BTreeSet<PathBuf>,
    /// Paths another step of this transaction has taken over.
    skip_remove: &'a BTreeSet<PathBuf>,
    /// The files that stay for the running kernel.
    kept: Option<&'a Kept>,
    /// The package taking this one's place, for an upgrade's fake removal.
    replacement: Option<Replacement<'a>>,
    /// The configured patterns. Only `NoUpgrade` is consulted (`remove.c:592`).
    patterns: &'a Patterns,
    /// Whether `.pacsave` files are suppressed (`-Rn`).
    no_save: bool,
}

/// What [`remove_files`] did with one package's files.
#[derive(Debug, Default)]
struct RemovedFiles {
    /// How many files are gone: unlinked, or renamed to a `.pacsave`.
    touched: usize,
    /// The `.pacsave` files created.
    pacsaves: Vec<PathBuf>,
    /// The files left for the extraction that follows, which replaces each one.
    left_to_replace: Vec<PathBuf>,
}

/// Applies one package's file removals.
///
/// Every decision belongs to [`decide_removal`]. This function only asks the filesystem the
/// questions that function's inputs are made of, then does what it says.
///
/// A file that stays on disk against the decision lands on `report`, as a [`BackupProblem`] or a
/// [`RemovalProblem`]. A removal is never failed by one, as in libalpm: the package is going away
/// either way. The entry goes too, so the report is the last thing that names the file.
fn remove_files(root: &RootDir, report: &mut Report, removal: &Removal<'_>) -> RemovedFiles {
    let mut removed = RemovedFiles::default();

    // Reverse order, so a directory is considered only after everything inside it.
    for path in removal.files.iter().rev() {
        let Examined { trimmed, resolved, disposition } = match examine(root, removal, path) {
            Ok(examined) => examined,
            Err(problem) => {
                report.removal_problems.extend(problem);
                continue;
            }
        };
        match disposition {
            RemovalDisposition::Unlink => {
                if unlink(&resolved, &trimmed, &mut report.removal_problems) {
                    removed.touched = removed.touched.saturating_add(1);
                }
            }
            RemovalDisposition::LeaveToReplacement => removed.left_to_replace.push(trimmed),
            RemovalDisposition::SaveAsPacsave => {
                if let Some(saved) =
                    save_as_pacsave(&resolved, &trimmed, &mut report.backup_problems)
                {
                    removed.pacsaves.push(saved);
                    removed.touched = removed.touched.saturating_add(1);
                }
            }
            RemovalDisposition::RemoveDirectoryIfEmpty => {
                // Failure is ordinary here: another package may still own something inside.
                let _ = rustix::fs::unlinkat(
                    resolved.dir(),
                    resolved.name(),
                    rustix::fs::AtFlags::REMOVEDIR,
                );
            }
            RemovalDisposition::Skip(_) => {}
        }
    }

    removed
}

/// One path of a removal, and what to do with it.
struct Examined {
    /// The path without its trailing slash.
    trimmed: PathBuf,
    resolved: Resolved,
    disposition: RemovalDisposition,
}

/// Asks the filesystem what [`decide_removal`] needs to know about `path`, and what it decides.
///
/// The error is the problem to report for a path that cannot be reached, if there is one.
fn examine(
    root: &RootDir,
    removal: &Removal<'_>,
    path: &Path,
) -> std::result::Result<Examined, Option<RemovalProblem>> {
    // Two spellings exist, and the difference is load-bearing. libalpm asks the
    // replacement's file list about the path *with* its trailing slash (`remove.c:487`).
    // It asks everything else about the path without it (`remove.c:453`).
    let spelled = path.to_string_lossy();
    let trimmed = trim_trailing_slash(path);
    let listed_as_directory = crate::conflict::is_directory(&spelled);
    // This mirrors `should_skip_file`'s first clause. A file the user told piko never to
    // touch is not one a removal may delete either.
    let no_upgrade = removal.patterns.preserves(&trimmed);
    let resolved = root.resolve_parent(&trimmed).map_err(|error| {
        (!no_upgrade && !listed_as_directory)
            .then(|| out_of_reach(root, &trimmed, &error))
            .flatten()
    })?;
    let stripped = trimmed.to_string_lossy();

    // Asked of the directory the walk above opened, which the unlink below also uses. A
    // second walk costs as much again, and can reach another directory if the tree changes.
    let existing = crate::install::existing_in(&resolved);
    let recorded = removal.backups.get(&trimmed);
    let local_hash = recorded.and_then(|_| {
        crate::hash::file_md5_at(resolved.dir(), resolved.name(), MAX_BACKUP_BYTES)
            .ok()
            .flatten()
            .map(|hash| hash.to_string())
    });

    let disposition = decide_removal(&RemovalContext {
        existing,
        listed_as_directory,
        no_upgrade,
        in_skip_remove: removal.skip_remove.contains(&trimmed),
        kept_for_running_kernel: removal.kept.is_some_and(|kept| kept.holds(&trimmed)),
        replacement_keeps_it: removal.replacement.is_some_and(|new| new.keeps(&stripped)),
        replacement_ships_it: removal.replacement.is_some_and(|new| new.ships(&spelled)),
        replace_in_place: removal.replacement.is_some_and(|new| new.in_place),
        old_backup_hash: recorded.map(String::as_str),
        local_hash: local_hash.as_deref(),
        no_save: removal.no_save,
        directory_has_other_owner: removal.shared_directories.contains(&trimmed),
    });
    Ok(Examined { trimmed, resolved, disposition })
}

/// The edited backup files that the removal of `doomed` deletes under `-Rn`: the ones that become
/// a `.pacsave` without it.
pub(super) fn deleted_unsaved(
    root: &RootDir,
    doomed: &Doomed,
    skip_remove: &BTreeSet<PathBuf>,
    patterns: &Patterns,
) -> Vec<PathBuf> {
    let removal = Removal {
        files: &[],
        backups: &doomed.installed.backups,
        shared_directories: &doomed.installed.shared_directories,
        skip_remove,
        // None of them is a backup file.
        kept: None,
        replacement: None,
        patterns,
        no_save: false,
    };
    (doomed.installed.files.iter())
        .filter(|path| removal.backups.contains_key(path.as_path()))
        .filter_map(|path| examine(root, &removal, path).ok())
        .filter(|examined| examined.disposition == RemovalDisposition::SaveAsPacsave)
        .map(|examined| examined.trimmed)
        .collect()
}

/// Deletes the file `resolved` names, and says whether it did. A refusal lands on `problems`.
///
/// A file that went away since it was examined is neither: nothing is left to report.
fn unlink(resolved: &Resolved, path: &Path, problems: &mut Vec<RemovalProblem>) -> bool {
    match rustix::fs::unlinkat(resolved.dir(), resolved.name(), rustix::fs::AtFlags::empty()) {
        Ok(()) => true,
        Err(rustix::io::Errno::NOENT) => false,
        Err(source) => {
            problems.push(RemovalProblem::Refused {
                path: path.to_path_buf(),
                reason: std::io::Error::from(source).to_string(),
            });
            false
        }
    }
}

/// The problem to report for `path`, which `error` kept the removal from reaching, or `None`
/// when nothing is there.
///
/// libalpm deletes such a file through the link (`remove.c:571`). piko follows no link on the
/// way to a file it writes or deletes, because the link can lead to a file of another package.
fn out_of_reach(root: &RootDir, path: &Path, error: &Error) -> Option<RemovalProblem> {
    match error {
        Error::PathEscapesRoot { component, reason: Obstacle::Symlink, .. } => {
            root.exists_through_links(path).then(|| RemovalProblem::BeneathLink {
                path: path.to_path_buf(),
                link: component.clone(),
            })
        }
        // A file in the place of a directory holds nothing.
        Error::PathEscapesRoot { reason: Obstacle::NotADirectory, .. } => None,
        Error::Io { source, .. } if source.kind() == std::io::ErrorKind::NotFound => None,
        error => Some(RemovalProblem::Refused {
            path: path.to_path_buf(),
            reason: piko_db::with_causes(error),
        }),
    }
}

/// Deletes each of `left`, the old files the extraction was to replace, that it did not write.
///
/// The new version ships each of them, but `NoExtract` or a skipped hard link can keep one from
/// being written. The old copy would then stay on disk, owned by no package.
fn remove_unwritten(
    root: &RootDir,
    left: &[PathBuf],
    extraction: &Extraction,
    problems: &mut Vec<RemovalProblem>,
) {
    if left.is_empty() {
        return;
    }
    let owned: std::collections::HashSet<&Path> =
        extraction.owned.iter().map(PathBuf::as_path).collect();
    for path in left.iter().filter(|path| !owned.contains(path.as_path())) {
        match root.resolve_parent(path) {
            Ok(resolved) => {
                unlink(&resolved, path, problems);
            }
            Err(error) => problems.extend(out_of_reach(root, path, &error)),
        }
    }
}

/// Largest number of directory entries read while looking for existing `.pacsave` files.
///
/// A real `/etc` holds a few thousand entries. Past this, the listing is abandoned and the
/// backup file is left in place, because the rotation needs the complete set.
const MAX_PACSAVE_DIR_ENTRIES: usize = 100_000;

/// Makes room beside `path` for a new `.pacsave`, then renames the file there.
///
/// An existing `<path>.pacsave` is rotated to `<path>.pacsave.1`, and every numbered one moves
/// up with it. [`crate::remove::pacsave_rotation`] decides the renames from the set of files
/// that are there; `shift_pacsave` (`remove.c:347`) keeps only the largest number it saw and
/// then loops down through every integer below it.
///
/// `None` means the file was left where it is, with a [`BackupProblem`] saying why.
///
/// # An incomplete listing renames nothing
///
/// The rotation is only safe over the *complete* set of numbers. A listing that missed
/// `.pacsave.7` would rename `.pacsave.6` on top of it and destroy a file the user kept. So a
/// listing that cannot be finished leaves the backup file in place instead. `shift_pacsave`
/// cannot reach this state, because it discards every rename failure.
fn save_as_pacsave(
    resolved: &Resolved,
    path: &Path,
    problems: &mut Vec<BackupProblem>,
) -> Option<PathBuf> {
    let (numbers, plain_exists) = match existing_pacsaves(resolved) {
        Ok(found) => found,
        Err(reason) => {
            problems.push(BackupProblem::RotationImpossible { path: path.to_path_buf(), reason });
            return None;
        }
    };

    for (from, to) in crate::remove::pacsave_rotation(&numbers, plain_exists) {
        let source = resolved.with_suffix(&from);
        let destination = resolved.with_suffix(&to);
        if let Err(error) = rustix::fs::renameat(
            resolved.dir(),
            source.as_os_str(),
            resolved.dir(),
            destination.as_os_str(),
        ) {
            // The renames run downwards, so each one moves a file only after the slot above
            // it is free. Carrying on past a failure would rename the next file onto a slot
            // that is still occupied.
            problems.push(BackupProblem::RotationImpossible {
                path: path.to_path_buf(),
                reason: format!("{from} could not be renamed to {to}: {error}"),
            });
            return None;
        }
    }

    let saved = resolved.with_suffix(".pacsave");
    if let Err(error) =
        rustix::fs::renameat(resolved.dir(), resolved.name(), resolved.dir(), saved.as_os_str())
    {
        problems.push(BackupProblem::RotationImpossible {
            path: path.to_path_buf(),
            reason: error.to_string(),
        });
        return None;
    }
    Some(PathBuf::from(format!("{}.pacsave", path.display())))
}

/// The `.pacsave` files already sitting beside the file `resolved` names.
///
/// Returns the `N`s of the `<name>.pacsave.N` files, and whether a bare `<name>.pacsave` is
/// there. The listing goes through the descriptor the renames use, so the directory read is
/// the one that was resolved.
///
/// A number that does not fit in a `u32`, or that does not render back to the same digits, is
/// an error rather than a value to skip. `.pacsave.01` read as `1` would make the rotation
/// rename `.pacsave.1` to `.pacsave.2` while `.pacsave.01` stayed put, leaving two files that
/// claim one rank.
fn existing_pacsaves(resolved: &Resolved) -> std::result::Result<(Vec<u32>, bool), String> {
    let names = resolved.list_directory(MAX_PACSAVE_DIR_ENTRIES)?;
    let plain_exists = names.contains(&resolved.with_suffix(".pacsave"));
    let prefix = resolved.with_suffix(".pacsave.");

    let mut numbers = Vec::new();
    for name in &names {
        let Some(digits) = name.as_bytes().strip_prefix(prefix.as_bytes()) else {
            continue;
        };
        let digits =
            std::str::from_utf8(digits).map_err(|_| "a .pacsave number is not text".to_owned())?;
        let number = crate::remove::pacsave_number(digits)
            .ok_or_else(|| format!(".pacsave.{digits} does not carry a usable number"))?;
        numbers.push(number);
    }
    Ok((numbers, plain_exists))
}

/// A path without tar's trailing slash on directories.
fn trim_trailing_slash(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    PathBuf::from(text.strip_suffix('/').unwrap_or(&text))
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;

    /// A root holding `etc/foo.conf` plus whatever else is named, and the resolved handle on
    /// that file.
    fn resolved_target(extra: &[&str]) -> (tempfile::TempDir, RootDir, Resolved) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("etc")).unwrap();
        std::fs::write(dir.path().join("etc/foo.conf"), b"current").unwrap();
        for name in extra {
            std::fs::write(dir.path().join("etc").join(name), name.as_bytes()).unwrap();
        }
        let root = RootDir::open(dir.path()).unwrap();
        let resolved = root.resolve_parent(Path::new("etc/foo.conf")).unwrap();
        (dir, root, resolved)
    }

    #[test]
    fn a_file_the_removal_cannot_reach_says_why() {
        let (_dir, root, _) = resolved_target(&[]);
        let path = Path::new("etc/foo.conf");
        let source = std::io::Error::from(rustix::io::Errno::ACCESS);
        let problem = out_of_reach(&root, path, &Error::io(path, crate::IoAction::Open, source));
        let said = problem.unwrap().to_string();
        assert!(said.contains("Permission denied"), "{said}");
    }

    #[test]
    fn saves_a_backup_file_when_nothing_is_beside_it() {
        let (dir, _root, resolved) = resolved_target(&[]);
        let mut problems = Vec::new();

        let saved = save_as_pacsave(&resolved, Path::new("etc/foo.conf"), &mut problems);

        assert_eq!(saved, Some(PathBuf::from("etc/foo.conf.pacsave")));
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(std::fs::read(dir.path().join("etc/foo.conf.pacsave")).unwrap(), b"current");
        assert!(!dir.path().join("etc/foo.conf").exists());
    }

    #[test]
    fn rotates_what_is_already_beside_it() {
        let (dir, _root, resolved) = resolved_target(&["foo.conf.pacsave", "foo.conf.pacsave.1"]);
        let mut problems = Vec::new();

        let saved = save_as_pacsave(&resolved, Path::new("etc/foo.conf"), &mut problems);

        assert_eq!(saved, Some(PathBuf::from("etc/foo.conf.pacsave")));
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(std::fs::read(dir.path().join("etc/foo.conf.pacsave")).unwrap(), b"current");
        assert_eq!(
            std::fs::read(dir.path().join("etc/foo.conf.pacsave.1")).unwrap(),
            b"foo.conf.pacsave"
        );
        assert_eq!(
            std::fs::read(dir.path().join("etc/foo.conf.pacsave.2")).unwrap(),
            b"foo.conf.pacsave.1"
        );
    }

    /// A listing that cannot be trusted renames nothing. A rotation run over a partial set
    /// would move one save on top of another, and both are the user's own edits.
    #[test]
    fn a_listing_that_cannot_be_finished_leaves_the_file_in_place() {
        let (dir, _root, resolved) = resolved_target(&["foo.conf.pacsave.01"]);
        let mut problems = Vec::new();

        let saved = save_as_pacsave(&resolved, Path::new("etc/foo.conf"), &mut problems);

        assert_eq!(saved, None);
        assert!(
            matches!(problems.first(), Some(BackupProblem::RotationImpossible { .. })),
            "{problems:?}"
        );
        assert_eq!(std::fs::read(dir.path().join("etc/foo.conf")).unwrap(), b"current");
        assert_eq!(
            std::fs::read(dir.path().join("etc/foo.conf.pacsave.01")).unwrap(),
            b"foo.conf.pacsave.01"
        );
    }

    /// Another package's saves sit in the same directory and must not be rotated.
    #[test]
    fn leaves_another_file_s_pacsaves_alone() {
        let (dir, _root, resolved) = resolved_target(&["bar.conf.pacsave", "bar.conf.pacsave.1"]);
        let mut problems = Vec::new();

        assert!(save_as_pacsave(&resolved, Path::new("etc/foo.conf"), &mut problems).is_some());

        assert_eq!(
            std::fs::read(dir.path().join("etc/bar.conf.pacsave")).unwrap(),
            b"bar.conf.pacsave"
        );
        assert!(!dir.path().join("etc/bar.conf.pacsave.2").exists());
    }
}
