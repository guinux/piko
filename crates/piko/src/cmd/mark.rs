//! `piko mark`: changing why installed packages are installed.
//!
//! Rendering only. [`piko_txn::session::mark`] holds the lock, refuses and writes.

use std::{path::Path, process::ExitCode};

use alpm_types::PackageInstallReason;
use piko_txn::history::Recording;

use crate::i18n::tr;
use crate::output::{emit, escaped, report, warn};

/// Records `reason` for each package of `names`, and prints one line for each. `report_command` is
/// the command that reports an unfinished transaction of this database.
pub fn mark(
    root: &Path,
    dbpath: &Path,
    names: &[String],
    reason: PackageInstallReason,
    recording: &Recording,
    report_command: &str,
    out: &mut impl std::io::Write,
) -> ExitCode {
    let marking = match piko_txn::session::mark(root, dbpath, names, reason, recording) {
        Ok(marking) => marking,
        Err(error) => {
            report(&error);
            for remedy in error.remedies() {
                eprintln!(
                    "{}",
                    crate::i18n::note(&super::txn::remedy_text(&remedy, report_command))
                );
            }
            return ExitCode::FAILURE;
        }
    };
    // Before the listing, whose write can fail and end the command.
    if let Some(problem) = &marking.history_problem {
        warn(crate::i18n::localized(problem));
    }
    if let Some(error) = &marking.lock_not_removed {
        warn(super::lock_warning(&dbpath.join(piko_db_write::LOCK_FILE), error));
    }
    if let Some((name, error)) = &marking.stopped {
        report(error);
        crate::i18n::print_note!("mark-stopped", package = escaped(name));
    }

    for name in &marking.changed {
        let package = escaped(name);
        let line = match reason {
            PackageInstallReason::Explicit => tr!("mark-explicit", package = package),
            PackageInstallReason::Depend => tr!("mark-depend", package = package),
        };
        emit!(out, "{line}");
    }
    for name in &marking.unchanged {
        let package = escaped(name);
        let line = match reason {
            PackageInstallReason::Explicit => tr!("mark-already-explicit", package = package),
            PackageInstallReason::Depend => tr!("mark-already-depend", package = package),
        };
        emit!(out, "{line}");
    }
    if marking.stopped.is_some() { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}
