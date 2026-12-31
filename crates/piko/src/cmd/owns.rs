//! `piko owns`: the installed package that owns a file, pacman's `-Qo`.
//!
//! The inverse of [`crate::cmd::files`], and its visual hierarchy is the inverse too. There the
//! path is the payload and the owning package is context, so `files` dims the name. Here the
//! owning package is the answer and the path is an echo of the question, so this dims the path.
//!
//! It continues past a target nothing owns, the same as `files` does. Each miss goes to stderr,
//! the run keeps going, and the failure comes at the end.
//!
//! A file list that cannot be read is a warning, given only when its package can own a target:
//! "No package owns" would otherwise state what piko does not know.

use std::{
    path::{Path, PathBuf},
    process::ExitCode,
};

use piko_db::local::LocalDatabase;
use piko_txn::owner::query;

use crate::output::{emit, report, warn_caused_by};

/// The `PATH` entries, in order, for a target that holds no `/`.
///
/// This function reads them rather than [`piko_txn::owner`], so the rule stays in the library
/// and the environment stays a front-end concern. An unset `PATH` gives an empty list, which is
/// the same answer as a `PATH` holding nothing useful.
fn search_path() -> Vec<PathBuf> {
    std::env::var_os("PATH").map(|path| std::env::split_paths(&path).collect()).unwrap_or_default()
}

/// Formats the line printed for one owner: `"{path} is owned by {name} {version}"` with `path`
/// dimmed, or just `"{name}"` in `--quiet` mode.
///
/// A pure formatter, not a printer, for the reason [`crate::cmd::files`] states: [`emit`] must be
/// called from the function that owns the loop, so a broken-pipe write stops that loop.
fn owner_line(path: &str, name: impl std::fmt::Display, version: &str, quiet: bool) -> String {
    if quiet {
        format!("{name}")
    } else {
        let dim = console::Style::new().dim();
        let path = dim.apply_to(piko_db::printable(path)).to_string();
        crate::i18n::tr!(
            "owns-owned-by",
            path = path,
            name = name.to_string(),
            version = version.to_string()
        )
    }
}

/// `piko owns <path>...`: the installed package that owns each path.
///
/// Asks [`query`] about every target at once, because each call walks the installed packages.
pub fn owns(
    db: &LocalDatabase,
    root: &Path,
    targets: &[String],
    quiet: bool,
    out: &mut impl std::io::Write,
) -> ExitCode {
    let found = query(db, root, targets, &search_path());
    let mut ok = true;
    let mut warned = false;

    for answer in found.answers {
        let answer = match answer {
            Ok(answer) => answer,
            Err(error) => {
                report(&error);
                ok = false;
                continue;
            }
        };

        if !answer.complete && !warned {
            warned = true;
            for unread in &found.unread {
                warn_caused_by(
                    crate::i18n::tr!("owns-unread-files", package = unread.package.to_string()),
                    &*unread.error,
                );
            }
        }

        if answer.owners.is_empty() {
            // The refused target is the one the resolution settled on, not the resolved path.
            // A refusal can be the resolution itself failing, and echoing a half-resolved path
            // would name something the user did not type.
            crate::i18n::print_error!("owns-no-owner", path = answer.query.named.to_string());
            ok = false;
            continue;
        }

        for name in &answer.owners {
            let version = db
                .get_str(name)
                .map_or_else(|| "?".to_owned(), |package| package.version().to_string());
            emit!(out, "{}", owner_line(&answer.query.resolved, name, &version, quiet));
        }
    }

    if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
