//! The `piko` command line interface.
//!
//! This file only dispatches commands. Each subcommand family has its own module under `cmd`.

mod clean_modules;
mod cli;
mod cmd;
mod context;
mod error;
mod generate;
mod help;
mod i18n;
mod output;
mod parse_error;
mod privilege;
mod progress;
mod signal;
mod style;

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{CommandFactory as _, FromArgMatches as _};
use piko_db::resolve::IgnoreList;

use crate::cli::{Cli, Command};
use crate::context::{
    ConfigCache, cache_dirs, open_all_repos, open_catalog_repos, open_local_db, open_named_repo,
    open_repos_for_packages, path_patterns, recording, recording_into, require_pacman_config,
    resolve_dbpath, resolve_gpg_dir, resolve_log_file, resolve_root_dir, transaction_settings,
};
use crate::error::Error;
use crate::output::report;
use crate::privilege::{Target, require_root};

fn main() -> ExitCode {
    // This runs before clap parses anything. The helper's arguments are a program and that
    // program's own arguments; no argument parser should interpret them. See `piko_txn::exec`
    // for why piko re-executes itself at all.
    if let Some(code) = exec_helper() {
        return code;
    }
    // The download helper, for the same reason. See `piko_net::Sandbox`.
    if let Some(code) = piko_net::run_helper_if_requested() {
        return code;
    }

    // The completions and the manual pages, for a package. Nothing the user runs.
    if let Some(code) = generate::run_if_requested() {
        return code;
    }

    // The cleanup of the modules, for the systemd unit.
    if let Some(code) = clean_modules::run_if_requested() {
        return code;
    }

    // Read once, so every timestamp piko writes or shows uses one zone.
    let zone = piko_txn::history::LocalZone::capture();
    let command = help::localize(Cli::command(), i18n::language());
    let matches = command
        .try_get_matches()
        .unwrap_or_else(|error| error.apply::<parse_error::Formatter>().exit());
    let cli = Cli::from_arg_matches(&matches)
        .unwrap_or_else(|error| error.apply::<parse_error::Formatter>().exit());

    match run(&cli, zone) {
        Ok(code) => code,
        Err(error) => {
            report(&error);
            ExitCode::FAILURE
        }
    }
}

/// Becomes the exec helper if this process started as one.
///
/// Returns `None` for an ordinary `piko` invocation. On success it never returns: the helper
/// `exec`s the requested program over this process.
///
/// [`piko_txn::exec::Runner`] wires the failure message's stderr to the same pipe as the
/// command's own output. So "could not enter the root /mnt" arrives alongside whatever else
/// the command said, instead of vanishing.
fn exec_helper() -> Option<ExitCode> {
    let mut arguments = std::env::args_os();
    let _program = arguments.next();
    if !piko_txn::exec::is_helper_argument(&arguments.next()?) {
        return None;
    }

    let Err(message) = piko_txn::exec::helper_main(&arguments.collect::<Vec<_>>());
    eprintln!("{}", crate::i18n::error(&message.to_string()));
    Some(ExitCode::FAILURE)
}

fn run(cli: &Cli, zone: piko_txn::history::LocalZone) -> Result<ExitCode, Error> {
    // stdout is locked once and buffered here, because `piko list` writes over a thousand
    // lines.
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());

    let config = ConfigCache::default();

    let code = match &cli.command {
        Command::List {
            installed: _,
            repos,
            repo,
            explicit,
            orphans,
            foreign,
            groups,
            with_members,
            quiet,
        } => {
            if let Some(names) = groups {
                // `--repo`/`--repos` select the side a group listing reads, the way they
                // select the side a package listing reads. Neither means the installed set.
                match (repo, repos) {
                    (Some(name), _) => {
                        let db = open_named_repo(cli, &config, name)?;
                        cmd::list::repo_groups([&db], names, *with_members, *quiet, &mut out)
                    }
                    (None, true) => {
                        let opened = open_all_repos(cli, &config)?;
                        cmd::list::repo_groups(
                            opened.iter().map(|(_, db)| db),
                            names,
                            *with_members,
                            *quiet,
                            &mut out,
                        )
                    }
                    (None, false) => cmd::list::groups(
                        &open_local_db(cli, &config)?,
                        names,
                        *with_members,
                        *quiet,
                        &mut out,
                    ),
                }
            } else if *explicit {
                cmd::list::explicit(&open_local_db(cli, &config)?, *quiet, &mut out)
            } else if *orphans {
                cmd::list::orphans(&open_local_db(cli, &config)?, *quiet, &mut out)
            } else if *foreign {
                let local = open_local_db(cli, &config)?;
                let repos = open_all_repos(cli, &config)?;
                cmd::list::foreign(&local, repos.iter().map(|(_, db)| db), *quiet, &mut out)
            } else {
                match repo {
                    Some(name) => {
                        let db = open_named_repo(cli, &config, name)?;
                        cmd::list::repo(&db, *quiet, &mut out)
                    }
                    None if *repos => cmd::list::repo_names(
                        require_pacman_config(cli, &config)?,
                        *quiet,
                        &mut out,
                    ),
                    None => cmd::list::installed(&open_local_db(cli, &config)?, *quiet, &mut out),
                }
            }
        }
        Command::Files { packages, installed, repo, quiet } => match repo {
            Some(name) => {
                let db = open_named_repo(cli, &config, name)?;
                cmd::files::files_repo(&db, packages, *quiet, &mut out)
            }
            None if *installed => cmd::files::files_installed(
                &open_local_db(cli, &config)?,
                packages,
                *quiet,
                &mut out,
            ),
            None => {
                let local = open_local_db(cli, &config)?;
                let missing = not_installed(&local, packages);
                let dbs = open_repos_for_packages(cli, &config, &missing)?;
                cmd::files::files_installed_then_repos(&local, &dbs, packages, *quiet, &mut out)
            }
        },
        Command::Owns { paths, quiet } => {
            let root = resolve_root_dir(cli, &config);
            cmd::owns::owns(&open_local_db(cli, &config)?, &root, paths, *quiet, &mut out)
        }
        Command::Info { packages, installed, repo } => match repo {
            Some(name) => {
                let db = open_named_repo(cli, &config, name)?;
                cmd::info::repo(&db, packages, zone, &mut out)
            }
            None if *installed => {
                let local = open_local_db(cli, &config)?;
                let dbs = info_repositories(cli, &config, packages, &[])?;
                cmd::info::installed(&local, &dbs, packages, zone, &mut out)
            }
            None => {
                let local = open_local_db(cli, &config)?;
                let missing = not_installed(&local, packages);
                let dbs = info_repositories(cli, &config, packages, &missing)?;
                cmd::info::installed_then_repos(&local, &dbs, packages, zone, &mut out)
            }
        },
        Command::Check { packages: _, database: true } => {
            cmd::check::check_database(&open_local_db(cli, &config)?, &mut out)
        }
        Command::Check { packages, database: false } => {
            let root = resolve_root_dir(cli, &config);
            let patterns = path_patterns(cli, &config);
            let no_extract = &patterns.no_extract;
            let db = open_local_db(cli, &config)?;
            if packages.is_empty() {
                cmd::check::check_all(&db, &root, no_extract, &mut out)
            } else {
                cmd::check::check_selected(&db, packages, &root, no_extract, &mut out)
            }
        }
        Command::Search { terms, installed, repos, repo, quiet } => {
            if cmd::search::all_blank(terms) {
                crate::i18n::print_error!("main-blank-search");
                return Ok(ExitCode::FAILURE);
            }
            if *installed {
                cmd::search::installed(&open_local_db(cli, &config)?, terms, *quiet, &mut out)
            } else {
                let dbs: Vec<piko_db::repo::RepoDatabase> = match repo {
                    Some(repo) => vec![open_named_repo(cli, &config, repo)?],
                    // `alpm_db_search` finds nothing in a repository whose `Usage` does not
                    // include `Search` (`db.c:447`). `--repo` names its repository on purpose,
                    // as `pacman -Sl <repo>` does, so it is not filtered.
                    None => open_all_repos(cli, &config)?
                        .into_iter()
                        .filter(|(usage, _)| usage.contains(piko_db::config::DbUsage::SEARCH))
                        .map(|(_, db)| db)
                        .collect(),
                };
                // `--repo` names one specific repository to search. That alone makes the
                // search repos-only, even without `--repos`. Being installed has nothing to
                // do with any one repository. A merged search would otherwise show an
                // `[Installed]` package the same way, whichever repository `--repo` named.
                if *repos || repo.is_some() {
                    cmd::search::repos_only(&dbs, terms, *quiet, &mut out)
                } else {
                    cmd::search::merged(
                        &open_local_db(cli, &config)?,
                        &dbs,
                        terms,
                        *quiet,
                        &mut out,
                    )
                }
            }
        }
        Command::CheckUpdates { repo_paths, norefresh, quiet, max_age } => cmd::updates::run(
            cli,
            &config,
            cmd::updates::Options {
                archives: repo_paths,
                norefresh: *norefresh,
                quiet: *quiet,
                max_age: *max_age,
                zone,
            },
            &mut out,
        )?,
        Command::Resolve { target } => {
            let parsed = require_pacman_config(cli, &config)?;
            let opened = open_all_repos(cli, &config)?;
            let ignores = IgnoreList::new(&parsed.options.ignore_pkg, &parsed.options.ignore_group);
            cmd::sync::resolve_and_print(&opened, ignores, target, &mut out)
        }
        Command::Plan {
            targets,
            needed,
            names,
            explain,
            remove,
            recursive,
            cascade,
            sysupgrade,
            downgrade,
            max_age,
            undo,
        } => {
            let format = if *names { cmd::plan::Format::Names } else { cmd::plan::Format::Full };
            if *undo {
                let root = resolve_root_dir(cli, &config);
                let settings =
                    transaction_settings(cli, require_pacman_config(cli, &config)?, &root, &[]);
                cmd::undo::preview(
                    &root,
                    &resolve_dbpath(cli, &config),
                    &open_local_db(cli, &config)?,
                    &settings,
                    format,
                    zone,
                    &mut out,
                )
            } else {
                let mode = if *remove {
                    cmd::plan::Mode::Remove { recursive: *recursive, cascade: *cascade }
                } else {
                    cmd::plan::Mode::Install {
                        needed: *needed,
                        sysupgrade: *sysupgrade,
                        downgrade: *downgrade,
                    }
                };
                let request = cmd::plan::Request {
                    targets,
                    mode,
                    format,
                    explain: *explain,
                    max_age: *max_age,
                };
                cmd::plan::run(cli, &config, request, zone, &mut out)?
            }
        }
        Command::Why { package } => cmd::why::why(&open_local_db(cli, &config)?, package, &mut out),
        Command::Install {
            root,
            packages,
            needed,
            asdeps,
            asexplicit,
            overwrite,
            allow_broken_links,
            noscriptlet,
            hookdir,
            noconfirm,
            download_only,
        } => {
            let root = root.clone().unwrap_or_else(|| resolve_root_dir(cli, &config));
            require_transaction_root("install", cli, &config, &root)?;
            sync(
                cli,
                &config,
                SyncArgs {
                    root: &root,
                    targets: packages,
                    reasons: reason_policy(*asdeps, *asexplicit),
                    needed: *needed,
                    sysupgrade: None,
                    refresh: false,
                    force: false,
                    accept_older: false,
                    max_age: 0,
                    overwrite,
                    allow_broken_links: *allow_broken_links,
                    noscriptlet: *noscriptlet,
                    hookdir,
                    noconfirm: *noconfirm,
                    download_only: *download_only,
                    zone,
                },
                &mut out,
            )?
        }
        Command::Update {
            root,
            targets,
            needed,
            downgrade,
            norefresh,
            force,
            accept_older,
            max_age,
            overwrite,
            allow_broken_links,
            noscriptlet,
            hookdir,
            noconfirm,
            download_only,
        } => {
            let root = root.clone().unwrap_or_else(|| resolve_root_dir(cli, &config));
            require_transaction_root("update", cli, &config, &root)?;
            sync(
                cli,
                &config,
                SyncArgs {
                    root: &root,
                    targets,
                    reasons: piko_txn::ReasonPolicy::AsResolved,
                    needed: *needed,
                    sysupgrade: Some(*downgrade),
                    refresh: !*norefresh,
                    force: *force,
                    accept_older: *accept_older,
                    max_age: *max_age,
                    overwrite,
                    allow_broken_links: *allow_broken_links,
                    noscriptlet: *noscriptlet,
                    hookdir,
                    noconfirm: *noconfirm,
                    download_only: *download_only,
                    zone,
                },
                &mut out,
            )?
        }
        Command::Remove {
            root,
            packages,
            nosave,
            recursive,
            cascade,
            nodeps,
            noscriptlet,
            hookdir,
            noconfirm,
        } => {
            let root = root.clone().unwrap_or_else(|| resolve_root_dir(cli, &config));
            require_transaction_root("remove", cli, &config, &root)?;
            // After the privilege check, which runs before anything is opened. A removal reads
            // `HoldPkg`, `NoUpgrade`, `HookDir` and `LogFile` from the config. With their empty
            // fallbacks, a broken config would remove a held package without asking, as pacman,
            // which refuses to run at all, never does.
            let parsed = require_pacman_config(cli, &config)?;
            let settings = transaction_settings(cli, parsed, &root, hookdir);
            let dbpath = resolve_dbpath(cli, &config);
            let record = recording_into(settings.log_file.clone(), &dbpath, zone);
            cmd::txn::note_running(&record);
            cmd::txn::remove(
                &root,
                &dbpath,
                packages,
                settings,
                cmd::txn::RemoveOptions {
                    no_save: *nosave,
                    recursive: *recursive,
                    cascade: *cascade,
                    nodeps: *nodeps,
                    noconfirm: *noconfirm,
                },
                cmd::txn::SideEffects {
                    scriptlets: !*noscriptlet,
                    recording: record,
                    report: report_command(cli),
                },
                &mut out,
            )
        }
        Command::Mark { root, packages, asdeps, asexplicit: _ } => {
            let root = root.clone().unwrap_or_else(|| resolve_root_dir(cli, &config));
            require_transaction_root("mark", cli, &config, &root)?;
            // The fallback of a `DBPath` that cannot be read names another database.
            require_pacman_config(cli, &config)?;
            let dbpath = resolve_dbpath(cli, &config);
            let record = recording(cli, &config, &dbpath, zone);
            cmd::txn::note_running(&record);
            // clap requires one of the two flags, and refuses both.
            let reason = if *asdeps {
                alpm_types::PackageInstallReason::Depend
            } else {
                alpm_types::PackageInstallReason::Explicit
            };
            cmd::mark::mark(
                &root,
                &dbpath,
                packages,
                reason,
                &record,
                &report_command(cli),
                &mut out,
            )
        }
        Command::Undo { root, overwrite, noscriptlet, hookdir, noconfirm, clear_stash } => {
            let root = root.clone().unwrap_or_else(|| resolve_root_dir(cli, &config));
            require_transaction_root("undo", cli, &config, &root)?;
            if *clear_stash {
                let dbpath = resolve_dbpath(cli, &config);
                return Ok(cmd::undo::clear_stash(&dbpath, *noconfirm, &mut out));
            }
            let parsed = require_pacman_config(cli, &config)?;
            let settings = transaction_settings(cli, parsed, &root, hookdir);
            let dbpath = resolve_dbpath(cli, &config);
            let local = open_local_db(cli, &config)?;
            let record = recording_into(settings.log_file.clone(), &dbpath, zone);
            cmd::txn::note_running(&record);
            cmd::undo::undo(
                &root,
                &dbpath,
                &local,
                settings,
                cmd::undo::Options {
                    overwrite: overwrite.clone(),
                    side_effects: cmd::txn::SideEffects {
                        scriptlets: !*noscriptlet,
                        recording: record,
                        report: report_command(cli),
                    },
                    noconfirm: *noconfirm,
                },
                zone,
                &mut out,
            )
        }
        Command::Refresh { repos, force, files, accept_older, max_age } => {
            require_root(
                "refresh",
                &Target::Databases {
                    dbpath: &resolve_dbpath(cli, &config),
                    named: cli.dbpath.is_some(),
                },
            )?;
            // Before the first line goes to the log. A refresh that cannot read its
            // configuration synchronizes nothing, and must not record that it did.
            let parsed = require_pacman_config(cli, &config)?;
            let record = recording(cli, &config, &resolve_dbpath(cli, &config), zone);
            cmd::txn::note_running(&record);
            let (cancel, _mode) = crate::signal::install_cancel_handler()?;
            cmd::refresh::refresh(
                parsed,
                &resolve_dbpath(cli, &config),
                repos,
                cmd::refresh::Options {
                    force: *force,
                    files: *files,
                    freshness: cmd::freshness::policy(*accept_older, *max_age),
                },
                &cancel,
                zone,
                &record,
            )
        }
        Command::Report { root: _ } => {
            let dbpath = resolve_dbpath(cli, &config);
            cmd::txn::report(
                &dbpath,
                global_flags(cli),
                context::configured_hook_dirs(cli, &config),
                &context::cache_dirs(&config, cli),
                &mut out,
            )
        }
        Command::History { last, package, since, until, all, quiet } => cmd::history::history(
            &resolve_log_file(cli, &config),
            &resolve_dbpath(cli, &config),
            cmd::history::Options {
                last: (!*all).then_some(*last),
                packages: package.clone(),
                since: since.clone(),
                until: until.clone(),
                quiet: *quiet,
                zone,
            },
            &mut out,
        ),
        Command::Merge { root, output, diffprog, mergeprog, threeway, paths } => {
            let root = root.clone().unwrap_or_else(|| resolve_root_dir(cli, &config));
            let selection = if paths.is_empty() {
                cmd::merge::Selection::All
            } else {
                cmd::merge::Selection::Typed(paths.clone())
            };
            cmd::merge::merge(
                &root,
                &open_local_db(cli, &config)?,
                cmd::merge::Options {
                    output: *output,
                    diffprog: diffprog.clone(),
                    mergeprog: mergeprog.clone(),
                    threeway: *threeway,
                    selection,
                    signing: context::signing_if_readable(cli, &config),
                    cache_dirs: cache_dirs(&config, cli),
                    log_file: resolve_log_file(cli, &config),
                    history: piko_txn::history::store::path(&resolve_dbpath(cli, &config)),
                },
                &mut out,
            )
        }
        Command::Conf { directive } => {
            cmd::conf::conf(require_pacman_config(cli, &config)?, directive.as_deref(), &mut out)
        }
        Command::Key { gpgdir: named, keyring_dir, command } => {
            let gpgdir = resolve_gpg_dir(named.as_deref(), cli, &config);
            if privilege::changes_keyring(command) {
                require_root("key", &Target::Keyring { gpgdir: &gpgdir, named: named.is_some() })?;
            }
            cmd::key::key(&gpgdir, keyring_dir, command, zone, &mut out)
        }
    };

    // A broken pipe is what `piko list | head` looks like. It is not a failure.
    if let Err(error) = out.flush()
        && error.kind() != io::ErrorKind::BrokenPipe
    {
        crate::i18n::print_error!("cli-write-failed", error = error.to_string());
        return Ok(ExitCode::FAILURE);
    }

    Ok(code)
}

/// Refuses a transaction into `root` unless this process may change the system.
///
/// `install`, `update`, `remove` and `undo` share this. See [`privilege`] for what counts as the system.
fn require_transaction_root(
    command: &'static str,
    cli: &Cli,
    config: &ConfigCache,
    root: &Path,
) -> Result<(), Error> {
    require_root(
        command,
        &Target::Transaction {
            root,
            dbpath: &resolve_dbpath(cli, config),
            dbpath_named: context::dbpath_is_named(cli, config),
        },
    )
}

/// The two install-reason flags, as one value.
///
/// clap rejects them together, so the third combination cannot reach here.
const fn reason_policy(as_deps: bool, as_explicit: bool) -> piko_txn::ReasonPolicy {
    match (as_deps, as_explicit) {
        (true, _) => piko_txn::ReasonPolicy::AllDeps,
        (_, true) => piko_txn::ReasonPolicy::AllExplicit,
        (false, false) => piko_txn::ReasonPolicy::AsResolved,
    }
}

/// The arguments `piko install` and `piko update` pass to [`sync`].
///
/// `install` honors `--asdeps` and `--asexplicit`, and never refreshes. `update` overrides no
/// install reason, always runs a sysupgrade pass, and refreshes by default, with its own flags
/// for that refresh. Every other flag matches in name, meaning, and default. This struct gathers
/// them so [`sync`] keeps a readable signature, the same idiom `cmd::txn::InstallOptions` and
/// `piko_txn::session::Catalog` use one layer down.
///
/// `cli.rs` keeps two separate sets of clap fields on purpose. The flags match, but the help
/// text does not. `install` documents each flag in full, and `update` restates it in one
/// line. That difference keeps `piko update --help` readable. That duplication is
/// documentation. The duplication this struct removes is not.
#[derive(Debug)]
struct SyncArgs<'a> {
    /// `--root`, already resolved to a `RootDir` fallback if omitted.
    root: &'a Path,
    /// The packages to install, or the extra targets to upgrade alongside everything else.
    targets: &'a [String],
    /// `--asdeps`/`--asexplicit`. Always [`piko_txn::ReasonPolicy::AsResolved`] for `update`,
    /// which has neither flag.
    reasons: piko_txn::ReasonPolicy,
    /// `--needed`: skip a named target already installed at the version that would be
    /// installed.
    needed: bool,
    /// `Some(downgrade)` runs `update`'s full-system upgrade pass. `None` is a plain install.
    sysupgrade: Option<bool>,
    /// Refresh repository databases before planning. Always `false` for `install`, which has
    /// no such flag. For `update`, `!--norefresh`.
    refresh: bool,
    /// `--force`. Always `false` for `install`, which has no such flag.
    force: bool,
    /// `--accept-older`. Always `false` for `install`, which has no such flag.
    accept_older: bool,
    /// `--max-age`, in days. `0` for `install`, which has no such flag and warns about no age.
    max_age: u64,
    /// `--overwrite` glob patterns.
    overwrite: &'a [String],
    /// `--allow-broken-links`.
    allow_broken_links: bool,
    /// `--noscriptlet`. Inverted into `SideEffects::scriptlets` by [`sync`].
    noscriptlet: bool,
    /// `--hookdir`, replacing the configured list when non-empty.
    hookdir: &'a [PathBuf],
    noconfirm: bool,
    /// `-w`/`--downloadonly`.
    download_only: bool,
    /// The time zone every timestamp is rendered in, read in `main`.
    zone: piko_txn::history::LocalZone,
}

fn not_installed(local: &piko_db::local::LocalDatabase, packages: &[String]) -> Vec<String> {
    packages.iter().filter(|name| local.get_str(name).is_none()).cloned().collect()
}

/// The repositories `piko info` opens for `packages`: enough of them to name the repository of
/// each installed package, and to find each package of `missing`, the names not installed.
///
/// An installed package needs no configuration to be printed. So a `pacman.conf` that cannot be
/// read only leaves out the repository of each, unless a name of `missing` needs one.
///
/// # Errors
///
/// [`context::ConfigUnavailable`] if `pacman.conf` could not be read and `missing` is not empty.
fn info_repositories(
    cli: &Cli,
    config: &ConfigCache,
    packages: &[String],
    missing: &[String],
) -> Result<Vec<piko_db::repo::RepoDatabase>, context::ConfigUnavailable> {
    match open_repos_for_packages(cli, config, packages) {
        Ok(dbs) => Ok(dbs),
        Err(_) if missing.is_empty() => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

/// The global flags of `cli` that a printed command repeats.
fn global_flags(cli: &Cli) -> cmd::txn::GlobalFlags<'_> {
    cmd::txn::GlobalFlags {
        config: Some(cli.config.as_path())
            .filter(|path| *path != Path::new(cli::DEFAULT_CONFIG_PATH)),
        dbpath: cli.dbpath.as_deref(),
    }
}

/// The command that reports what a transaction of this command line leaves when it stops.
fn report_command(cli: &Cli) -> String {
    cmd::txn::report_command(global_flags(cli), cli.root())
}

/// Runs `piko install` or `piko update`. It gathers everything either needs from the configuration,
/// then makes the one call that plans and commits.
///
/// `update`'s pre-refresh step lives here, since it decides what `open_catalog_repos` below reads. Only
/// this path installs the signal handler ahead of the confirmation prompt. It threads the same
/// `Cancel` into `InstallOptions::pre_cancel`, so the refresh and the transaction that follows
/// share one registration.
fn sync(
    cli: &Cli,
    config: &ConfigCache,
    args: SyncArgs<'_>,
    out: &mut impl io::Write,
) -> Result<ExitCode, Error> {
    let parsed = require_pacman_config(cli, config)?;
    let settings = transaction_settings(cli, parsed, args.root, args.hookdir);
    let local = open_local_db(cli, config)?;
    let dbpath = resolve_dbpath(cli, config);
    let record = recording_into(settings.log_file.clone(), &dbpath, args.zone);
    // pacman's frontend logs the same two lines, in the same order and at the same points
    // (`Running '…'` at startup, `starting full system upgrade` for `-u`).
    cmd::txn::note_running(&record);
    if args.sysupgrade.is_some() {
        cmd::txn::note(&record, "starting full system upgrade");
    }
    let pre_cancel = if args.refresh {
        let (cancel, mode) = crate::signal::install_cancel_handler()?;
        let options = cmd::refresh::Options {
            force: args.force,
            files: false,
            freshness: cmd::freshness::policy(args.accept_older, args.max_age),
        };
        let code =
            cmd::refresh::refresh(parsed, &dbpath, &[], options, &cancel, args.zone, &record);
        if code != ExitCode::SUCCESS {
            return Ok(code);
        }
        Some(crate::signal::Handoff { cancel, mode })
    } else {
        None
    };
    let piko_txn::session::RepositorySet { opened, unopened, .. } =
        open_catalog_repos(cli, config)?;
    // The refresh above already reported each database's age, after asking other mirrors. With
    // `--norefresh`, the plan rests on whatever is on disk, and only an age can be reported.
    if !args.refresh && args.sysupgrade.is_some() {
        cmd::freshness::report_stale_repos(
            opened.iter().map(|(_, db)| db),
            args.max_age,
            args.zone,
        );
    }
    let ignores = IgnoreList::new(&settings.ignore_pkg, &settings.ignore_group);
    let registered: Vec<_> = parsed.registered_repositories().cloned().collect();
    let repos: Vec<_> = opened.iter().map(|(usage, db)| (*usage, db)).collect();
    Ok(cmd::txn::install(
        args.root,
        &dbpath,
        piko_txn::session::Catalog {
            local: &local,
            repos: &repos,
            unopened: &unopened,
            ignores: &ignores,
            configs: &registered,
        },
        args.targets,
        settings,
        cmd::txn::InstallOptions {
            reasons: args.reasons,
            needed: args.needed,
            overwrite: args.overwrite.to_vec(),
            allow_broken_links: args.allow_broken_links,
            side_effects: cmd::txn::SideEffects {
                scriptlets: !args.noscriptlet,
                recording: record,
                report: report_command(cli),
            },
            noconfirm: args.noconfirm,
            sysupgrade: args.sysupgrade,
            download_only: args.download_only,
            pre_cancel,
        },
        out,
    ))
}
