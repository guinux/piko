//! `piko undo`, and its preview `piko plan --undo`.
//!
//! Which transaction is undone, and with which packages, is [`piko_txn::session::find_undo`]'s
//! decision. This renders it, asks, and runs the transaction as `piko install` runs its own.

use std::{path::Path, process::ExitCode};

use piko_db::local::LocalDatabase;
use piko_txn::{
    conflict::Overwrite,
    history::{LocalZone, Query},
    session::{Settings, Undo, UndoFailure, find_undo, prepare_undo},
};

use super::plan::{Format, Reach, print_diagnostics, print_steps};
use super::txn::{Progress, RunSettings, SideEffects, proceed, report_prepare_failure, run};
use crate::i18n::{print_note, print_warning, tr};
use crate::output::{emit, report as report_error};

/// What the user chose for this run. What `pacman.conf` decides is in [`Settings`].
#[derive(Debug, Default)]
pub struct Options {
    /// `--overwrite` glob patterns.
    pub overwrite: Vec<String>,
    /// What the transaction is allowed to run, and where it is recorded.
    pub side_effects: SideEffects,
    /// Skip the confirmation prompt.
    pub noconfirm: bool,
}

/// Undoes the newest transaction that is not undone yet.
pub fn undo(
    root: &Path,
    dbpath: &Path,
    local: &LocalDatabase,
    settings: Settings,
    options: Options,
    zone: LocalZone,
    out: &mut impl std::io::Write,
) -> ExitCode {
    let found = match find(root, dbpath, local, &settings) {
        Ok(found) => found,
        Err(code) => return code,
    };
    let candidates = found.candidates();
    let prepared = match prepare_undo(local, &found, &candidates, &settings.hold_pkg) {
        Ok(prepared) => prepared,
        Err(failure) => {
            report_prepare_failure(&failure);
            return ExitCode::FAILURE;
        }
    };
    print_diagnostics(&prepared.universe, &prepared.plan, Reach::NamedTargets);
    if !super::removal::hold_allows(&prepared.held, options.noconfirm, out) {
        return ExitCode::FAILURE;
    }

    emit!(out, "{}", heading(&found, zone));
    emit!(out, "");
    let cache = &piko_db::solve::NoCache;
    let code = print_steps(&prepared.universe, &prepared.plan, Format::Full, cache, None, out);
    if code != ExitCode::SUCCESS {
        return code;
    }
    emit!(out, "");
    print_limits(&found, root, out);
    if !proceed(out, options.noconfirm, &format!("{} ", tr!("undo-prompt"))) {
        return ExitCode::SUCCESS;
    }

    // After the prompt, so Ctrl+C there still ends the process at once.
    let cancel = match crate::signal::install_cancel_handler() {
        Ok((cancel, _mode)) => cancel,
        Err(error) => {
            report_error(&error);
            return ExitCode::FAILURE;
        }
    };
    let (plan, source) = match prepared
        .transaction(&settings)
        .and_then(|plan| Ok((plan, prepared.source(&settings)?)))
    {
        Ok(ready) => ready,
        Err(error) => {
            report_error(&error);
            return ExitCode::FAILURE;
        }
    };
    let steplist = crate::progress::StepList::new();
    run(
        root,
        dbpath,
        plan,
        source.as_ref(),
        Progress { steplist: &steplist, download: None, download_head: None },
        RunSettings {
            overwrite: Overwrite::from_patterns(options.overwrite, root),
            scriptlets: options.side_effects.scriptlets,
            hook_dirs: settings.hook_dirs,
            patterns: settings.patterns,
            recording: options.side_effects.recording,
            check_space: settings.check_space,
            cancel: Some(cancel),
            report_pending: true,
            problems_shown: Vec::new(),
        },
        out,
    )
}

/// Shows what [`undo`] would do, and changes nothing.
pub fn preview(
    root: &Path,
    dbpath: &Path,
    local: &LocalDatabase,
    settings: &Settings,
    format: Format,
    zone: LocalZone,
    out: &mut impl std::io::Write,
) -> ExitCode {
    let found = match find(root, dbpath, local, settings) {
        Ok(found) => found,
        Err(code) => return code,
    };
    let candidates = found.candidates();
    let prepared = match prepare_undo(local, &found, &candidates, &settings.hold_pkg) {
        Ok(prepared) => prepared,
        Err(failure) => {
            report_prepare_failure(&failure);
            return ExitCode::FAILURE;
        }
    };
    print_diagnostics(&prepared.universe, &prepared.plan, Reach::NamedTargets);
    // A preview asks nothing, so a held package refuses it, as for `piko plan -R`.
    if !super::removal::hold_allows(&prepared.held, true, out) {
        return ExitCode::FAILURE;
    }
    if format == Format::Full {
        emit!(out, "{}", heading(&found, zone));
        emit!(out, "");
    }
    let cache = &piko_db::solve::NoCache;
    let code = print_steps(&prepared.universe, &prepared.plan, format, cache, None, out);
    if code == ExitCode::SUCCESS && format == Format::Full {
        emit!(out, "");
        print_limits(&found, root, out);
    }
    code
}

/// Reads the history and finds what to undo. A failure is reported before this returns.
fn find(
    root: &Path,
    dbpath: &Path,
    local: &LocalDatabase,
    settings: &Settings,
) -> Result<Undo, ExitCode> {
    let store = piko_txn::history::store::path(dbpath);
    let records =
        piko_txn::history::read(Some(&settings.log_file), Some(&store), &Query::default())
            .map_err(|problem| {
                report_error(&problem);
                ExitCode::FAILURE
            })?;
    find_undo(&records, local, root, dbpath, settings).map_err(|failure| {
        report_error(&failure);
        if matches!(failure, UndoFailure::NotCached { .. }) {
            print_note!("undo-not-cached-hint");
        }
        ExitCode::FAILURE
    })
}

/// The line that says which transaction is undone: its date, and its command line when the history
/// holds one.
fn heading(found: &Undo, zone: LocalZone) -> String {
    let when = found.transaction.started.map_or_else(
        || tr!("history-unknown-date"),
        |epoch| piko_txn::history::render_timestamp(epoch, zone),
    );
    match &found.transaction.command {
        Some(command) => {
            tr!("undo-heading-command", when = when, command = piko_db::printable(command))
        }
        None => tr!("undo-heading", when = when),
    }
}

/// How many files [`listed`] names. An `--overwrite '*'` can release thousands.
const FILES_SHOWN: usize = 10;

/// The full paths of `files`, the first [`FILES_SHOWN`] of them named.
fn listed(files: &[std::path::PathBuf], root: &Path) -> String {
    let mut names: Vec<String> = files
        .iter()
        .take(FILES_SHOWN)
        .map(|path| piko_db::printable_path(&root.join(path)).to_string())
        .collect();
    let more = files.len().saturating_sub(FILES_SHOWN);
    if more > 0 {
        names.push(tr!("undo-more-files", count = more));
    }
    names.join(", ")
}

/// Deletes the files kept for an undo.
pub fn clear_stash(dbpath: &Path, noconfirm: bool, out: &mut impl std::io::Write) -> ExitCode {
    if !proceed(out, noconfirm, &format!("{} ", tr!("undo-prompt-clear-stash"))) {
        return ExitCode::SUCCESS;
    }
    let cleared = match piko_txn::session::clear_stash(dbpath) {
        Ok(cleared) => cleared,
        Err(error) => {
            report_error(&error);
            return ExitCode::FAILURE;
        }
    };
    if let Some(error) = &cleared.lock_not_removed {
        let path = dbpath.join(piko_db_write::LOCK_FILE);
        crate::output::warn(super::lock_warning(&path, error));
    }
    let size = crate::output::human_size(cleared.bytes);
    emit!(out, "{}", tr!("undo-stash-cleared", count = cleared.transactions, size = size));
    ExitCode::SUCCESS
}

/// Says what the undo does not bring back, and what follows it. Printed before the prompt, on
/// stderr like every other note.
///
/// `out` is flushed first: it is buffered, and the notes speak of the steps it lists.
fn print_limits(found: &Undo, root: &Path, out: &mut impl std::io::Write) {
    let _ = out.flush();
    if !found.assumed_explicit.is_empty() {
        print_warning!("undo-assumed-explicit", packages = found.assumed_explicit.join(", "));
    }
    if !found.restored.is_empty() {
        print_note!("undo-restored", paths = listed(&found.restored, root));
    }
    if !found.lost.is_empty() {
        print_warning!("undo-lost", paths = listed(&found.lost, root));
    }
    if found.lost_unnamed {
        print_warning!("undo-lost-unnamed");
    }
    for path in &found.left {
        print_note!("undo-left", path = piko_db::printable_path(&root.join(path)));
    }
    print_note!("undo-limits");
    if !found.files.is_empty() {
        print_note!("undo-partial-upgrade");
    }
}
