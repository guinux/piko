//! `piko info`: one or more packages' metadata, from the installed database, a single named
//! repository, or the installed database with a repository fallback.
//!
//! [`installed_then_repos`] resolves each name via [`piko_db::search::resolve_installed_or_repo`], the
//! same "installed first, then the configured repositories in file (priority) order" rule
//! [`crate::cmd::files::files_installed_then_repos`] uses. It skips that function's
//! per-repository batching, since an `info` lookup has no shared archive walk to batch, unlike
//! a `.files` read.
//!
//! More than one name prints each entry in turn, separated by a blank line. A name that
//! cannot be found, or whose `desc` cannot be read, is reported to stderr without stopping the
//! rest. This is the same continue-past-a-miss convention [`crate::cmd::files`] and
//! [`crate::cmd::check`] use for more than one name.

use std::process::ExitCode;

use piko_db::local::LocalDatabase;
use piko_db::repo::RepoDatabase;
use piko_db::search::{LocalOrRepo, repository_of, resolve_installed_or_repo};

use crate::cmd::local;
use crate::output::emit;

/// `piko info --installed <name>...`: each named package's metadata from the installed
/// database only.
///
/// `dbs`, the configured repositories in file (priority) order, only name the repository each
/// package comes from. A package none of them holds is printed without one.
pub fn installed(
    db: &LocalDatabase,
    dbs: &[RepoDatabase],
    names: &[String],
    zone: piko_txn::history::LocalZone,
    out: &mut impl std::io::Write,
) -> ExitCode {
    let installed = local::Installed::new(db);
    let mut ok = true;

    for (index, name) in names.iter().enumerate() {
        if index > 0 {
            emit!(out, "");
        }
        let Some(package) = db.get_str(name) else {
            crate::i18n::print_error!("cli-not-installed", name = name.to_string());
            ok = false;
            continue;
        };
        let repository = repository_of(dbs, name).map(RepoDatabase::name);
        if local::info(&installed, package, repository, zone, out) != ExitCode::SUCCESS {
            ok = false;
        }
    }

    if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// `piko info <name>... --repo <name>`: each named package's metadata from a single repository
/// database archive only.
pub fn repo(
    db: &RepoDatabase,
    names: &[String],
    zone: piko_txn::history::LocalZone,
    out: &mut impl std::io::Write,
) -> ExitCode {
    let mut ok = true;

    for (index, name) in names.iter().enumerate() {
        if index > 0 {
            emit!(out, "");
        }
        let Some(package) = db.get_str(name) else {
            crate::i18n::print_error!(
                "cli-not-in-repository",
                name = name.to_string(),
                path = db.path().display().to_string()
            );
            ok = false;
            continue;
        };
        if crate::cmd::repo::repo_info(db, package, zone, out) != ExitCode::SUCCESS {
            ok = false;
        }
    }

    if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// `piko info <name>...` (default source, neither `--installed` nor `--repo` given): each named
/// package's metadata.
///
/// Checks installed packages first. For any name not installed, checks `dbs`, the configured
/// repositories, in file (priority) order. An installed package is printed with the first of
/// `dbs` that holds it, as its repository.
///
/// `dbs` need not hold every configured repository. The caller opens only as many as are
/// needed to find every name, installed or not. A foreign package opens them all.
/// That goes through [`crate::context::open_repos_for_packages`], the same as
/// [`crate::cmd::files::files_installed_then_repos`].
pub fn installed_then_repos(
    local: &LocalDatabase,
    dbs: &[RepoDatabase],
    names: &[String],
    zone: piko_txn::history::LocalZone,
    out: &mut impl std::io::Write,
) -> ExitCode {
    let installed = local::Installed::new(local);
    let mut ok = true;

    for (index, name) in names.iter().enumerate() {
        if index > 0 {
            emit!(out, "");
        }
        match resolve_installed_or_repo(local, dbs, name) {
            Some(LocalOrRepo::Local(package)) => {
                let repository = repository_of(dbs, name).map(RepoDatabase::name);
                if self::local::info(&installed, package, repository, zone, out)
                    != ExitCode::SUCCESS
                {
                    ok = false;
                }
            }
            Some(LocalOrRepo::Repo(index, package)) => {
                if let Some(db) = dbs.get(index)
                    && crate::cmd::repo::repo_info(db, package, zone, out) != ExitCode::SUCCESS
                {
                    ok = false;
                }
            }
            None => {
                crate::i18n::print_error!("cli-not-found-anywhere", name = name.to_string());
                ok = false;
            }
        }
    }

    if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
