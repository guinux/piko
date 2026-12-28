//! Turning command line arguments into opened databases.
//!
//! Everything a subcommand needs before it can print anything. Which `pacman.conf` applies, which
//! database path it names, and how to open a local or repository database. Databases open with the
//! options the global flags requested. Each scan diagnostic is printed exactly once.

use std::path::{Path, PathBuf};

use piko_db::{
    config::DEFAULT_DB_PATH, config::DEFAULT_GPG_DIR, config::DEFAULT_LOG_FILE,
    config::DEFAULT_ROOT_DIR, config::DbUsage, config::PacmanConfig, local::LocalDatabase,
    local::OpenOptions, repo::ArchiveCheck, repo::RepoDatabase, repo::RepoName,
    repo::RepoOpenOptions,
};
use piko_txn::session::{RepositorySet, UpdateCheck};

use crate::cli::Cli;
use crate::error::Error;

/// The local database lives in this subdirectory of the database path.
const LOCAL_DB_DIR: &str = "local";

/// Repository (sync) databases live in this subdirectory of the database path.
const SYNC_DB_DIR: &str = "sync";

/// The parsed `pacman.conf`, read at most once per run.
///
/// Several subcommands need two things from the same file: the database path and the repository
/// list. The database path comes from `DBPath` unless `--dbpath` overrides it. Parsing on first
/// use and caching here keeps that to one read. Parsing per call site would re-read the file and
/// every file it `Include`s, and would print each parse diagnostic once per call.
///
/// `Err` is cached too, for the same reason [`piko_db::Lazy`] caches one. A config that could
/// not be read will not read differently a moment later, and each fallback warning belongs on
/// screen once, however many steps resolve the same path.
#[derive(Debug, Default)]
pub struct ConfigCache {
    parsed: std::cell::OnceCell<Result<PacmanConfig, String>>,
    /// The fallback paths already warned about.
    warned: std::cell::RefCell<std::collections::BTreeSet<PathBuf>>,
}

impl ConfigCache {
    /// The parsed config, parsing it on first access.
    ///
    /// The error is a rendered `String` rather than a `piko_db::Error` because it is only
    /// ever displayed, and `Error` is not `Clone`.
    fn get(&self, cli: &Cli) -> Result<&PacmanConfig, &str> {
        self.parsed
            .get_or_init(|| {
                PacmanConfig::open(&cli.config)
                    .inspect(|config| warn_all(&config.diagnostic_messages()))
                    .map_err(|error| crate::output::describe(&error))
            })
            .as_ref()
            .map_err(String::as_str)
    }

    /// Warns that `fallback` is used because the config could not be read, for `reason`. A
    /// fallback already warned about says nothing.
    fn warn_fallback(&self, cli: &Cli, reason: &str, fallback: &Path) {
        if !self.warned.borrow_mut().insert(fallback.to_path_buf()) {
            return;
        }
        crate::output::warn(crate::i18n::tr!(
            "context-config-fallback",
            config = cli.config.display().to_string(),
            reason = reason,
            fallback = fallback.display().to_string()
        ));
    }
}

/// The `CacheDir` list, by [`piko_txn::session::cache_dirs`]'s rule: every `--cachedir` first,
/// then the parsed config's, else pacman's default.
///
/// A configuration that cannot be read lists no directory, and the default applies. So
/// `piko plan` and `piko merge` still find a cached package without one.
///
/// The order carries the behavior. `piko install --root /mnt --cachedir /mnt/var/cache/pacman/pkg`
/// writes into the new root and still reads the host cache, which is what pacman does.
pub fn cache_dirs(config: &ConfigCache, cli: &Cli) -> Vec<PathBuf> {
    let configured = config.get(cli).map(|parsed| parsed.options.cache_dirs.as_slice());
    piko_txn::session::cache_dirs(&cli.cache_dir, configured.unwrap_or_default())
}

/// What `pacman.conf` decides about a transaction into `root`, with this command line applied.
///
/// [`piko_txn::session::Settings::from_config`] reads the configuration, and applies
/// `--cachedir`, `--hookdir`, `--logfile` and `--root` by pacman's rules. A transaction runs only
/// with a readable configuration, so there is no fallback here.
pub fn transaction_settings(
    cli: &Cli,
    parsed: &PacmanConfig,
    root: &Path,
    hookdir: &[PathBuf],
) -> piko_txn::session::Settings {
    let overrides = piko_txn::session::Overrides {
        root_named: cli.root().is_some(),
        cache_dirs: cli.cache_dir.clone(),
        hook_dirs: hookdir.to_vec(),
        log_file: cli.log_file.clone(),
    };
    piko_txn::session::Settings::from_config(parsed, root, overrides)
}

/// The keyring and the `SigLevel` directives, when the configuration can be read.
///
/// For a command whose signature check guards something optional rather than the command
/// itself: `piko merge` checks a three-way base with it, and without a configuration offers no
/// base rather than an unchecked one.
pub fn signing_if_readable(cli: &Cli, config: &ConfigCache) -> Option<piko_txn::session::Signing> {
    config.get(cli).ok().map(piko_txn::session::Signing::from_config)
}

/// The `NoExtract` and `NoUpgrade` patterns from the parsed `pacman.conf`.
///
/// Empty when the config cannot be read, which treats no path specially. That is the unsafe
/// direction for `NoUpgrade`, because a config file the user protected would be overwritten. It is
/// the same fallback every other directive here uses. And a config piko cannot read has already
/// produced a warning from [`resolve_dbpath`].
pub fn path_patterns(cli: &Cli, config: &ConfigCache) -> piko_txn::Patterns {
    let Ok(parsed) = config.get(cli) else {
        return piko_txn::Patterns::default();
    };
    piko_txn::Patterns {
        no_extract: piko_db::resolve::PatternList::new(parsed.options.no_extract.clone()),
        no_upgrade: piko_db::resolve::PatternList::new(parsed.options.no_upgrade.clone()),
    }
}

/// Resolves `IgnorePkg` and `IgnoreGroup`, as the two lists
/// [`piko_db::resolve::IgnoreList::new`] pairs.
///
/// Empty when the config cannot be read. A config piko cannot read has already warned through
/// [`resolve_dbpath`]. And two empty lists ignore nothing, which is what an absent `IgnorePkg`
/// directive means anyway.
pub fn ignore_lists(cli: &Cli, config: &ConfigCache) -> (Vec<String>, Vec<String>) {
    config
        .get(cli)
        .map(|parsed| (parsed.options.ignore_pkg.clone(), parsed.options.ignore_group.clone()))
        .unwrap_or_default()
}

/// Resolves the effective installation root: `RootDir` from the parsed pacman.conf, else the
/// hardcoded default with a warning if that cannot be read.
pub fn resolve_root_dir(cli: &Cli, config: &ConfigCache) -> PathBuf {
    configured_path(None, cli, config, |options| &options.root_dir, DEFAULT_ROOT_DIR)
}

/// Resolves the effective database root. `--dbpath` if given, else `DBPath` from the parsed
/// pacman.conf, else the default: inside `--root` when the command line gave one, else the
/// hardcoded one. A configuration that cannot be read takes the default, with a warning.
/// `--config` names the file, and defaults to `/etc/pacman.conf`.
///
/// The `--root` step is pacman's `setdefaults` (`conf.c`): a root the command line names moves
/// the default database with it. Without that step, a transaction into `--root /mnt` plans
/// against the database of the running system and records its packages there.
pub fn resolve_dbpath(cli: &Cli, config: &ConfigCache) -> PathBuf {
    let Some(root) = cli.root().filter(|_| cli.dbpath.is_none()) else {
        return configured_path(
            cli.dbpath.as_deref(),
            cli,
            config,
            |options| &options.db_path,
            DEFAULT_DB_PATH,
        );
    };
    rooted_path(
        root,
        cli,
        config,
        piko_db::config::Options::db_path_in,
        piko_db::config::default_db_path_in,
    )
}

/// Whether the command line placed the database: `--dbpath` named it, or `--root` did and no
/// `DBPath` directive overrides that root.
///
/// The privilege check reads this. A database path that comes from pacman.conf or from the
/// hardcoded default is the system's.
pub fn dbpath_is_named(cli: &Cli, config: &ConfigCache) -> bool {
    cli.dbpath.is_some()
        || (cli.root().is_some()
            && !config.get(cli).is_ok_and(|parsed| parsed.options.sets_db_path()))
}

/// Resolves the keyring `piko key` administers, in three steps. `--gpgdir` if given, else
/// `GPGDir` from the parsed pacman.conf, else the hardcoded default with a warning.
///
/// The same three-step resolution [`resolve_dbpath`] uses. A transaction reads `GPGDir` through
/// [`piko_txn::session::Signing::from_config`], from a configuration it requires. An
/// administration command can run without one, so it says here which keyring it changes.
pub fn resolve_gpg_dir(gpgdir: Option<&Path>, cli: &Cli, config: &ConfigCache) -> PathBuf {
    configured_path(gpgdir, cli, config, |options| &options.gpg_dir, DEFAULT_GPG_DIR)
}

/// Resolves the effective transaction log, in three steps. `--logfile` if given, else `LogFile`
/// from the parsed pacman.conf, else the hardcoded default with a warning.
///
/// The same resolution [`resolve_dbpath`] uses, `--root` step included, and for the same reason.
/// A transaction should still be recorded when the config is unreadable, rather than silently
/// recorded nowhere.
pub fn resolve_log_file(cli: &Cli, config: &ConfigCache) -> PathBuf {
    let flag = cli.log_file.as_deref();
    let Some(root) = cli.root().filter(|_| flag.is_none()) else {
        return configured_path(flag, cli, config, |options| &options.log_file, DEFAULT_LOG_FILE);
    };
    rooted_path(
        root,
        cli,
        config,
        piko_db::config::Options::log_file_in,
        piko_db::config::default_log_file_in,
    )
}

/// The resolution of a path whose default follows `--root`: the directive when the parsed
/// pacman.conf holds one, else the default inside `root`, with a warning when the
/// configuration cannot be read.
fn rooted_path(
    root: &Path,
    cli: &Cli,
    config: &ConfigCache,
    configured: impl FnOnce(&piko_db::config::Options, &Path) -> PathBuf,
    default: impl FnOnce(&Path) -> PathBuf,
) -> PathBuf {
    match config.get(cli) {
        Ok(parsed) => configured(&parsed.options, root),
        Err(error) => {
            let path = default(root);
            config.warn_fallback(cli, error, &path);
            path
        }
    }
}

/// The three-step resolution the `resolve_*` functions share: `flag` if given, else the
/// directive `field` reads from the parsed pacman.conf, else `default` with a warning.
fn configured_path(
    flag: Option<&Path>,
    cli: &Cli,
    config: &ConfigCache,
    field: impl FnOnce(&piko_db::config::Options) -> &PathBuf,
    default: &str,
) -> PathBuf {
    if let Some(path) = flag {
        return path.to_path_buf();
    }
    match config.get(cli) {
        Ok(parsed) => field(&parsed.options).clone(),
        Err(error) => {
            let path = PathBuf::from(default);
            config.warn_fallback(cli, error, &path);
            path
        }
    }
}

/// The `HookDir` list of the parsed pacman.conf, without the system's own directory.
///
/// Empty when the configuration cannot be read: `piko report` then names the hooks of the system
/// directory alone, and [`resolve_dbpath`] has said that the configuration was not used.
pub fn configured_hook_dirs<'a>(cli: &Cli, config: &'a ConfigCache) -> &'a [PathBuf] {
    config.get(cli).map_or(&[], |parsed| &parsed.options.hook_dirs)
}

/// Builds the transaction record for this invocation. That is the shared `LogFile` and the history
/// store beside `dbpath`, stamped with the command line that asked for it.
///
/// `zone` is the time zone read at the top of `main`.
pub fn recording(
    cli: &Cli,
    config: &ConfigCache,
    dbpath: &Path,
    zone: piko_txn::history::LocalZone,
) -> piko_txn::history::Recording {
    recording_into(resolve_log_file(cli, config), dbpath, zone)
}

/// [`recording`], into `log_file`: a transaction's [`piko_txn::session::Settings::log_file`].
pub fn recording_into(
    log_file: PathBuf,
    dbpath: &Path,
    zone: piko_txn::history::LocalZone,
) -> piko_txn::history::Recording {
    piko_txn::history::Recording::new(dbpath, Some(log_file), zone).command(self::command_line())
}

/// This invocation's command line, as one line.
///
/// pacman's frontend records the same thing, reassembled the same way. An argument holding
/// whitespace is quoted, so the line can be read back as the command it was. That matters for a
/// package file path, the one argument that routinely contains a space.
fn command_line() -> String {
    self::render_command_line(
        std::env::args_os().map(|argument| argument.to_string_lossy().into_owned()),
    )
}

/// [`command_line`], over `arguments`.
///
/// The user information of a URL is taken out of each argument, by
/// [`piko_net::without_credentials`]. A package URL can carry a password, and `LogFile` is a
/// file every user can read.
fn render_command_line(arguments: impl Iterator<Item = String>) -> String {
    arguments
        .map(|argument| {
            let text = piko_net::without_credentials(&argument).into_owned();
            if text.contains(char::is_whitespace) { format!("'{text}'") } else { text }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Opens the local database with the options `cli` requested, printing scan diagnostics.
///
/// Diagnostics are warnings. The database opened, and the packages it did find are usable. The
/// caller decides what to do about the rest.
///
/// # Errors
///
/// Whatever [`LocalDatabase::open_with`] refuses on. That is an unreadable or missing
/// `<dbpath>/local`, a schema version this build does not understand, or a limit tripped while
/// scanning.
pub fn open_local_db(cli: &Cli, config: &ConfigCache) -> Result<LocalDatabase, piko_db::Error> {
    let root = resolve_dbpath(cli, config).join(LOCAL_DB_DIR);

    let db = LocalDatabase::open_with(&root, OpenOptions::new())?;
    warn_all(&db.diagnostic_messages());
    Ok(db)
}

fn print_repo_diagnostics(db: &RepoDatabase) {
    warn_all(&db.diagnostic_messages());
}

/// Warns about each of `messages`, one line each: what a read went past.
fn warn_all(messages: &[piko_i18n::Message]) {
    for message in messages {
        crate::output::warn(crate::i18n::render(message));
    }
}

/// Opens a repository database archive, printing scan diagnostics.
///
/// # Errors
///
/// Whatever [`RepoDatabase::open_with`] refuses on. An unreadable archive, or one that is not a
/// regular file. A member that does not parse. A limit tripped while walking it.
pub fn open_repo_db(path: &Path) -> Result<RepoDatabase, piko_db::Error> {
    let db = RepoDatabase::open_with(path, RepoOpenOptions::new())?;
    print_repo_diagnostics(&db);
    Ok(db)
}

/// Parses the repository name given to `--repo`.
///
/// Returns the failure rather than printing it. The caller then propagates it with `?`, like every
/// other failure in the dispatch. [`crate::output::report`] renders it at the top.
///
/// # Errors
///
/// [`Error::InvalidRepoName`] if `repo` is not a name `RepoName` accepts.
pub fn parse_repo_arg(repo: &str) -> Result<RepoName, Error> {
    RepoName::parse(repo).map_err(|_| Error::InvalidRepoName { name: repo.to_owned() })
}

/// Opens the repository a `--repo` argument names, from the resolved database path: the
/// [`parse_repo_arg`] and [`open_repo_by_name`] pair every `--repo` option uses.
///
/// # Errors
///
/// As [`parse_repo_arg`] and [`open_repo_by_name`].
pub fn open_named_repo(cli: &Cli, config: &ConfigCache, name: &str) -> Result<RepoDatabase, Error> {
    let repo = parse_repo_arg(name)?;
    open_repo_by_name(&resolve_dbpath(cli, config), &repo, cli, config)
}

/// Opens `<dbpath>/sync/<repo>.db` (preferring `.db` over `.files`), printing scan diagnostics.
///
/// This is the config-driven counterpart to [`open_repo_db`], used to resolve a repository
/// configured in pacman.conf rather than an explicit archive path.
///
/// Each archive's signature is checked against the repository's effective `SigLevel` before any
/// of it is read: the archive opened, and a sibling `<repo>.files` when its file lists are first
/// asked for. So no caller can use an unverified one. See [`piko_sig::database_check`].
///
/// # Errors
///
/// Whatever opening the archive refuses on, as [`open_repo_db`], or a signature the
/// repository's effective `SigLevel` does not accept.
pub fn open_repo_by_name(
    dbpath: &Path,
    repo: &RepoName,
    cli: &Cli,
    config: &ConfigCache,
) -> Result<RepoDatabase, Error> {
    let mut options = RepoOpenOptions::new();
    if let Some(check) = archive_check(repo, config, cli) {
        options = options.check(check);
    }
    let db = RepoDatabase::open_repo_with(dbpath.join(SYNC_DB_DIR), repo, options)
        .map_err(repository_error)?;
    print_repo_diagnostics(&db);
    Ok(db)
}

/// The check of a repository archive against the `SigLevel` configured for that repository:
/// [`piko_sig::database_check`], which holds the rule and its reasons.
///
/// The fallback is the CLI's own: no readable configuration means no configured `SigLevel` to
/// enforce, and no check. Every other setting a read-only command takes falls back the same
/// way. A transaction refuses to run without a readable configuration before it opens a
/// repository (see [`require_pacman_config`]), so this fallback never decides what is installed.
fn archive_check(repo: &RepoName, config: &ConfigCache, cli: &Cli) -> Option<ArchiveCheck> {
    let parsed = config.get(cli).ok()?;
    Some(piko_sig::database_check(&parsed.options.gpg_dir, parsed.database_sig_level(repo)))
}

/// Turns a failure to open a repository into this crate's error, with a refused signature as
/// [`Error::DatabaseRefused`].
///
/// The refusal crosses `piko_db` boxed, as the source of `piko_db::Error::ArchiveRefused`.
/// Unboxed, the caller sees the verdict and not a wrapper around it.
fn repository_error(error: piko_db::Error) -> Error {
    match error {
        piko_db::Error::ArchiveRefused { source } => {
            match source.downcast::<piko_sig::DatabaseRefusal>() {
                Ok(refusal) => Error::DatabaseRefused(*refusal),
                Err(source) => Error::Db(piko_db::Error::ArchiveRefused { source }),
            }
        }
        other => Error::Db(other),
    }
}

/// Opens every repository configured in `pacman.conf`, in file (priority) order, each with its
/// `Usage`.
///
/// For a caller that wants every repository's own results. A lookup that stops at the first match
/// wants [`open_repos_for_packages`] instead, which opens no more repositories than it needs.
///
/// A repository that fails to open is warned about and skipped. So this fails only when there is no
/// configuration to read at all. A transaction, or its preview, wants [`open_catalog_repos`].
///
/// # Errors
///
/// [`ConfigUnavailable`] if `pacman.conf` could not be read.
pub fn open_all_repos(
    cli: &Cli,
    config: &ConfigCache,
) -> Result<Vec<(DbUsage, RepoDatabase)>, ConfigUnavailable> {
    let RepositorySet { opened, unopened, .. } = open_catalog_repos(cli, config)?;
    for repository in unopened {
        warn_skipped(&repository.name, repository.error);
    }
    Ok(opened)
}

/// Opens every repository configured in `pacman.conf`, as [`open_all_repos`]. It returns those that
/// failed to open and prints nothing about them: `piko_txn::session::prepare_install` decides
/// whether the transaction can do without them.
///
/// # Errors
///
/// [`ConfigUnavailable`] if `pacman.conf` could not be read.
pub fn open_catalog_repos(
    cli: &Cli,
    config: &ConfigCache,
) -> Result<RepositorySet, ConfigUnavailable> {
    let parsed = require_pacman_config(cli, config)?;
    let dbpath = resolve_dbpath(cli, config);
    let openings = piko_txn::session::open_repositories(parsed, &dbpath);
    let repos = RepositorySet::new(openings);
    for (_, db) in &repos.opened {
        print_repo_diagnostics(db);
    }
    Ok(repos)
}

/// Warns that `repo` is left out, because its database could not be opened.
fn warn_skipped(repo: &RepoName, error: piko_db::Error) {
    crate::output::warn(crate::i18n::tr!(
        "context-repository-skipped",
        name = repo.to_string(),
        reason = crate::output::describe(&repository_error(error))
    ));
}

/// The newest database of each configured repository, for `check-updates`.
#[derive(Debug)]
pub struct NewestRepos {
    /// The databases, in file (priority) order.
    pub databases: Vec<RepoDatabase>,
    /// The repositories whose database here is the user's copy, not the system's.
    pub copies: Vec<String>,
}

/// Opens every repository configured in `pacman.conf`, in file (priority) order, each with its
/// copy of `check` when that one is newer than the system's database.
///
/// A repository with neither is warned about and skipped, as in [`open_all_repos`]. `Usage` is
/// left out: `pacman -Qu` does not gate on it.
///
/// # Errors
///
/// [`ConfigUnavailable`] if `pacman.conf` could not be read.
pub fn open_newest_repos(
    cli: &Cli,
    config: &ConfigCache,
    check: Option<&UpdateCheck>,
) -> Result<NewestRepos, ConfigUnavailable> {
    let Some(check) = check else {
        let databases = open_all_repos(cli, config)?.into_iter().map(|(_, db)| db).collect();
        return Ok(NewestRepos { databases, copies: Vec::new() });
    };
    let parsed = require_pacman_config(cli, config)?;
    let mut newest = NewestRepos { databases: Vec::new(), copies: Vec::new() };
    for (opening, copy) in check.open_repositories(parsed, &resolve_dbpath(cli, config)) {
        let database = match (copy, opening.database) {
            (Some(copy), _) => {
                newest.copies.push(opening.name.to_string());
                copy
            }
            (None, Ok(database)) => database,
            (None, Err(error)) => {
                warn_skipped(&opening.name, error);
                continue;
            }
        };
        print_repo_diagnostics(&database);
        newest.databases.push(database);
    }
    Ok(newest)
}

/// Opens repositories configured in `pacman.conf` one at a time, in file (priority) order. It stops
/// as soon as every name in `packages` has been found in one of the repositories opened so far. So a
/// request that `core` alone already satisfies never forces `extra` open at all.
///
/// [`open_all_repos`] is the wrong tool for a literal name lookup, and `info`'s default form
/// (no `--installed`, no `--repo`) is one. It opens every configured repository up front, and
/// fully parses each `desc`, wherever the package turns up. Measured at eleven seconds against
/// this machine's real `extra` alone, for a single name. A literal name lookup can instead stop
/// the moment it is satisfied. piko-db's own `.files` archive walk does the same thing one
/// layer down. It stops decompressing once every wanted name has been seen.
///
/// Returns every repository actually opened, not just the ones that matched. The caller still looks
/// each name up itself, because `cmd::files`' batching needs to know which repository each match
/// came from. This only limits how many repositories get opened in the first place.
///
/// A repository that fails to open is warned about and skipped, as in [`open_all_repos`].
///
/// # Errors
///
/// [`ConfigUnavailable`] if `pacman.conf` could not be read and `packages` is not empty.
pub fn open_repos_for_packages(
    cli: &Cli,
    config: &ConfigCache,
    packages: &[String],
) -> Result<Vec<RepoDatabase>, ConfigUnavailable> {
    // Nothing to look for opens nothing, and so needs no configuration. `piko info` and
    // `piko files` pass the names the local database does not hold.
    if packages.is_empty() {
        return Ok(Vec::new());
    }
    let parsed = require_pacman_config(cli, config)?;
    let dbpath = resolve_dbpath(cli, config);

    let mut remaining: std::collections::HashSet<&str> =
        packages.iter().map(String::as_str).collect();
    let mut opened = Vec::new();
    for repo in parsed.registered_repositories() {
        if remaining.is_empty() {
            break;
        }
        match open_repo_by_name(&dbpath, &repo.name, cli, config) {
            Ok(db) => {
                remaining.retain(|name| db.get_str(name).is_none());
                opened.push(db);
            }
            Err(error) => {
                crate::output::warn(crate::i18n::tr!(
                    "context-repository-skipped",
                    name = repo.name.to_string(),
                    reason = crate::output::describe(&error)
                ));
            }
        }
    }
    Ok(opened)
}

/// The parsed pacman.conf, or a failure the caller reports as its own error.
///
/// For a subcommand that has no default to fall back to, unlike [`resolve_dbpath`].
///
/// # Errors
///
/// [`ConfigUnavailable`] naming the path tried and why it failed.
pub fn require_pacman_config<'a>(
    cli: &Cli,
    config: &'a ConfigCache,
) -> Result<&'a PacmanConfig, ConfigUnavailable> {
    config.get(cli).map_err(|error| ConfigUnavailable {
        path: cli.config.display().to_string(),
        reason: error.to_owned(),
    })
}

/// A `pacman.conf` that could not be read, for a subcommand that cannot proceed without one.
#[derive(Debug)]
pub struct ConfigUnavailable {
    path: String,
    reason: String,
}

impl std::fmt::Display for ConfigUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = crate::i18n::tr!(
            "context-config-unavailable",
            path = self.path.as_str(),
            reason = self.reason.as_str()
        );
        f.write_str(&text)
    }
}

impl std::error::Error for ConfigUnavailable {}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use clap::Parser as _;

    use super::*;

    /// Parses `args` as a `piko` command line, with `conf` as a subcommand that needs no
    /// database.
    fn cli(args: &[&str]) -> Cli {
        let mut argv = vec!["piko"];
        argv.extend_from_slice(args);
        argv.push("conf");
        Cli::parse_from(argv)
    }

    /// Creates the directory `name` under `dir`, and returns its resolved path as a string: the
    /// value `--cachedir` gives after `realpath`.
    fn directory(dir: &Path, name: &str) -> String {
        let path = dir.join(name);
        std::fs::create_dir(&path).unwrap();
        std::fs::canonicalize(path).unwrap().display().to_string()
    }

    /// Writes `text` as a `pacman.conf` under `dir`, and returns its path as a string.
    fn write_conf(dir: &Path, text: &str) -> String {
        let path = dir.join("pacman.conf");
        std::fs::write(&path, text).unwrap();
        path.display().to_string()
    }

    /// Measured against `pacman -Sc`: two `--cachedir` flags over a config naming one
    /// directory report all three, command line first.
    #[test]
    fn cachedir_comes_before_the_configured_list_rather_than_replacing_it() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (directory(dir.path(), "a"), directory(dir.path(), "b"));
        let path = write_conf(dir.path(), "[options]\nCacheDir = /from/config/\n");
        let cli = cli(&["--config", &path, "--cachedir", &a, "--cachedir", &b]);

        let dirs = cache_dirs(&ConfigCache::default(), &cli);

        assert_eq!(dirs, vec![PathBuf::from(a), PathBuf::from(b), PathBuf::from("/from/config/")]);
    }

    #[test]
    fn without_cachedir_the_configured_list_applies() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_conf(dir.path(), "[options]\nCacheDir = /from/config/\n");
        let cli = cli(&["--config", &path]);

        let dirs = cache_dirs(&ConfigCache::default(), &cli);

        assert_eq!(dirs, vec![PathBuf::from("/from/config/")]);
    }

    /// A command with no `--root` installs into the configured `RootDir`, as `piko check` reads
    /// it, never into `/` by default.
    #[test]
    fn without_root_the_configured_root_dir_applies() {
        let dir = tempfile::tempdir().unwrap();
        let root = directory(dir.path(), "root");
        let path = write_conf(dir.path(), &format!("[options]\nRootDir = {root}\n"));
        let cli = cli(&["--config", &path]);

        assert_eq!(resolve_root_dir(&cli, &ConfigCache::default()), PathBuf::from(root));
    }

    /// A root the command line names moves the default database and log with it. A directive or
    /// a flag still wins.
    #[test]
    fn a_named_root_moves_the_default_dbpath_and_log_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = directory(dir.path(), "root");
        let db = directory(dir.path(), "db");
        let plain = write_conf(dir.path(), "[options]\n");
        let remove = |args: &[&str]| {
            let mut argv = vec!["piko"];
            argv.extend_from_slice(args);
            argv.extend_from_slice(&["remove", "--root", &root, "foo"]);
            Cli::parse_from(argv)
        };

        let cli = remove(&["--config", &plain]);
        let cache = ConfigCache::default();
        assert_eq!(resolve_dbpath(&cli, &cache), Path::new(&root).join("var/lib/pacman/"));
        assert_eq!(resolve_log_file(&cli, &cache), Path::new(&root).join("var/log/pacman.log"));
        assert!(dbpath_is_named(&cli, &cache));

        let cli = remove(&["--config", &plain, "--dbpath", &db]);
        assert_eq!(resolve_dbpath(&cli, &ConfigCache::default()), PathBuf::from(&db));

        let set = dir.path().join("set.conf");
        std::fs::write(&set, format!("[options]\nDBPath = {db}\n")).unwrap();
        let cli = remove(&["--config", &set.display().to_string()]);
        let cache = ConfigCache::default();
        assert_eq!(resolve_dbpath(&cli, &cache), PathBuf::from(&db));
        assert!(!dbpath_is_named(&cli, &cache));
    }

    /// The recorded command line names a package URL without its password.
    #[test]
    fn a_recorded_command_line_holds_no_url_password() {
        let arguments =
            ["piko", "install", "https://user:s3cret@host.example/a-1-1-any.pkg.tar.zst", "a b"];
        assert_eq!(
            render_command_line(arguments.iter().map(|argument| (*argument).to_owned())),
            "piko install https://host.example/a-1-1-any.pkg.tar.zst 'a b'"
        );
    }

    /// The flag must not need a readable config. A caller installing into a new root names both
    /// `--config` and `--cachedir`. An unreadable config must not turn that into the host cache
    /// directory alone.
    #[test]
    fn cachedir_applies_even_when_the_config_cannot_be_read() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("absent.conf");
        let a = directory(dir.path(), "a");
        let cli = cli(&["--config", &missing.display().to_string(), "--cachedir", &a]);

        let dirs = cache_dirs(&ConfigCache::default(), &cli);

        assert_eq!(dirs, vec![PathBuf::from(a)]);
    }
}
