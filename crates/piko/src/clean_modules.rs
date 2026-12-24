//! `piko __clean-modules`: deletes the modules kept for a kernel that does not run any more.
//!
//! `piko-clean-modules.service` runs it when the system starts. It is not a subcommand, as
//! `__generate` is not: nothing the user runs. [`piko_txn::session::clean_kept_modules`] does the
//! work, on the system that `/etc/pacman.conf` describes.

use std::ffi::OsStr;
use std::path::Path;
use std::process::ExitCode;

use piko_db::config::PacmanConfig;
use piko_i18n::Localize as _;
use piko_txn::{Error, session};

/// The hidden argument.
const ARGUMENT: &str = "__clean-modules";

/// Deletes the modules if this process started for it, and `None` for an ordinary `piko`.
pub fn run_if_requested() -> Option<ExitCode> {
    let mut arguments = std::env::args_os().skip(1);
    if arguments.next()? != OsStr::new(ARGUMENT) {
        return None;
    }
    Some(if arguments.next().is_none() {
        clean(Path::new("/etc/pacman.conf"))
    } else {
        ExitCode::FAILURE
    })
}

/// A configuration that cannot be read is a failure, and no default replaces it: against the
/// wrong database, a file that a package owns looks like one that nobody does.
fn clean(config: &Path) -> ExitCode {
    let options = match PacmanConfig::open(config) {
        Ok(config) => config.options,
        Err(error) => {
            eprintln!("{}", crate::i18n::error(&crate::i18n::render(&error.message())));
            return ExitCode::FAILURE;
        }
    };
    let cleaned = match session::clean_kept_modules(&options.root_dir, &options.db_path) {
        Ok(cleaned) => cleaned,
        Err(error) => {
            eprintln!("{}", crate::i18n::error(&crate::i18n::render(&error.message())));
            return if can_wait(&error) { ExitCode::SUCCESS } else { ExitCode::FAILURE };
        }
    };
    for release in &cleaned.deleted {
        println!(
            "{}",
            crate::i18n::tr!("clean-modules-deleted", release = piko_db::printable(release))
        );
    }
    for problem in &cleaned.problems {
        crate::output::warn(crate::i18n::render(&problem.message()));
    }
    if let Some(error) = &cleaned.lock_not_removed {
        let path = options.db_path.join(piko_db_write::LOCK_FILE);
        crate::output::warn(crate::cmd::lock_warning(&path, error));
    }
    if cleaned.problems.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// Whether `error` is a state that the user has to end first: a lock, or a transaction that
/// stopped part-way. Every other command reports it, so the unit does not fail for it. The next
/// start tries again.
const fn can_wait(error: &Error) -> bool {
    matches!(
        error,
        Error::Database(piko_db_write::Error::DatabaseLocked { .. })
            | Error::UnfinishedTransaction { .. }
            | Error::JournalUnreadable { .. }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The unit runs this command, and only when the directory of the records holds one.
    #[test]
    fn the_unit_names_the_command_and_the_records() {
        let unit = include_str!("../data/piko-clean-modules.service");
        let lines: Vec<&str> = unit.lines().collect();
        assert!(lines.contains(&format!("ExecStart=/usr/bin/piko {ARGUMENT}").as_str()));
        let records = piko_txn::kept_modules::RECORD_DIR;
        assert!(lines.contains(&format!("ConditionDirectoryNotEmpty=/{records}").as_str()));
    }

    #[test]
    fn a_configuration_that_cannot_be_read_deletes_nothing() {
        assert_eq!(clean(Path::new("/nonexistent/pacman.conf")), ExitCode::FAILURE);
    }
}
