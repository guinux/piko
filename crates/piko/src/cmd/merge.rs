//! `piko merge`: resolving the `.pacnew` and `.pacsave` files transactions leave behind.
//!
//! This is `pacdiff`'s counterpart. `piko_txn::merge` finds the pending files, compares each
//! pair, picks the three-way ancestor and carries out an answer. This module asks the question,
//! writes the temporary files a merge program needs, and starts the programs.
//!
//! `(C)hoose` merges a pair in this process, with `piko_txn::merge::merge_lines`, the rule the
//! graphical frontend uses: it asks for a side for each conflict. `(M)erge` falls back on it
//! when no cached build can serve as a base, because `$MERGEPROG` has nothing to merge against.
//!
//! Every pending path it prints is escaped by `piko_db::printable_path`. A package chose the
//! name of the file its `%BACKUP%` entry names.
//!
//! # What a finished transaction does
//!
//! [`report_pending`] names the files the transaction left, and stops there. It asks nothing.
//! Resolving a configuration file is a separate act, on the user's own timing, through this
//! command.

use std::{
    cell::OnceCell,
    ffi::OsString,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
};

use piko_db::local::LocalDatabase;
use piko_txn::{
    history::{self, Record},
    merge::{
        self, Action, BaseContents, BaseLimits, DEFAULT_DIFFPROG, DEFAULT_MERGEPROG, Invocation,
        Merged, Outcome, Pair, Pending, ScanLimits, Side, Verdict,
    },
    rootfs::RootDir,
};

use crate::output::{choose, confirm, emit, report, report_dropped_diagnostics};

/// Which pending files a run covers.
#[derive(Clone, Debug)]
pub enum Selection {
    /// Everything the scan found.
    All,
    /// Only what the user named, matched loosely.
    ///
    /// A typed path may be absolute or relative, and may name the installed file or the
    /// pending one. All four spellings name one pair.
    Typed(Vec<String>),
}

#[derive(Clone, Debug)]
pub struct Options {
    /// Print the pending files and change nothing.
    pub output: bool,
    /// The configured `--diffprog`, if the command line carried one.
    pub diffprog: Option<String>,
    /// The configured `--mergeprog`, if the command line carried one.
    pub mergeprog: Option<String>,
    /// Show a three-way difference rather than a two-way one, when an ancestor is available.
    pub threeway: bool,
    pub selection: Selection,
    /// The global `SigLevel` a cached build must satisfy to serve as a merge base, and the
    /// keyring it is checked against. `None` when the configuration cannot be read: every
    /// merge is then two-way.
    pub signing: Option<piko_txn::session::Signing>,
    /// The cache directories a base is looked for in.
    pub cache_dirs: Vec<PathBuf>,
    /// The log and the history store, which say which version a configuration file comes from.
    pub log_file: PathBuf,
    pub history: PathBuf,
}

/// The programs a run may start, already split into words, and where their base comes from.
#[derive(Debug)]
struct Programs {
    diffprog: Vec<OsString>,
    mergeprog: Vec<OsString>,
    threeway: bool,
    /// `None` when the keyring could not be opened: every merge is then two-way.
    bases: Option<Bases>,
}

/// Where the ancestor of a three-way merge is looked for.
#[derive(Debug)]
struct Bases {
    /// How a cached build's signature is checked before it serves as a base.
    check: merge::BaseCheck,
    cache_dirs: Vec<PathBuf>,
    log_file: PathBuf,
    store: PathBuf,
    /// The history, read for the first base. `None` when it cannot be read.
    records: OnceCell<Option<Vec<Record>>>,
}

impl Bases {
    /// The whole history. The first call says why when it cannot be read.
    fn records(&self) -> Option<&[Record]> {
        self.records
            .get_or_init(|| {
                history::read(Some(&self.log_file), Some(&self.store), &history::Query::default())
                    .map_err(|problem| crate::output::warn(crate::output::describe(&problem)))
                    .ok()
            })
            .as_deref()
    }
}

/// `piko merge`: resolve the pending files one at a time.
pub fn merge(root: &Path, db: &LocalDatabase, options: Options, out: &mut impl Write) -> ExitCode {
    let root_dir = match RootDir::open(root) {
        Ok(root_dir) => root_dir,
        Err(error) => {
            report(&error);
            return ExitCode::FAILURE;
        }
    };

    let scan = merge::scan(&root_dir, db, &ScanLimits::default());
    for problem in scan.problems() {
        crate::output::warn(crate::i18n::localized(problem));
    }
    report_dropped_diagnostics(scan.problems_dropped());
    if scan.pending_dropped() > 0 {
        crate::i18n::print_warning!("merge-pending-not-listed", count = scan.pending_dropped());
    }

    let pending: Vec<&Pending> =
        scan.pending().iter().filter(|entry| covered(entry, root, &options.selection)).collect();
    // A typed path that names no pending file is a mistake to report. Without this line, the
    // run would end in silence and in success, which reads as "resolved".
    let unmatched = self::unmatched(scan.pending(), root, &options.selection);
    for raw in &unmatched {
        crate::i18n::print_error!("merge-unmatched", path = piko_db::printable(raw));
    }

    if options.output {
        for entry in &pending {
            emit!(out, "{}", piko_db::printable_path(&root.join(&entry.pacfile)));
        }
        return if unmatched.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }

    // Both programs are validated once, before anything is touched. An unbalanced quote is a
    // mistake in the command line, and finding it after the first file is resolved would be
    // finding it too late.
    let programs = match self::programs(&options) {
        Ok(programs) => programs,
        Err(failure) => {
            eprintln!("{}", crate::i18n::error(&failure));
            return ExitCode::FAILURE;
        }
    };

    let code = self::resolve_all(&root_dir, root, &pending, &programs, out);
    if unmatched.is_empty() { code } else { ExitCode::FAILURE }
}

/// Names the configuration files a finished transaction left behind.
///
/// This reports; it asks nothing. Resolving a pair is an irreversible act with no safe
/// default, and a transaction that has just finished is the wrong moment to press for one: the
/// user came to install a package. `piko merge` is the command that asks, whenever they choose
/// to run it.
///
/// Only this transaction's files are named. A `.pacnew` from three months ago is not something
/// this transaction did, and folding it in would turn a visible consequence into a list of
/// chores.
///
/// Printed whatever the flags say, `--noconfirm` included, because it is a report rather than a
/// question. It never changes the transaction's exit code.
pub fn report_pending(root: &Path, report: &piko_txn::Report, out: &mut impl Write) {
    if report.pacnews.is_empty() && report.pacsaves.is_empty() {
        return;
    }

    let _ = writeln!(out, "\n{}", crate::i18n::tr!("merge-attention"));
    for path in &report.pacnews {
        let line = crate::i18n::tr!(
            "merge-installed-as",
            target = piko_db::printable_path(&root.join(self::strip(path, ".pacnew"))),
            pacfile = piko_db::printable_path(&root.join(path))
        );
        let _ = writeln!(out, "  {line}");
    }
    for path in &report.pacsaves {
        let line = crate::i18n::tr!(
            "merge-saved-as",
            target = piko_db::printable_path(&root.join(self::strip(path, ".pacsave"))),
            pacfile = piko_db::printable_path(&root.join(path))
        );
        let _ = writeln!(out, "  {line}");
    }
    let _ = writeln!(out, "{}", crate::i18n::tr!("merge-run-hint"));
    let _ = out.flush();
}

/// Walks the pending files, asking about each one.
fn resolve_all(
    root_dir: &RootDir,
    root: &Path,
    pending: &[&Pending],
    programs: &Programs,
    out: &mut impl Write,
) -> ExitCode {
    let mut numbered: Vec<String> = Vec::new();
    let mut failed = false;

    for entry in pending {
        if !entry.kind.is_mergeable() {
            // A historical copy with no current version to merge it against. `pacdiff`
            // collects these and warns once at the end; so does this.
            numbered.push(piko_db::printable_path(&root.join(&entry.pacfile)));
            continue;
        }

        let decided = match entry.verdict {
            Verdict::Unreadable => {
                // The scan already said why on stderr. No destructive action is offered for a
                // pair piko could not read, and it stays unresolved.
                let line = crate::i18n::tr!(
                    "merge-unreadable",
                    pacfile = piko_db::printable_path(&root.join(&entry.pacfile))
                );
                emit!(out, "{line}");
                failed = true;
                continue;
            }
            Verdict::Identical => self::drop_identical(root_dir, root, entry, out),
            Verdict::TargetMissing => self::offer_removal(root_dir, root, entry, out),
            Verdict::Differs => self::ask(root_dir, root, entry, programs, out),
        };
        match decided {
            Decided::Done => {}
            Decided::Failed => failed = true,
            Decided::Quit => break,
        }
    }

    for path in &numbered {
        crate::i18n::print_warning!("merge-no-current", path = path.as_str());
    }

    if failed { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

/// What resolving one pending file settled.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Decided {
    /// Move on to the next file.
    Done,
    /// Move on, but the run ends in failure.
    Failed,
    Quit,
}

/// Deletes a pending file that carries nothing, without asking.
///
/// This is `pacdiff`'s `cmp -s` branch. The removal re-reads both files through one descriptor
/// rather than trusting the scan, because it is the one act taken without an answer.
fn drop_identical(
    root_dir: &RootDir,
    root: &Path,
    entry: &Pending,
    out: &mut impl Write,
) -> Decided {
    match merge::remove_if_identical(root_dir, entry, piko_txn::hash::MAX_BACKUP_BYTES) {
        Ok(Outcome::Removed { .. }) => {
            let line = crate::i18n::tr!(
                "merge-identical-removed",
                pacfile = piko_db::printable_path(&root.join(&entry.pacfile)),
                target = piko_db::printable_path(&root.join(&entry.target))
            );
            let _ = writeln!(out, "{line}");
            Decided::Done
        }
        Ok(_) => {
            let line = crate::i18n::tr!(
                "merge-changed-since",
                pacfile = piko_db::printable_path(&root.join(&entry.pacfile))
            );
            let _ = writeln!(out, "{line}");
            Decided::Done
        }
        Err(error) => {
            report(&error);
            Decided::Failed
        }
    }
}

/// Offers to delete a pending file whose target is gone.
///
/// The default is to keep it. `pacdiff` reaches for `rm -i` here, whose default is also no.
fn offer_removal(
    root_dir: &RootDir,
    root: &Path,
    entry: &Pending,
    out: &mut impl Write,
) -> Decided {
    let prompt = format!(
        "{} ",
        crate::i18n::tr!(
            "merge-target-missing",
            target = piko_db::printable_path(&root.join(&entry.target)),
            pacfile = piko_db::printable_path(&root.join(&entry.pacfile))
        )
    );
    if !confirm(out, &prompt, false) {
        return Decided::Done;
    }
    self::carry_out(root_dir, root, entry, Action::Remove, out)
}

/// Asks what to do with one pair, and does it.
///
/// A pair whose installed file only this system can fill ([`Pending::is_protected`]) can be
/// viewed, skipped or removed: `merge::apply` writes neither the pending file nor a merge over it.
fn ask(
    root_dir: &RootDir,
    root: &Path,
    entry: &Pending,
    programs: &Programs,
    out: &mut impl Write,
) -> Decided {
    let label = entry.kind.label();
    let target = root.join(&entry.target);
    let pacfile = root.join(&entry.pacfile);
    let line = crate::i18n::tr!(
        "merge-differ",
        target = piko_db::printable_path(&target),
        pacfile = piko_db::printable_path(&pacfile),
        package = entry.package.to_string()
    );
    let _ = writeln!(out, "\n{line}");

    let (letters, menu): (&[char], String) = if entry.is_protected() {
        let line = crate::i18n::tr!("merge-protected", target = piko_db::printable_path(&target));
        let _ = writeln!(out, "{line}");
        (&['v', 's', 'r', 'q'], crate::i18n::tr!("merge-menu-protected", label = label))
    } else {
        (&['v', 'm', 'c', 's', 'r', 'o', 'q'], crate::i18n::tr!("merge-menu", label = label))
    };
    let prompt = format!("{menu} ");
    loop {
        // No `SIGINT` handler is installed here. `piko merge` downloads nothing, so there is
        // nothing to cancel gracefully, and Ctrl+C keeps the default disposition: it kills
        // this process at the prompt, and reaches a merge program through the foreground
        // process group once one is running.
        // Past the last letter, a closed stdin names none of them, which quits.
        match letters.get(choose(out, &prompt, letters, letters.len())) {
            // (V)iew. The pair is compared again afterwards. The user may have edited the two
            // into agreement inside the difference program, which leaves nothing to ask about.
            Some('v') => {
                if !self::view(root, entry, programs, out) {
                    return Decided::Failed;
                }
                if self::now_identical(root_dir, entry) {
                    return self::drop_identical(root_dir, root, entry, out);
                }
            }
            // (M)erge.
            Some('m') => match self::merge_one(root_dir, root, entry, programs, out) {
                Some(decided) => return decided,
                None => continue,
            },
            // (C)hoose a side for each conflict.
            Some('c') => {
                let base = self::find_base(root, entry, programs.bases.as_ref(), out);
                match self::merge_by_lines(root_dir, root, entry, base.as_deref(), programs, out) {
                    Some(decided) => return decided,
                    None => continue,
                }
            }
            Some('s') => return Decided::Done,
            Some('r') => return self::carry_out(root_dir, root, entry, Action::Remove, out),
            Some('o') => return self::carry_out(root_dir, root, entry, Action::Overwrite, out),
            _ => return Decided::Quit,
        }
    }
}

/// Shows the difference between a pair, three ways when an ancestor is available.
///
/// Returns whether the program started. Its exit status is ignored, as `pacdiff` ignores it: a
/// difference program reports whether the files differ, which is already known.
fn view(root: &Path, entry: &Pending, programs: &Programs, out: &mut impl Write) -> bool {
    let target = root.join(&entry.target);
    let pacfile = root.join(&entry.pacfile);

    let scratch = programs
        .threeway
        .then(|| self::find_base(root, entry, programs.bases.as_ref(), out))
        .flatten()
        .and_then(|contents| self::write_base(&contents));
    let invocation = match scratch.as_ref() {
        Some((_dir, base)) => merge::three_way_diff(&programs.diffprog, &pacfile, base, &target),
        None => merge::two_way_diff(&programs.diffprog, &pacfile, &target),
    };
    let Some(invocation) = invocation else {
        return false;
    };
    self::run(&invocation, None, out).is_some()
}

/// Merges a pair three ways, shows the result, and keeps it if the user agrees.
///
/// With no base, the pair is merged line by line instead ([`merge_by_lines`]): `$MERGEPROG`
/// has nothing to merge against, and every difference becomes a conflict to choose a side for.
///
/// `None` means the merge did not happen and the prompt should be asked again.
fn merge_one(
    root_dir: &RootDir,
    root: &Path,
    entry: &Pending,
    programs: &Programs,
    out: &mut impl Write,
) -> Option<Decided> {
    let Some(contents) = self::find_base(root, entry, programs.bases.as_ref(), out) else {
        return self::merge_by_lines(root_dir, root, entry, None, programs, out);
    };
    // Read before the program starts: the program reads the two files by name, and `apply` refuses
    // the merge when one of them changed since.
    let pair = self::read_pair(root_dir, entry)?;
    let (scratch, base) = self::write_base(&contents)?;
    let target = root.join(&entry.target);
    let pacfile = root.join(&entry.pacfile);
    let merged = scratch.path().join("merged");

    // The installed file, the ancestor, then the pending one. `piko_txn::merge::program` owns
    // that order; reversing the first and the last keeps the wrong side.
    let invocation = merge::three_way_merge(&programs.mergeprog, &target, &base, &pacfile)?;
    let destination = match self::create_private(&merged) {
        Ok(file) => file,
        Err(error) => {
            crate::i18n::print_error!(
                "merge-write-failed",
                path = merged.display().to_string(),
                error = error.to_string()
            );
            return Some(Decided::Failed);
        }
    };
    let status = self::run(&invocation, Some(destination), out)?;

    // A non-zero status means the merge program wrote conflict markers, and the file it wrote
    // is exactly the one to look at. Only a program that never started is a failure.
    if status.success() {
        let _ = writeln!(out, "{}", crate::i18n::tr!("merge-clean"));
    } else {
        let _ = writeln!(out, "{}", crate::i18n::tr!("merge-conflicts"));
    }
    self::review_and_keep(root_dir, root, entry, programs, (&merged, &pair), out)
}

/// The bytes of a pair now, or `None` with the reason reported.
fn read_pair(root_dir: &RootDir, entry: &Pending) -> Option<Pair> {
    merge::read_pair(root_dir, entry, piko_txn::hash::MAX_BACKUP_BYTES)
        .map_err(|error| report(&error))
        .ok()
}

/// Merges a pair line by line, asks for a side for each conflict, shows the result, and keeps it
/// if the user agrees.
///
/// `base` is the three-way ancestor, when one was found. With it, a change of one side is taken
/// and only a change of both sides is a conflict; without it, every difference is one. A pair
/// that is not text, or that has more differences than `merge::MAX_DIFFERENCES`, is not merged
/// here: the user can still skip it, remove it, overwrite with it, or run `$MERGEPROG`.
///
/// `None` means the merge did not happen and the prompt should be asked again.
fn merge_by_lines(
    root_dir: &RootDir,
    root: &Path,
    entry: &Pending,
    base: Option<&[u8]>,
    programs: &Programs,
    out: &mut impl Write,
) -> Option<Decided> {
    // Read again rather than trusted from the scan: the user may have changed either file in a
    // difference program since.
    let pair = self::read_pair(root_dir, entry)?;
    let (Some(ours), Some(theirs)) = (pair.target.as_deref(), pair.pacfile.as_deref()) else {
        let line = crate::i18n::tr!(
            "merge-pair-gone",
            target = piko_db::printable_path(&root.join(&entry.target)),
            pacfile = piko_db::printable_path(&root.join(&entry.pacfile))
        );
        let _ = writeln!(out, "{line}");
        return None;
    };
    let (Some(ours), Some(theirs)) = (merge::as_text(ours), merge::as_text(theirs)) else {
        let _ = writeln!(out, "{}", crate::i18n::tr!("merge-not-text"));
        return None;
    };
    let base = base.and_then(|base| {
        let text = merge::as_text(base);
        if text.is_none() {
            let _ = writeln!(out, "{}", crate::i18n::tr!("merge-base-not-text"));
        }
        text
    });

    let merged = merge::merge_lines(base, ours, theirs);
    if !merged.reviewable() {
        let line = crate::i18n::tr!(
            "merge-too-many",
            count = merged.differences(),
            max = merge::MAX_DIFFERENCES
        );
        let _ = writeln!(out, "{line}");
        return None;
    }
    self::summarize(&merged, out);
    let sides = self::ask_sides(root, entry, &merged, out)?;
    let contents = merged.resolve(&sides)?;

    let scratch = match self::scratch_dir() {
        Ok(scratch) => scratch,
        Err(error) => {
            crate::i18n::print_error!("merge-scratch-failed", error = error.to_string());
            return Some(Decided::Failed);
        }
    };
    let path = scratch.path().join("merged");
    if let Err(error) =
        self::create_private(&path).and_then(|mut file| file.write_all(contents.as_bytes()))
    {
        crate::i18n::print_error!(
            "merge-write-failed",
            path = path.display().to_string(),
            error = error.to_string()
        );
        return Some(Decided::Failed);
    }
    self::review_and_keep(root_dir, root, entry, programs, (&path, &pair), out)
}

/// Prints what a line-by-line merge took on its own, and how many conflicts are left.
fn summarize(merged: &Merged, out: &mut impl Write) {
    let tally = merged.tally();
    let line = if merged.three_way {
        crate::i18n::tr!(
            "merge-lines-three-way",
            theirs = tally.theirs,
            ours = tally.ours,
            both = tally.both,
            conflicts = tally.conflicts
        )
    } else {
        crate::i18n::tr!("merge-lines-two-way", conflicts = tally.conflicts)
    };
    let _ = writeln!(out, "\n{line}");
}

/// Shows each conflict of `merged` and asks which side it takes, in order.
///
/// `None` when the user quits, or when stdin is closed: the merge is dropped and the menu asks
/// again. Every answer is typed, as at the menu. A conflict has no side that is safe to assume.
fn ask_sides(
    root: &Path,
    entry: &Pending,
    merged: &Merged,
    out: &mut impl Write,
) -> Option<Vec<Side>> {
    let count = merged.conflicts();
    let label = entry.kind.label();
    let target = piko_db::printable_path(&root.join(&entry.target));
    let prompt = format!("{} ", crate::i18n::tr!("merge-side-prompt", label = label.as_str()));
    let mut sides = Vec::with_capacity(count);
    for (index, (block, line)) in merged.blocks.iter().zip(merged.first_lines()).enumerate() {
        let merge::Block::Conflict { base, ours, theirs } = block else {
            continue;
        };
        let heading = crate::i18n::tr!(
            "merge-conflict-heading",
            number = sides.len().saturating_add(1),
            count = count,
            line = line,
            target = target.as_str()
        );
        let _ = writeln!(out, "\n{heading}");
        // The lines around the conflict say which section and which comment it belongs to.
        let context = merged.context(index);
        if !context.before.is_empty() {
            self::show_side(&crate::i18n::tr!("merge-side-before"), context.before, out);
        }
        self::show_side(&crate::i18n::tr!("merge-side-installed"), ours, out);
        if merged.three_way {
            self::show_side(&crate::i18n::tr!("merge-side-base"), base, out);
        }
        let pending = crate::i18n::tr!("merge-side-pending", label = label.as_str());
        self::show_side(&pending, theirs, out);
        if !context.after.is_empty() {
            self::show_side(&crate::i18n::tr!("merge-side-after"), context.after, out);
        }
        match choose(out, &prompt, &['k', 't', 'q'], 2) {
            0 => sides.push(Side::Ours),
            1 => sides.push(Side::Theirs),
            _ => return None,
        }
    }
    Some(sides)
}

/// Prints the lines one side holds for a conflict, or the lines around it, under `heading`.
fn show_side(heading: &str, lines: &str, out: &mut impl Write) {
    let _ = writeln!(out, "  {heading}");
    if lines.is_empty() {
        let _ = writeln!(out, "    {}", crate::i18n::tr!("merge-side-empty"));
        return;
    }
    for line in lines.lines() {
        let _ = writeln!(out, "    {}", self::printable_line(line));
    }
}

/// One line of a configuration file, escaped as `piko_db::printable` does, with its tabs kept.
///
/// A package chose the line. A tab cannot drive a terminal, and a configuration file indents
/// with it, so it is the one control character shown as it is.
fn printable_line(line: &str) -> String {
    line.split('\t').map(piko_db::printable).collect::<Vec<_>>().join("\t")
}

/// Shows the difference between the installed file and the merged one at `merged`, and keeps
/// the merged one if the user agrees. `read` is the pair that was merged.
///
/// The merged file is read back by name after the review, because the review may edit it.
///
/// `None` means nothing was kept and the prompt should be asked again.
fn review_and_keep(
    root_dir: &RootDir,
    root: &Path,
    entry: &Pending,
    programs: &Programs,
    (merged, read): (&Path, &Pair),
    out: &mut impl Write,
) -> Option<Decided> {
    let target = root.join(&entry.target);
    let review = merge::review_diff(&programs.diffprog, &target, merged)?;
    self::run(&review, None, out)?;

    if !confirm(out, &format!("{} ", crate::i18n::tr!("merge-keep-prompt")), false) {
        return None;
    }
    let contents = match self::read_private(merged, piko_txn::hash::MAX_BACKUP_BYTES) {
        Ok(contents) => contents,
        Err(error) => {
            crate::i18n::print_error!(
                "merge-read-back-failed",
                path = merged.display().to_string(),
                error = error.to_string()
            );
            return Some(Decided::Failed);
        }
    };
    let action = Action::UseMerged { contents: &contents, read };
    match merge::apply(root_dir, entry, action) {
        // The prompt comes back, and the next merge reads the files as they are now.
        Err(error @ piko_txn::Error::PairChanged { .. }) => {
            report(&error);
            None
        }
        applied => Some(self::settle(root, applied, out)),
    }
}

/// Reads the three-way ancestor out of the cached build that the installed file comes from, and says
/// why when there is none.
///
/// `None` when the history does not say which build that is, when it is not cached, or when the file
/// cannot be read out of it. Each is ordinary: a cache gets cleaned, and a package can stop shipping
/// a file.
fn find_base(
    root: &Path,
    entry: &Pending,
    bases: Option<&Bases>,
    out: &mut impl Write,
) -> Option<Vec<u8>> {
    let Some(bases) = bases else {
        let _ = writeln!(out, "{}", crate::i18n::tr!("merge-no-policy"));
        return None;
    };
    let lookup = match merge::base_contents(
        &bases.cache_dirs,
        root,
        entry,
        bases.records()?,
        &BaseLimits::default(),
        &bases.check,
    ) {
        Ok(lookup) => lookup,
        Err(error) => {
            report(&error);
            return None;
        }
    };
    for refused in &lookup.refused {
        let line = crate::i18n::tr!(
            "merge-base-refused",
            path = piko_db::printable_path(&refused.path),
            reason = piko_db::printable(&refused.reason)
        );
        let _ = writeln!(out, "{line}");
    }
    match lookup.contents {
        BaseContents::Found { contents, .. } => Some(contents),
        BaseContents::UnknownVersion => {
            let line = crate::i18n::tr!(
                "merge-base-version-unknown",
                package = entry.package.to_string(),
                target = piko_db::printable_path(&root.join(&entry.target))
            );
            let _ = writeln!(out, "{line}");
            None
        }
        BaseContents::NoBase { version } => {
            let line = crate::i18n::tr!(
                "merge-no-base",
                package = entry.package.to_string(),
                version = version.to_string()
            );
            let _ = writeln!(out, "{line}");
            None
        }
        BaseContents::NotShipped { base } => {
            let line = crate::i18n::tr!(
                "merge-not-shipped",
                package = base.file_name.to_string(),
                path = piko_db::printable_path(&entry.target)
            );
            let _ = writeln!(out, "{line}");
            None
        }
        BaseContents::Unreadable { error, .. } => {
            report(&error);
            None
        }
        // An answer this frontend does not know yet: no base it can use.
        _ => {
            let _ = writeln!(out, "{}", crate::i18n::tr!("merge-no-base-unknown"));
            None
        }
    }
}

/// Writes the three-way ancestor `contents` into a private scratch directory, for a program to
/// read.
fn write_base(contents: &[u8]) -> Option<(tempfile::TempDir, PathBuf)> {
    let scratch = match self::scratch_dir() {
        Ok(scratch) => scratch,
        Err(error) => {
            crate::i18n::print_error!("merge-scratch-failed", error = error.to_string());
            return None;
        }
    };
    let base = scratch.path().join("base");
    if let Err(error) = self::create_private(&base).and_then(|mut file| file.write_all(contents)) {
        crate::i18n::print_error!(
            "merge-write-failed",
            path = base.display().to_string(),
            error = error.to_string()
        );
        return None;
    }
    Some((scratch, base))
}

/// Creates the private directory that holds a merge's base and result, under `$TMPDIR`.
///
/// piko writes the base there, the merge program writes the result there, and piko reads the
/// result back from there into a file root owns. So no other user may be able to change the
/// directory, nor any directory above it. `mkdtemp` makes the directory `0700`, and
/// `fs_util::ensure_trusted_directory` tests the whole path. A sticky ancestor such as `/tmp`
/// passes. A `$TMPDIR` that others can write and that is not sticky fails: its writers could
/// rename the directory away and put their own in its place, between the review and the keep.
fn scratch_dir() -> Result<tempfile::TempDir, String> {
    self::scratch_dir_in(&std::env::temp_dir())
}

/// [`scratch_dir`], under `parent` rather than `$TMPDIR`.
fn scratch_dir_in(parent: &Path) -> Result<tempfile::TempDir, String> {
    let scratch = tempfile::Builder::new()
        .prefix("piko-merge-")
        .tempdir_in(parent)
        .map_err(|error| error.to_string())?;
    piko_db::fs_util::ensure_trusted_directory(scratch.path())
        .map_err(|error| crate::output::escaped(&error))?;
    Ok(scratch)
}

/// Creates `path` for writing, `0600`, and fails if anything already has that name.
///
/// `O_EXCL` also refuses a symbolic link at `path`, rather than following it.
fn create_private(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    std::fs::File::options().write(true).create_new(true).mode(0o600).open(path)
}

/// Reads the regular file at `path`, refusing a symbolic link, a FIFO or a device, and anything
/// larger than `max` bytes.
///
/// The merge program wrote this file. It is read back by name, not through the descriptor the
/// program wrote into, because the review step may have edited it in an editor that saves by
/// renaming.
fn read_private(path: &Path, max: u64) -> std::io::Result<Vec<u8>> {
    use rustix::fs::{Mode, OFlags};
    use std::io::Read as _;

    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let file = std::fs::File::from(rustix::fs::open(path, flags, Mode::empty())?);
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other(crate::i18n::tr!("merge-not-regular")));
    }
    let mut contents = Vec::new();
    file.take(max.saturating_add(1)).read_to_end(&mut contents)?;
    if u64::try_from(contents.len()).unwrap_or(u64::MAX) > max {
        return Err(std::io::Error::other(crate::i18n::tr!("merge-too-large", max = max)));
    }
    Ok(contents)
}

/// Starts one program, with this terminal.
///
/// The descriptors are inherited on purpose. A full-screen editor needs the terminal, which is
/// also why `piko_txn::exec::Runner` is wrong here: it enters the root by `chroot` and captures
/// output into a pipe. A merge program is a program on the host, configured by the user, given
/// paths on the host.
///
/// `None` means the program did not start, which is the one real failure.
fn run(
    invocation: &Invocation,
    stdout: Option<std::fs::File>,
    out: &mut impl Write,
) -> Option<std::process::ExitStatus> {
    // The prompt above ends without a newline, because it waits on the same line. A program
    // that prints rather than clearing the screen would start on that line. So the child gets
    // a line of its own.
    //
    // The flush matters for a second reason: whatever piko has buffered must reach the
    // terminal before the child takes it over.
    let _ = writeln!(out);
    let _ = out.flush();

    let mut command = Command::new(&invocation.program);
    command.args(&invocation.arguments);
    if let Some(file) = stdout {
        command.stdout(Stdio::from(file));
        command.stderr(Stdio::inherit());
    }

    match command.status() {
        Ok(status) => Some(status),
        Err(error) => {
            crate::i18n::print_error!(
                "merge-start-failed",
                program = invocation.program.to_string_lossy().into_owned(),
                error = error.to_string()
            );
            None
        }
    }
}

/// Applies `action` and reports what it did.
fn carry_out(
    root_dir: &RootDir,
    root: &Path,
    entry: &Pending,
    action: Action<'_>,
    out: &mut impl Write,
) -> Decided {
    self::settle(root, merge::apply(root_dir, entry, action), out)
}

/// Reports what [`merge::apply`] did.
fn settle(root: &Path, applied: piko_txn::Result<Outcome>, out: &mut impl Write) -> Decided {
    match applied {
        Ok(outcome) => {
            let _ = writeln!(out, "{}", self::describe(root, &outcome));
            Decided::Done
        }
        Err(error) => {
            report(&error);
            Decided::Failed
        }
    }
}

/// What one outcome reads as.
///
/// Every path is joined onto the root, so one run never mixes the two spellings. An outcome
/// carries the root-relative form, which is the one the library acts on.
fn describe(root: &Path, outcome: &Outcome) -> String {
    match outcome {
        Outcome::Skipped => crate::i18n::tr!("merge-outcome-skipped"),
        Outcome::Removed { pacfile } => {
            crate::i18n::tr!(
                "merge-outcome-removed",
                path = piko_db::printable_path(&root.join(pacfile))
            )
        }
        Outcome::Overwritten { target, .. } => {
            crate::i18n::tr!(
                "merge-outcome-overwritten",
                path = piko_db::printable_path(&root.join(target))
            )
        }
        Outcome::Merged { target, .. } => {
            crate::i18n::tr!(
                "merge-outcome-merged",
                path = piko_db::printable_path(&root.join(target))
            )
        }
        _ => crate::i18n::tr!("merge-outcome-done"),
    }
}

/// Whether the pair holds the same bytes right now.
///
/// Asked after a difference program ran, because the user may have edited them into agreement
/// inside it.
///
/// A pair that cannot be compared counts as different, so nothing is deleted on its account.
fn now_identical(root_dir: &RootDir, entry: &Pending) -> bool {
    merge::is_identical(root_dir, entry, piko_txn::hash::MAX_BACKUP_BYTES).unwrap_or(false)
}

/// The programs to start, from the command line, then the environment, then the defaults.
///
/// Read from those two places only. A value that came out of a file the package manager itself
/// writes would let a package choose what runs.
fn programs(options: &Options) -> Result<Programs, String> {
    let diffprog = self::configured(options.diffprog.as_deref(), "DIFFPROG", DEFAULT_DIFFPROG)?;
    let mergeprog = self::configured(options.mergeprog.as_deref(), "MERGEPROG", DEFAULT_MERGEPROG)?;
    // A base is optional, so a keyring that cannot be opened costs the three-way view, and
    // nothing else.
    let bases = options.signing.as_ref().and_then(|signing| {
        match merge::BaseCheck::new(signing.sig_level, &signing.gpg_dir) {
            Ok(check) => Some(Bases {
                check,
                cache_dirs: options.cache_dirs.clone(),
                log_file: options.log_file.clone(),
                store: options.history.clone(),
                records: OnceCell::new(),
            }),
            Err(error) => {
                crate::output::warn(crate::i18n::tr!(
                    "merge-no-keyring",
                    error = error.to_string()
                ));
                None
            }
        }
    });
    Ok(Programs { diffprog, mergeprog, threeway: options.threeway, bases })
}

/// One program value, split into words.
fn configured(flag: Option<&str>, variable: &str, default: &str) -> Result<Vec<OsString>, String> {
    let from_environment = std::env::var(variable).ok();
    let value = flag.or(from_environment.as_deref()).unwrap_or(default);
    merge::parse_program(value).map_err(|error| {
        crate::i18n::tr!("merge-program-unreadable", variable = variable, error = error.to_string())
    })
}

fn covered(entry: &Pending, root: &Path, selection: &Selection) -> bool {
    match selection {
        Selection::All => true,
        Selection::Typed(typed) => typed.iter().any(|raw| self::names(raw, root, entry)),
    }
}

/// Whether the typed path `raw` names `entry`, by its installed file or its pending one.
///
/// Three spellings name one path: the host path under `root`, which `--output` prints, the
/// absolute path inside the root, and the path relative to the root.
fn names(raw: &str, root: &Path, entry: &Pending) -> bool {
    let typed = Path::new(raw.trim_end_matches('/'));
    let inside = typed.strip_prefix("/").unwrap_or(typed);
    [typed.strip_prefix(root).ok(), Some(inside)]
        .into_iter()
        .flatten()
        .any(|wanted| wanted == entry.pacfile || wanted == entry.target)
}

/// The typed paths of `selection` that name no entry of `pending`.
fn unmatched<'a>(pending: &[Pending], root: &Path, selection: &'a Selection) -> Vec<&'a str> {
    match selection {
        Selection::All => Vec::new(),
        Selection::Typed(typed) => typed
            .iter()
            .filter(|raw| !pending.iter().any(|entry| self::names(raw, root, entry)))
            .map(String::as_str)
            .collect(),
    }
}

/// `path` without `suffix`, or `path` unchanged if it does not carry one.
///
/// A numbered `.pacsave` is matched at its last `.pacsave`, not at the end of the string.
fn strip(path: &Path, suffix: &str) -> PathBuf {
    let text = path.to_string_lossy();
    match text.rfind(suffix) {
        Some(index) => PathBuf::from(text.get(..index).unwrap_or_default()),
        None => path.to_path_buf(),
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn set_mode(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// A parent others can write is refused unless it is sticky, as `/tmp` is.
    #[test]
    fn a_scratch_directory_needs_a_parent_no_other_user_can_swap() {
        let parent = tempfile::tempdir().unwrap();
        set_mode(parent.path(), 0o777);
        let error = scratch_dir_in(parent.path()).unwrap_err();
        assert!(error.contains("writable by its group or others"), "{error}");

        set_mode(parent.path(), 0o1777);
        assert!(scratch_dir_in(parent.path()).is_ok());
        set_mode(parent.path(), 0o700);
    }

    /// A name that already exists, a symbolic link included, is never written through.
    #[test]
    fn a_private_file_is_never_created_through_an_existing_name() {
        let dir = tempfile::tempdir().unwrap();
        let victim = dir.path().join("victim");
        std::fs::write(&victim, b"kept").unwrap();
        let link = dir.path().join("merged");
        std::os::unix::fs::symlink(&victim, &link).unwrap();

        assert!(create_private(&link).is_err());
        assert!(create_private(&victim).is_err());
        assert_eq!(std::fs::read(&victim).unwrap(), b"kept");

        let fresh = dir.path().join("base");
        create_private(&fresh).unwrap();
        assert_eq!(std::fs::metadata(&fresh).unwrap().permissions().mode() & 0o777, 0o600);
    }

    /// The merged result is read only from a regular file, and only up to its bound.
    #[test]
    fn a_merged_result_is_read_back_bounded_and_without_following_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let merged = dir.path().join("merged");
        std::fs::write(&merged, b"12345").unwrap();
        assert_eq!(read_private(&merged, 5).unwrap(), b"12345");
        assert!(read_private(&merged, 4).is_err());

        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&merged, &link).unwrap();
        assert!(read_private(&link, 5).is_err());
        assert!(read_private(dir.path(), 5).is_err());
    }

    /// A pending path is spelled by a package, so what a resolution reports is escaped.
    #[test]
    fn an_outcome_escapes_what_could_drive_a_terminal() {
        let pacfile = PathBuf::from("etc/\u{1b}]52;c;cHduZWQ=\u{7}.pacnew");
        let target = PathBuf::from("etc/\u{1b}[2J");
        let root = Path::new("/");
        assert_eq!(
            describe(root, &Outcome::Removed { pacfile: pacfile.clone() }),
            "Removed /etc/\\u{1b}]52;c;cHduZWQ=\\u{7}.pacnew."
        );
        assert_eq!(
            describe(
                root,
                &Outcome::Overwritten { target: target.clone(), pacfile: pacfile.clone() }
            ),
            "Overwrote /etc/\\u{1b}[2J."
        );
        assert_eq!(
            describe(root, &Outcome::Merged { target, pacfile }),
            "Wrote the merged file to /etc/\\u{1b}[2J."
        );
    }
}
