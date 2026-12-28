//! Fetching one repository database and installing it only if it verifies.

use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use alpm_types::PackageFileName;
use piko_db::repo::freshness::{self as dating, Publication, Staleness};
use piko_db_write::{AtomicFile, DbLock, ResumableFile};
use piko_i18n::Localize as _;
use piko_sig::{Checked, Keyring, Policy, Verdict};

use crate::{
    cancel::Cancel,
    concurrency::Concurrency,
    error::{Error, IoAction, Result, Uncheckable, attempt_reason, without_credentials},
    freshness::{Baseline, FreshnessNote, FreshnessPolicy, Refreshed},
    health::{self, Health},
    pool,
    progress::{Event, Kind},
    sandbox::{Failure, Sandbox, Timeouts},
    transport::{Response, Transport},
};

/// What a refresh did to one repository.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Outcome {
    /// A new database was downloaded, verified and installed.
    Updated,
    /// The server said the local copy is current, so nothing was downloaded.
    ///
    /// This comes from a `304` answer to a conditional request, not from comparing contents.
    /// Reaching it depends on the download having been stamped with the server's
    /// `Last-Modified`. The next request then offers back the exact value the server issued.
    ///
    /// A `200` whose `Last-Modified` equals the local file's time counts too, and its body is
    /// not read. libcurl makes the same judgement for pacman. Some mirrors answer `304` only to
    /// an exact match, and answer `200` otherwise.
    UpToDate,
    /// No server offered a database at least as new as the installed one, so it was kept.
    ///
    /// Not an error: the system keeps the best database any server had. The
    /// [`Refreshed::notes`] say which servers were passed over or failed, and why.
    Kept,
}

/// Bounds and behaviour for downloading.
///
/// A mirror is an untrusted party until its signature is checked. So every number here exists to
/// stop one from deciding how long piko waits, or how much disk it uses.
///
/// No number bounds how long a whole transfer takes. A large package on a slow link takes as
/// long as it takes. [`Limits::timeout`] and [`Limits::stall_timeout`] bound each wait instead.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Largest database that will be accepted.
    ///
    /// Enforced against bytes actually received, not against `Content-Length`. The header is
    /// the mirror's claim, not a fact.
    pub max_bytes: u64,
    /// Largest package archive that will be accepted, enforced against bytes actually received.
    ///
    /// The default, 8 GB, clears the largest known Arch package, `texlive-doc` at roughly 3.3 GB.
    pub max_package_bytes: u64,
    /// How long a server may take to begin its response, once the request is sent.
    pub timeout: Duration,
    /// How long a transfer may receive nothing before it is given up.
    ///
    /// The bound restarts each time bytes arrive, so it refuses a transfer that stopped, and
    /// never one that is slow. libalpm gives up a transfer below 1 byte per second for 10
    /// seconds (`dload.c`, `CURLOPT_LOW_SPEED_TIME`).
    ///
    /// `None` is no bound, which is what `DisableDownloadTimeout` asks libalpm for.
    pub stall_timeout: Option<Duration>,
    /// How many further servers are asked for a newer database when the one in place is older
    /// than the age limit.
    ///
    /// Each is a conditional request, so a server with nothing newer costs one exchange of
    /// headers. The bound stops a long mirror list from turning one stale repository into
    /// dozens of downloads.
    pub freshness_probes: usize,
    /// Bounds for dating a downloaded archive, which decompresses all of it.
    pub archive: piko_db::Limits,
}

impl Default for Limits {
    fn default() -> Self {
        // `extra.files` is ~50 MB on a current Arch mirror. 128 MiB is libalpm's own bound for
        // a database (`be_sync.c:213`): above any real database, and no looser than pacman.
        Self {
            max_bytes: 128 * 1024 * 1024,
            max_package_bytes: 8 * 1024 * 1024 * 1024,
            timeout: Duration::from_secs(60),
            stall_timeout: Some(Duration::from_secs(10)),
            freshness_probes: 3,
            archive: piko_db::Limits::default(),
        }
    }
}

/// What is being fetched, and how large it may legitimately be.
///
/// Bundled so `fetch`'s own parameter count stays under clippy's `too_many_arguments`. These
/// two always travel together, one per kind of file this module downloads.
#[derive(Clone, Copy)]
struct Target {
    kind: Kind,
    bound: Bound,
}

/// The most bytes a download may deliver, and where that number comes from.
#[derive(Clone, Copy, Debug)]
enum Bound {
    /// One of [`Limits`]' ceilings.
    Limit(u64),
    /// The size a repository database declares for the file, `%CSIZE%`.
    Declared(u64),
}

impl Bound {
    /// The bound for a package that declares `declared` bytes, under a ceiling of `limit`.
    ///
    /// A declared size is a claim, and only ever makes the bound tighter. A size above the
    /// ceiling leaves the ceiling in place.
    fn package(declared: Option<u64>, limit: u64) -> Self {
        match declared {
            Some(size) if size <= limit => Self::Declared(size),
            _ => Self::Limit(limit),
        }
    }

    const fn bytes(self) -> u64 {
        match self {
            Self::Limit(bytes) | Self::Declared(bytes) => bytes,
        }
    }

    /// Refuses `size`, the size a server gives to `name`, unless it is the one the repository
    /// declares. A size no server or no repository gives is accepted.
    ///
    /// The checksum refuses the same file, but only once the package is in the cache, where no
    /// other server is asked. A network that answers every request with its login page would then
    /// fail each run, whatever the next servers hold. The announced size can only rule a server
    /// out: what a body delivers is still counted against this bound.
    fn refuse_other_size(self, name: &str, size: Option<u64>) -> Result<()> {
        match (self, size) {
            (Self::Declared(declared), Some(size)) if size > declared => Err(self.exceeded(name)),
            (Self::Declared(declared), Some(size)) if size < declared => {
                Err(Error::SmallerThanDeclared { file: name.to_owned(), declared, received: size })
            }
            _ => Ok(()),
        }
    }

    /// The error for a download of `name` that went past this bound.
    fn exceeded(self, name: &str) -> Error {
        match self {
            Self::Limit(max) => Error::TooLarge { file: name.to_owned(), max },
            Self::Declared(declared) => {
                Error::LargerThanDeclared { file: name.to_owned(), declared }
            }
        }
    }
}

/// The cancellation flag and progress sink shared by everything a download call does.
#[derive(Clone, Copy)]
struct Controls<'a> {
    cancel: &'a Cancel,
    progress: &'a (dyn Fn(Event) + Sync),
}

/// Everything about one package download that stays the same from server to server.
#[derive(Clone, Copy)]
struct Package<'a> {
    name: &'a str,
    sig_destination: &'a Path,
    policy: Policy,
    bound: Bound,
}

/// What asking a server for a detached signature produced.
///
/// The three cases are kept apart because the caller must treat them differently. An `Option`
/// would conflate the first two. "The policy never asked" says nothing about whether the file is
/// signed. "The server has none" is positive evidence that it is not.
#[derive(Debug)]
enum Signature {
    /// The policy does not use a signature, so none was requested.
    NotRequested,
    /// The server has no signature for this file.
    ///
    /// This is the norm, not an error. Arch mirrors serve no `.db.sig` at all, which is why
    /// pacman ships `DatabaseOptional`.
    Absent,
    /// Downloaded into a temporary beside its destination.
    Downloaded(AtomicFile),
}

/// What the local copy of a database says about a download, before its body is read.
#[derive(Clone, Copy)]
struct LocalCopy<'a> {
    /// The `If-Modified-Since` value, or `None` for an unconditional request.
    since: Option<&'a str>,
    /// The local file's time, in seconds since the Unix epoch. `fetch` stamped it with the
    /// server's own `Last-Modified` when it downloaded the file.
    stamp: Option<u64>,
    /// Whether a `200` whose `Last-Modified` equals `stamp` means "not modified".
    equal_is_current: bool,
    /// Whether a `200` whose `Last-Modified` is older than `stamp` is passed over.
    older_is_behind: bool,
    /// The latest `Last-Modified` stamped onto the download, in seconds since the Unix epoch.
    ///
    /// The database's file time is the next refresh's `stamp`. Every file time must then be a
    /// date a server issued, because the next refresh passes over a server whose
    /// `Last-Modified` is older. A later one than this, a missing one, and one that does not
    /// parse all stamp the epoch instead, which [`local_stamp`] reads as no stamp at all. The
    /// time the file was written would pass over every server that published before it, and a
    /// date in the future every server until the clock reached it.
    latest_stamp: u64,
}

/// What a request produced.
enum Fetched {
    /// The server said the local copy is current, with a `304` or with an equal
    /// `Last-Modified`.
    NotModified,
    /// The server's `Last-Modified` is older than the local copy, so the body was not read.
    Behind {
        /// The `Last-Modified` it sent, in seconds since the Unix epoch.
        last_modified: u64,
    },
    /// The body, downloaded into a temporary beside its destination.
    Body(AtomicFile),
}

/// What one server contributed to a database refresh.
enum Step {
    /// A database from this server is now installed. It carries a note when the database is
    /// older than the one it replaced.
    Installed(Option<FreshnessNote>),
    /// The server says the installed database is current.
    Current,
    /// The server offered nothing at least as new as the installed database.
    PassedOver(FreshnessNote),
    /// The server could not supply a usable database, for this reason.
    Failed(String),
}

/// Everything about one database refresh that stays the same from server to server.
struct Attempt<'a> {
    name: &'a str,
    destination: &'a Path,
    sig_destination: &'a Path,
    keyring: Option<&'a Keyring>,
    policy: Policy,
    accept_older: bool,
    /// The latest `Last-Modified` stamped onto a download, and trusted on the installed file.
    latest_stamp: u64,
    controls: Controls<'a>,
}

/// The temporaries a refresh has downloaded, and where the signature belongs.
#[derive(Debug)]
struct Downloaded {
    database: AtomicFile,
    signature: Signature,
    /// Where a signature lands, and so where a stale one from a previous refresh is found.
    sig_destination: PathBuf,
}

/// How long a connection may take to establish, separately from [`Limits::timeout`].
///
/// In this process, cancellation is observable between requests and between 64 KiB chunks, never
/// inside a connect. So this is the longest a worker can ignore a Ctrl+C there. Bounding it
/// tightly keeps a cancellation prompt when one mirror in a batch has gone dark. A name lookup
/// gets the same bound. A sandboxed request is killed on a cancellation, inside a connect too.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Which of a repository's two archives a refresh asks for.
///
/// A repository serves both under the same `Server` list. The same `SigLevel` bits cover both.
/// So the kind decides the file name and nothing else. One code path serves either kind: the
/// conditional request, the detached signature, and the verify-then-rename install.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DatabaseKind {
    /// `<repo>.db`: the package metadata every command reads.
    Db,
    /// `<repo>.files`: the per-package file lists, pacman's `-Fy` target.
    Files,
}

impl DatabaseKind {
    /// The file a repository serves for this kind, e.g. `core.files`.
    #[must_use]
    pub fn file_name(self, repo: &str) -> String {
        match self {
            Self::Db => format!("{repo}.db"),
            Self::Files => format!("{repo}.files"),
        }
    }
}

/// One repository archive in a batch refresh.
#[derive(Clone, Copy, Debug)]
pub struct RepoRefresh<'a> {
    /// The repository's name — `core` for `core.db`.
    pub name: &'a str,
    /// Which of the repository's archives to fetch.
    pub kind: DatabaseKind,
    /// `Server`, tried in order from wherever this transfer's worker starts.
    pub servers: &'a [String],
    /// The repository's effective database policy.
    pub policy: Policy,
    /// How the refresh judges the age of what it downloads.
    pub freshness: FreshnessPolicy,
}

/// One package in a batch fetch.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct PackageFetch<'a> {
    /// The package file to download.
    pub file_name: &'a PackageFileName,
    /// The repository it belongs to, for naming it in an error.
    pub repo_name: &'a str,
    /// Every `CacheServer`, then every `Server`. The cache servers are tried first and in order.
    /// The others are tried in order from wherever this transfer's worker starts.
    pub servers: &'a [String],
    /// How many entries at the front of [`Self::servers`] are `CacheServer`s.
    ///
    /// Every worker of a batch asks them before any other server.
    ///
    /// A cache server's errors are not counted against its host, so it is never skipped. A
    /// cache that does not hold one file answers 404, and still holds the next one.
    pub cache_servers: usize,
    /// Whether a detached `.sig` is worth fetching alongside it.
    pub policy: Policy,
    /// `%CSIZE%`, the size the repository database declares for the file.
    ///
    /// It bounds the download, as libalpm bounds it (`sync.c:848`): a transfer that goes past
    /// it is refused while it arrives, with [`Error::LargerThanDeclared`], and nothing reaches
    /// the cache. Without it, a mirror could write [`Limits::max_package_bytes`] for every
    /// package in a batch before the checksum refused a single one, and a `CheckSpace` that
    /// weighed `%CSIZE%` would have weighed the wrong number. A declared size only makes the
    /// bound tighter: [`Limits::max_package_bytes`] still applies above it.
    ///
    /// A batch also downloads the largest packages first by it.
    ///
    /// `None` for a file no repository describes, such as a package URL named on the command
    /// line. [`Limits::max_package_bytes`] alone bounds it.
    pub size: Option<u64>,
    /// Whether the package is at its destination already, and only its `.sig` is wanted.
    ///
    /// The package is not requested, read or replaced. The caller decides that the file there can
    /// be used, and verifies it against the `.sig` afterwards, as it does any other.
    pub signature_only: bool,
}

impl<'a> RepoRefresh<'a> {
    /// The archive `kind` of the repository `name`, fetched from `servers` and checked against
    /// `policy` and `freshness`.
    #[must_use]
    pub const fn new(
        name: &'a str,
        kind: DatabaseKind,
        servers: &'a [String],
        policy: Policy,
        freshness: FreshnessPolicy,
    ) -> Self {
        Self { name, kind, servers, policy, freshness }
    }
}

impl<'a> PackageFetch<'a> {
    /// The package `file_name` of the repository `repo_name`, fetched from `servers` under
    /// `policy`. No server is a `CacheServer`, and no size is declared: set
    /// [`Self::cache_servers`] and [`Self::size`] when the repository gives them.
    #[must_use]
    pub const fn new(
        file_name: &'a PackageFileName,
        repo_name: &'a str,
        servers: &'a [String],
        policy: Policy,
    ) -> Self {
        Self {
            file_name,
            repo_name,
            servers,
            cache_servers: 0,
            policy,
            size: None,
            signature_only: false,
        }
    }

    /// The same fetch, with the first `count` entries of [`Self::servers`] as `CacheServer`s.
    #[must_use]
    pub const fn with_cache_servers(mut self, count: usize) -> Self {
        self.cache_servers = count;
        self
    }

    /// The same fetch, bounded by the size the repository declares.
    #[must_use]
    pub const fn with_size(mut self, size: Option<u64>) -> Self {
        self.size = size;
        self
    }

    /// The same fetch, for the `.sig` alone when `only` is true: see [`Self::signature_only`].
    #[must_use]
    pub const fn with_signature_only(mut self, only: bool) -> Self {
        self.signature_only = only;
        self
    }
}

/// How downloads run: how they are confined, and what bounds them.
///
/// A frontend builds it once from `pacman.conf` with [`DownloadSettings::from_options`], and
/// gives it to everything that downloads. So a database refresh, a package download and a
/// package named by its URL are confined and bounded the same way.
#[derive(Clone, Debug)]
pub struct DownloadSettings {
    /// How each request is confined.
    pub sandbox: Sandbox,
    /// The bounds of each transfer.
    pub limits: Limits,
}

impl DownloadSettings {
    /// The settings `pacman.conf` asks for.
    ///
    /// The sandbox is [`Sandbox::from_options`]. `DisableDownloadTimeout` removes
    /// [`Limits::stall_timeout`], so a transfer that receives nothing is never given up. The
    /// bounds on a name lookup, on a connection and on the start of the response stay: libalpm
    /// removes its connection timeout too, and piko keeps the waits that no slow link explains.
    #[must_use]
    pub fn from_options(options: &piko_db::config::Options) -> Self {
        let mut limits = Limits::default();
        if options.disable_download_timeout {
            limits.stall_timeout = None;
        }
        Self { sandbox: Sandbox::from_options(options), limits }
    }

    /// The default bounds, with every request made in this process.
    ///
    /// For a test, and for a caller that confines the whole process by other means.
    #[must_use]
    pub fn unconfined() -> Self {
        Self { sandbox: Sandbox::disabled(), limits: Limits::default() }
    }
}

impl Default for DownloadSettings {
    /// The default sandbox and the default bounds: what an empty `pacman.conf` asks for.
    fn default() -> Self {
        Self { sandbox: Sandbox::default(), limits: Limits::default() }
    }
}

/// The first name that appears twice, if any.
fn first_duplicate(names: impl Iterator<Item = String>) -> Option<String> {
    let mut seen = std::collections::HashSet::new();
    names.into_iter().find(|name| !seen.insert(name.clone()))
}

/// Downloads and installs repository databases.
///
/// [`Refresher::new`] reaches servers from this process. A program that downloads for a system
/// gives it the configured [`Sandbox`] with [`Refresher::with_sandbox`].
#[derive(Debug)]
pub struct Refresher {
    transport: Transport,
    limits: Limits,
    /// The hosts this refresher stops asking. See [`crate::health`].
    health: Health,
}

impl Default for Refresher {
    fn default() -> Self {
        Self::new(Limits::default())
    }
}

impl Refresher {
    /// Builds a refresher with the given bounds, which reaches servers from this process.
    #[must_use]
    pub fn new(limits: Limits) -> Self {
        Self {
            transport: Transport::direct(Self::timeouts(&limits)),
            limits,
            health: Health::default(),
        }
    }

    /// Builds a refresher from `settings`: its bounds, and its sandbox.
    #[must_use]
    pub fn from_settings(settings: DownloadSettings) -> Self {
        Self::new(settings.limits).with_sandbox(settings.sandbox)
    }

    /// Runs every request in a helper process confined by `sandbox`.
    ///
    /// A disabled sandbox keeps requests in this process. See [`Sandbox`](crate::Sandbox).
    #[must_use]
    pub fn with_sandbox(mut self, sandbox: Sandbox) -> Self {
        if sandbox.is_enabled() {
            self.transport =
                Transport::Sandboxed { sandbox, timeouts: Self::timeouts(&self.limits) };
        }
        self
    }

    /// Records a failed request to `server`, and reports its host once it is skipped.
    fn report_failure(&self, server: &str, progress: &(dyn Fn(Event) + Sync)) {
        if let Some(host) = self.health.failed(server) {
            progress(Event::HostSkipped { host });
        }
    }

    /// Sends one `GET` to `url`.
    ///
    /// The outer `Err` stops the whole transfer: a cancellation, or a sandbox that cannot run a
    /// request, which every server would fail the same way. The inner `Err` is the reason this
    /// request failed, which the caller turns into this server's failure.
    fn get(
        &self,
        url: &str,
        if_modified_since: Option<&str>,
        range_start: Option<u64>,
        cancel: &Cancel,
    ) -> Result<std::result::Result<Response, String>> {
        match self.transport.get(url, if_modified_since, range_start, cancel) {
            Ok(response) => Ok(Ok(response)),
            Err(_) if cancel.is_requested() => Err(Error::Cancelled),
            Err(Failure::Sandbox(reason)) => Err(Error::Sandbox { reason }),
            Err(Failure::Request(reason)) => Ok(Err(reason)),
        }
    }

    const fn timeouts(limits: &Limits) -> Timeouts {
        Timeouts { connect: CONNECT_TIMEOUT, response: limits.timeout, stall: limits.stall_timeout }
    }

    /// Refreshes `<repo>.db` into `sync_dir`, verifying before it lands.
    ///
    /// Use [`Refresher::refresh_all`] with [`DatabaseKind::Files`] to fetch `<repo>.files`, or
    /// to choose a [`FreshnessPolicy`] other than the default.
    ///
    /// `servers` are tried in order, as pacman tries mirrors. The first that answers wins, and
    /// a failure moves to the next rather than aborting. Every failure is collected so that
    /// [`Error::AllServersFailed`] can name them all. A server whose database is older than the
    /// installed one also moves to the next; see [`FreshnessPolicy`](crate::FreshnessPolicy).
    ///
    /// `keyring` and `policy` decide what the download must satisfy. When `policy.check` is
    /// false, nothing is verified — the same `SigLevel = Never` escape the rest of piko honors.
    ///
    /// `lock` is `<dbpath>/db.lck`, for the `<dbpath>` whose `sync` directory `sync_dir` is.
    /// libalpm holds the same lock for the whole of `alpm_db_update` (`be_sync.c:163`), so a
    /// refresh and a pacman transaction never write under one database path at once.
    ///
    /// # Errors
    ///
    /// Returns [`Error::WrongLock`] before any I/O if `lock` belongs to another database path.
    /// Returns [`Error`] if no server could supply the database, if it exceeded
    /// [`Limits::max_bytes`], or if it failed verification. In every case the existing
    /// database is left in place.
    #[expect(
        clippy::too_many_arguments,
        reason = "each parameter names one concern a caller must decide, as \
                  `refresh_with_progress` documents — this is that signature with the \
                  progress sink defaulted away, not a separate design"
    )]
    pub fn refresh(
        &self,
        sync_dir: &Path,
        lock: &DbLock,
        repo: &str,
        servers: &[String],
        keyring: Option<&Keyring>,
        policy: Policy,
        force: bool,
        cancel: &Cancel,
    ) -> Result<Refreshed> {
        self.refresh_with_progress(
            sync_dir,
            lock,
            repo,
            servers,
            keyring,
            policy,
            force,
            cancel,
            &|_| {},
        )
    }

    /// As [`Refresher::refresh`], reporting progress through `progress` as it happens.
    ///
    /// `progress` is called synchronously, and may be called many times per file. See
    /// [`Event`](crate::Event).
    ///
    /// # Errors
    ///
    /// As [`Refresher::refresh`].
    #[expect(
        clippy::too_many_arguments,
        reason = "each parameter names one concern a caller must decide (where, which \
                  repository, which servers, how to authenticate, under what policy, whether \
                  to force, how to cancel, how to observe) — bundling any of them would only \
                  hide that from the signature, not reduce it"
    )]
    pub fn refresh_with_progress(
        &self,
        sync_dir: &Path,
        lock: &DbLock,
        repo: &str,
        servers: &[String],
        keyring: Option<&Keyring>,
        policy: Policy,
        force: bool,
        cancel: &Cancel,
        progress: &(dyn Fn(Event) + Sync),
    ) -> Result<Refreshed> {
        check_lock(sync_dir, lock)?;
        self.refresh_one(
            sync_dir,
            RepoRefresh {
                name: repo,
                kind: DatabaseKind::Db,
                servers,
                policy,
                freshness: FreshnessPolicy::default(),
            },
            keyring,
            Concurrency::default(),
            force,
            0,
            cancel,
            progress,
        )
    }

    /// One repository's refresh, as worker `worker` of a batch.
    ///
    /// `worker` decides only which mirror this attempt starts on
    /// ([`Concurrency::servers_for`]). Every one is still tried in turn, so the failover of a
    /// single serial refresh is unchanged.
    ///
    /// The servers are tried in order until one installs a database or says the installed one
    /// is current. A server that offers only an older database is passed over, and if every
    /// server does that, the installed database is kept. Then, for a `.db` archive, the age
    /// check runs. A database older than the age limit sends the refresh to the servers not yet
    /// tried, a few at most, for a newer one. A probe's refused signature is a
    /// [`FreshnessNote::ProbeRefused`] that ends the probes, and never fails the refresh.
    #[expect(
        clippy::too_many_arguments,
        reason = "the public `refresh_with_progress` this backs already documents why each \
                  concern is named separately; this adds the two the batch decides"
    )]
    fn refresh_one(
        &self,
        sync_dir: &Path,
        repo: RepoRefresh<'_>,
        keyring: Option<&Keyring>,
        concurrency: Concurrency,
        force: bool,
        worker: usize,
        cancel: &Cancel,
        progress: &(dyn Fn(Event) + Sync),
    ) -> Result<Refreshed> {
        let RepoRefresh { name: repo, kind, servers, policy, freshness } = repo;
        if servers.is_empty() {
            return Err(Error::NoServers { repo: repo.to_owned() });
        }
        std::fs::create_dir_all(sync_dir).map_err(|source| Error::Io {
            path: sync_dir.to_path_buf(),
            action: IoAction::Create,
            source,
        })?;

        let name = kind.file_name(repo);
        let destination = sync_dir.join(&name);
        let sig_destination = sync_dir.join(format!("{name}.sig"));
        let attempt = Attempt {
            name: &name,
            destination: &destination,
            sig_destination: &sig_destination,
            keyring,
            policy,
            accept_older: freshness.accept_older,
            latest_stamp: freshness
                .now
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_secs())
                .saturating_add(dating::FUTURE_TOLERANCE.as_secs()),
            controls: Controls { cancel, progress },
        };
        let mut baseline =
            Baseline::new(&destination, kind, keyring, policy, self.limits.archive, freshness.now);

        let order: Vec<&String> = concurrency.servers_for(servers, worker).collect();
        let mut notes = Vec::new();
        let mut passed_over = false;
        let mut settled = None;
        let mut tried = 0_usize;
        for server in &order {
            tried = tried.saturating_add(1);
            let url = format!("{}/{name}", server.trim_end_matches('/'));
            let reason = if self.health.skips(server) {
                health::skipped_reason(server)
            } else {
                match self.attempt(&url, &attempt, force, &mut baseline)? {
                    Step::Installed(note) => {
                        notes.extend(note);
                        settled = Some(Outcome::Updated);
                        break;
                    }
                    Step::Current => {
                        settled = Some(Outcome::UpToDate);
                        break;
                    }
                    Step::PassedOver(note) => {
                        notes.push(note);
                        passed_over = true;
                        continue;
                    }
                    Step::Failed(reason) => {
                        self.report_failure(server, progress);
                        reason
                    }
                }
            };
            let server = without_credentials(&url).into_owned();
            notes.push(FreshnessNote::Unavailable { server, reason });
        }
        let mut outcome = match settled {
            Some(outcome) => {
                // Another server made each of these good.
                notes.retain(|note| !matches!(note, FreshnessNote::Unavailable { .. }));
                outcome
            }
            // Every server that answered offered something older. The installed database is
            // the best one available, so it stays, and the notes say why.
            None if passed_over => Outcome::Kept,
            None => {
                let attempts = notes
                    .into_iter()
                    .filter_map(|note| match note {
                        FreshnessNote::Unavailable { server, reason } => Some((server, reason)),
                        _ => None,
                    })
                    .collect();
                return Err(Error::AllServersFailed { file: name, attempts });
            }
        };
        // After the outcome, which counts only what the servers answered.
        notes.extend(baseline.take_note());

        // The age check covers the package metadata only. A `.files` archive installs
        // nothing, and its lag already shows as a version-skew error when it is read.
        if kind == DatabaseKind::Db {
            let mut probed = 0_usize;
            // A probe whose signature was refused ends the probes. Another server would only be
            // one more chance at a yes, as in the server loop above.
            let mut refused = false;
            while let Some(current) = baseline.get() {
                match dating::staleness(current, freshness.now, freshness.max_age) {
                    Staleness::Fresh => break,
                    Staleness::FromTheFuture { ahead } => {
                        notes.push(FreshnessNote::FromTheFuture { publication: current, ahead });
                        break;
                    }
                    Staleness::Stale { age } => {
                        // Under `accept_older` the user chose an old snapshot on purpose, and a
                        // probe would accept anything at all. So there is nothing to probe for.
                        let next = order.get(tried).filter(|_| {
                            !freshness.accept_older
                                && !refused
                                && probed < self.limits.freshness_probes
                        });
                        let Some(server) = next else {
                            notes.push(FreshnessNote::Stale {
                                publication: current,
                                age,
                                max_age: freshness.max_age.unwrap_or_default(),
                                probed,
                            });
                            break;
                        };
                        tried = tried.saturating_add(1);
                        // A skipped host is not asked, and does not count as a probe.
                        if self.health.skips(server) {
                            continue;
                        }
                        probed = probed.saturating_add(1);
                        let url = format!("{}/{name}", server.trim_end_matches('/'));
                        // The database in place already settled this refresh's outcome, so a
                        // probe's refused signature is a note, never the refresh's failure.
                        let step = match self.attempt(&url, &attempt, false, &mut baseline) {
                            Ok(step) => step,
                            Err(
                                error @ (Error::SignatureRejected { .. }
                                | Error::SignatureUncheckable { .. }),
                            ) => {
                                notes.push(FreshnessNote::ProbeRefused {
                                    server: without_credentials(&url).into_owned(),
                                    reason: error.message(),
                                });
                                refused = true;
                                continue;
                            }
                            Err(error) => return Err(error),
                        };
                        match step {
                            Step::Installed(note) => {
                                notes.extend(note);
                                outcome = Outcome::Updated;
                            }
                            Step::PassedOver(note) => notes.push(note),
                            Step::Failed(_) => self.report_failure(server, progress),
                            Step::Current => {}
                        }
                        notes.extend(baseline.take_note());
                    }
                }
            }
        }

        Ok(Refreshed { outcome, publication: baseline.peek(), notes })
    }

    /// Asks one server for the database, and installs it only if it verifies and is at least
    /// as new as the installed one.
    ///
    /// Returns `Err` only for what must stop the whole refresh: a cancellation, or a
    /// signature that was checked and refused. Everything else is this server's problem, and
    /// the caller moves on to the next one.
    fn attempt(
        &self,
        url: &str,
        attempt: &Attempt<'_>,
        force: bool,
        baseline: &mut Baseline<'_>,
    ) -> Result<Step> {
        let Attempt {
            name,
            destination,
            sig_destination,
            keyring,
            policy,
            accept_older,
            latest_stamp,
            controls,
        } = *attempt;

        // A conditional request uses the local file's mtime, which `fetch` stamped with the
        // server's own `Last-Modified`. The exact value matters: a real mirror answers a later date
        // with a full 200, even though RFC 7232 §3.3 asks for 304.
        //
        // A stamp later than the clock allows is not the server's answer to anything this client
        // can use. Trusted, it would pass over every honest server until the clock reached it, and
        // `force` would not help. So it is ignored, and the request is unconditional. So is the
        // stamp of a file that cannot be used, which `Baseline::is_usable` explains.
        let stamp =
            local_stamp(destination).filter(|stamp| *stamp <= latest_stamp && baseline.is_usable());
        let since = if force { None } else { stamp.map(http_date) };
        let local = LocalCopy {
            since: since.as_deref(),
            stamp,
            // `force` asks for the download even when nothing changed.
            equal_is_current: !force,
            // `force` does not turn this off. Only `accept_older` does, because it is the one
            // option that says an older database is wanted.
            older_is_behind: !accept_older,
            latest_stamp,
        };

        let database = match self.fetch(
            url,
            destination,
            local,
            name,
            Target { kind: Kind::Database, bound: Bound::Limit(self.limits.max_bytes) },
            controls,
        ) {
            Ok(Fetched::NotModified) => return Ok(Step::Current),
            Ok(Fetched::Behind { last_modified }) => {
                return Ok(Step::PassedOver(FreshnessNote::Behind {
                    server: without_credentials(url).into_owned(),
                    last_modified,
                }));
            }
            Ok(Fetched::Body(database)) => database,
            Err(error) if error.stops_every_server() => return Err(error),
            Err(error) => return Ok(Step::Failed(attempt_reason(url, &error))),
        };

        // The signature comes from the same server as the database. Taking it from another
        // would let a well-behaved mirror vouch for a hostile one.
        let signature = match self.fetch_signature(
            url,
            sig_destination,
            name,
            policy,
            controls.cancel,
            controls.progress,
        ) {
            Ok(signature) => signature,
            Err(error) if error.stops_every_server() => return Err(error),
            // The next server supplies *both* files. `database` is dropped uncommitted here, so the
            // live file is untouched.
            Err(error) => return Ok(Step::Failed(attempt_reason(url, &error))),
        };

        // Past this point a signature failure is an answer, not a transport problem. `verify`
        // refuses a signature that does not verify, and another mirror would only be one more
        // chance at a yes. So "could not check" falls through to the next server, and
        // "checked and wrong" stops here.
        let signed_at = self.verify(&database, &signature, name, keyring, policy)?;

        // A verified signature dates the database. Without one, the archive's newest member
        // does, which needs one decompression of the download.
        let newest_member = if signed_at.is_none() {
            match dating::newest_member_time(database.path(), &self.limits.archive) {
                Ok(newest) => newest,
                Err(error) => {
                    return Ok(Step::Failed(format!(
                        "the downloaded {name} is not a readable repository archive: {error}"
                    )));
                }
            }
        } else {
            None
        };
        let candidate = Publication::new(signed_at, newest_member);
        let installed = baseline.reference();
        let comparison = dating::compare(candidate, installed);

        let note = if comparison.is_acceptable() {
            None
        } else if accept_older {
            Some(FreshnessNote::AcceptedOlder {
                server: without_credentials(url).into_owned(),
                candidate,
                replaced: installed,
            })
        } else {
            // Both temporaries drop here, unlinked, and the destination never changed.
            return Ok(Step::PassedOver(FreshnessNote::RefusedOlder {
                server: without_credentials(url).into_owned(),
                candidate,
                installed,
                comparison,
            }));
        };

        self.commit(
            Downloaded { database, signature, sig_destination: sig_destination.to_path_buf() },
            controls.progress,
        )?;
        baseline.replace(candidate);
        Ok(Step::Installed(note))
    }

    /// Downloads `url` into a temporary beside `destination`.
    ///
    /// `local` describes the copy already at `destination`, if any. It decides whether the
    /// request is conditional, and whether a `200` is read at all: see [`LocalCopy`].
    fn fetch(
        &self,
        url: &str,
        destination: &Path,
        local: LocalCopy<'_>,
        name: &str,
        target: Target,
        controls: Controls<'_>,
    ) -> Result<Fetched> {
        let Target { kind, bound } = target;
        let Controls { cancel, progress } = controls;
        // Checked before the request, not only inside the stream. A worker that was just
        // told to stop should not open one more connection first.
        if cancel.is_requested() {
            return Err(Error::Cancelled);
        }
        let response = self
            .get(url, local.since, None, cancel)?
            .map_err(|reason| server_failure(url, reason))?;

        // Only 200 yields a body to install. A `304` has an empty body, and committing it would
        // truncate the live database to zero bytes. Nothing downstream catches that: with no
        // signature to contradict it, an empty file passes `DatabaseOptional`.
        match response.status {
            200 => {}
            // A `304` answers the `If-Modified-Since` this request carried. With none sent, there
            // may be no local copy at all, and "current" would report a database that does not
            // exist. So it is this server's failure, and the next server is asked.
            304 if local.since.is_none() => {
                return Err(server_failure(
                    url,
                    "the server answered \"not modified\" to an unconditional request",
                ));
            }
            304 => return Ok(Fetched::NotModified),
            other => {
                return Err(server_failure(url, format!("unexpected HTTP status {other}")));
            }
        }

        let stamp = response.last_modified.as_deref().and_then(parse_http_date);

        // libcurl's time condition, which pacman relies on, applies to a `200` as well as to a
        // `304`. Measured with `curl -z` against a server that ignores `If-Modified-Since`: a
        // `Last-Modified` equal to or older than the local file's time writes nothing, and
        // pacman reports the database as up to date. Some mirrors answer `304` only to an exact
        // match, so without this a mirror that is behind would replace a newer database.
        //
        // The header is not signed. It is used here only to rule a body out, never to accept
        // one, so a mirror that lies in it can only cause itself to be skipped.
        if let (Some(local_time), Some(served)) = (local.stamp, stamp) {
            if local.older_is_behind && served < local_time {
                return Ok(Fetched::Behind { last_modified: served });
            }
            if local.equal_is_current && served == local_time {
                return Ok(Fetched::NotModified);
            }
        }

        // Display-only, per this module's documentation. Never fed into `bound`.
        let total = response.content_length;

        progress(Event::Started { file: name.to_owned(), kind, total });

        let mut file = AtomicFile::create(destination)?;
        let mut reader = response.body;
        let written = stream_bounded(&mut reader, &mut file, bound, name, cancel, |bytes| {
            progress(Event::Progress { kind, bytes });
        })?;

        // Defense in depth behind the status check: even an empty tarball carries a gzip header.
        if written == 0 {
            return Err(Error::EmptyDownload { file: name.to_owned() });
        }
        progress(Event::Downloaded { file: name.to_owned(), kind });

        // Stamping the server's own timestamp onto the file is what makes the next
        // conditional request effective. See the note at the `If-Modified-Since` call site.
        let served =
            stamp.and_then(|secs| std::time::UNIX_EPOCH.checked_add(Duration::from_secs(secs)));
        file.set_modified(
            served
                .filter(|_| stamp.is_some_and(|secs| secs <= local.latest_stamp))
                .unwrap_or(std::time::UNIX_EPOCH),
        );
        Ok(Fetched::Body(file))
    }

    /// Downloads `url` into `part`, after the bytes it already holds.
    ///
    /// A package is the only file downloaded this way. A database is fetched whole every time,
    /// through [`Self::fetch`], because a newer database replaces it at the same name, and the
    /// bytes left from an earlier attempt can belong to another version.
    ///
    /// The request asks for the bytes from `part.len()` on, with a `Range` header, and each
    /// answer is read for what it is:
    ///
    /// - `206` continues the file, if its `Content-Range` starts at the requested byte. Bytes that
    ///   start anywhere else would join two parts that do not meet, so this server fails instead,
    ///   and the partial file stays as it is.
    /// - `200` is the whole file: the server ignored the range. The partial file starts again.
    /// - A `200` or a `206` for a file of another size than the package's `%CSIZE%` is another
    ///   file, so this server fails. Its body is not read, and the partial file stays as it is.
    /// - `416` says the range starts at or past the end of the server's file. The partial file
    ///   is then not a prefix of it, so it starts again, and the same server is asked once more
    ///   for the whole file. A package downloaded by URL has one server only.
    ///
    /// A partial file as large as the package's `%CSIZE%` is complete. Nothing is requested.
    ///
    /// On an error, the bytes received stay in `part`, for the next server or the next run to
    /// continue, unless they are known to be no prefix of the package. The bytes are not trusted: the caller verifies the complete package, as it does
    /// one downloaded in a single attempt.
    fn fetch_resumable(
        &self,
        url: &str,
        part: &mut ResumableFile,
        name: &str,
        bound: Bound,
        controls: Controls<'_>,
    ) -> Result<()> {
        let kind = Kind::Package;
        let Controls { cancel, progress } = controls;
        if cancel.is_requested() {
            return Err(Error::Cancelled);
        }
        let mut existing = part.len()?;
        // More than the package can hold is not a prefix of it.
        if existing > bound.bytes() {
            start_over(part, bound, progress)?;
            existing = 0;
        }
        if existing > 0 && matches!(bound, Bound::Declared(size) if size == existing) {
            progress(Event::Started { file: name.to_owned(), kind, total: Some(0) });
            progress(Event::Downloaded { file: name.to_owned(), kind });
            return Ok(());
        }

        let range_start = (existing > 0).then_some(existing);
        let response = self
            .get(url, None, range_start, cancel)?
            .map_err(|reason| server_failure(url, reason))?;
        match (response.status, range_start) {
            (200, _) => {
                bound.refuse_other_size(name, response.content_length)?;
                if existing > 0 {
                    start_over(part, bound, progress)?;
                    existing = 0;
                }
            }
            (206, Some(start)) => {
                let range = response.content_range.as_deref().and_then(content_range);
                let Some(range) = range.filter(|range| range.first == start) else {
                    return Err(server_failure(
                        url,
                        format!("the server did not resume the download at byte {start}"),
                    ));
                };
                bound.refuse_other_size(name, range.length)?;
            }
            (416, Some(_)) => {
                // The body of a `416` is an error page. It is dropped unread with the response.
                drop(response);
                start_over(part, bound, progress)?;
                return self.fetch_resumable(url, part, name, bound, controls);
            }
            (other, _) => {
                return Err(server_failure(url, format!("unexpected HTTP status {other}")));
            }
        }

        let stamp = response.last_modified.as_deref().and_then(parse_http_date);
        // For a `206` too, this counts the bytes still to come.
        let total = response.content_length;
        progress(Event::Started { file: name.to_owned(), kind, total });

        let mut reader = response.body;
        let written =
            stream_bounded_from(&mut reader, part, bound, existing, name, cancel, |bytes| {
                progress(Event::Progress { kind, bytes });
            });
        let written = match written {
            Ok(written) => written,
            // Bytes past the package's size are not part of it, nor are the bytes before them.
            Err(error @ (Error::TooLarge { .. } | Error::LargerThanDeclared { .. })) => {
                start_over(part, bound, progress)?;
                return Err(error);
            }
            Err(error) => return Err(error),
        };
        if written == 0 {
            return Err(Error::EmptyDownload { file: name.to_owned() });
        }
        // The server announced no size, and ended the body as if it were complete.
        if let Err(error) = bound.refuse_other_size(name, Some(written)) {
            start_over(part, bound, progress)?;
            return Err(error);
        }
        progress(Event::Downloaded { file: name.to_owned(), kind });

        // A package's file time is read by nothing, so the server's date is kept as it is.
        if let Some(time) =
            stamp.and_then(|secs| std::time::UNIX_EPOCH.checked_add(Duration::from_secs(secs)))
        {
            part.set_modified(time);
        }
        Ok(())
    }

    /// Downloads the detached signature for a database or package, when the policy will use
    /// one, into `destination`.
    ///
    /// A missing signature is not an error here. It becomes zero signatures, which
    /// `piko_sig::decide` treats as "unsigned" and resolves through `Required` vs `Optional`.
    /// That keeps one rule in one place, the same reasoning `Keyring::check` uses.
    fn fetch_signature(
        &self,
        file_url: &str,
        destination: &Path,
        name: &str,
        policy: Policy,
        cancel: &Cancel,
        progress: &(dyn Fn(Event) + Sync),
    ) -> Result<Signature> {
        if !policy.check {
            return Ok(Signature::NotRequested);
        }
        let url = format!("{file_url}.sig");
        let shown = without_credentials(&url);
        if cancel.is_requested() {
            return Err(Error::Cancelled);
        }

        // A timeout or a TLS failure is not evidence of absence. Reporting it as "it is not
        // signed" would send the user looking for the wrong problem.
        let response =
            self.get(&url, None, None, cancel)?.map_err(|reason| Error::SignatureUncheckable {
                file: name.to_owned(),
                reason: Uncheckable::Unreachable { url: shown.clone().into_owned(), reason },
            })?;
        match response.status {
            200 => {}
            // This repository is not signed, as Arch's are not. That is the policy's business, so
            // it becomes "no signatures" and `decide` resolves it.
            404 | 410 => return Ok(Signature::Absent),
            // Only 200 carries a signature. A 500 is not evidence of absence. A 3xx left over
            // after the redirect limit has an empty body: that is the same shape `fetch` guards
            // against, where an empty body truncates a live database. Here, without this check,
            // an empty file reaches GPGME, which reports "No data (gpg error 58)" and names the
            // wrong culprit.
            status => {
                return Err(Error::SignatureUncheckable {
                    file: name.to_owned(),
                    reason: Uncheckable::Status { url: shown.into_owned(), status },
                });
            }
        }

        let total = response.content_length;
        progress(Event::Started { file: name.to_owned(), kind: Kind::Signature, total });

        let mut file = AtomicFile::create(destination)?;
        let mut reader = response.body;
        // A signature is a few hundred bytes. Anything larger is not one.
        let written = stream_bounded(
            &mut reader,
            &mut file,
            Bound::Limit(piko_sig::MAX_SIGNATURE_BYTES),
            name,
            cancel,
            |bytes| {
                progress(Event::Progress { kind: Kind::Signature, bytes });
            },
        )?;
        // An empty body is not "unsigned": the server said it had one. Reporting it here,
        // rather than letting the verifier fail on nothing, keeps the two apart.
        if written == 0 {
            return Err(Error::SignatureUncheckable {
                file: name.to_owned(),
                reason: Uncheckable::Empty { url: shown.into_owned() },
            });
        }
        progress(Event::Downloaded { file: name.to_owned(), kind: Kind::Signature });
        Ok(Signature::Downloaded(file))
    }

    /// Verifies the downloaded temporaries, while the live database is still the old one.
    ///
    /// Returns when the accepted signature was made, if a signature was verified. The order
    /// around this is the whole point of the module; see its documentation.
    fn verify(
        &self,
        database: &AtomicFile,
        signature: &Signature,
        name: &str,
        keyring: Option<&Keyring>,
        policy: Policy,
    ) -> Result<Option<SystemTime>> {
        if !policy.check {
            return Ok(None);
        }
        let Some(keyring) = keyring else {
            return Err(Error::SignatureUncheckable {
                file: name.to_owned(),
                reason: Uncheckable::NoKeyring,
            });
        };

        let outcomes = match signature {
            Signature::Downloaded(signature) => keyring
                .verify_detached(database.path(), signature.path())
                .map_err(|source| Error::SignatureUncheckable {
                    file: name.to_owned(),
                    reason: Uncheckable::Keyring(source),
                })?,
            Signature::NotRequested | Signature::Absent => Vec::new(),
        };

        let checked = Checked::from_outcomes(&outcomes, policy);
        if let Verdict::Rejected(rejection) = checked.verdict {
            // The temporaries drop with the caller, unlinked, and the destination never
            // changed.
            return Err(Error::SignatureRejected { file: name.to_owned(), reason: rejection });
        }
        Ok(checked.signed_at)
    }

    /// Renames verified temporaries into place.
    fn commit(&self, downloaded: Downloaded, progress: &(dyn Fn(Event) + Sync)) -> Result<()> {
        let Downloaded { database, signature, sig_destination } = downloaded;
        // The database lands first. A crash between the two leaves a database with a stale
        // signature, which the next open rejects. The reverse order would leave a signature
        // that vouches for a file that is not there yet.
        database.commit()?;
        match signature {
            Signature::Downloaded(signature) => signature.commit()?,
            // The server says there is none, and a database changes content under a fixed
            // name. So any `.sig` still sitting there vouches for bytes that have just been
            // replaced. piko and pacman both verify at open, and share this directory. Leaving
            // the file behind makes both reject a database piko installed correctly.
            //
            // Failure is ignored on purpose. The database is already in place and correct.
            // Refusing the whole refresh because a stale file could not be unlinked would turn
            // a tidying step into an outage.
            Signature::Absent => {
                let _ = std::fs::remove_file(&sig_destination);
            }
            // Never asked, so nothing was learned about whether the database is signed.
            // Removing a signature on a `SigLevel = Never` refresh would destroy data on the
            // strength of a question that was not put.
            Signature::NotRequested => {}
        }
        progress(Event::Installed);
        Ok(())
    }

    /// Downloads one package into `cache_dir`, with no progress reporting.
    ///
    /// # Errors
    ///
    /// As [`Refresher::fetch_package_with_progress`].
    pub fn fetch_package(
        &self,
        cache_dir: &Path,
        wanted: PackageFetch<'_>,
        cancel: &Cancel,
    ) -> Result<PathBuf> {
        self.fetch_package_with_progress(cache_dir, wanted, cancel, &|_| {})
    }

    /// Downloads one package into `cache_dir`, reporting progress through `progress`.
    ///
    /// Unlike [`Refresher::refresh`], there is no conditional request. A package archive's
    /// name encodes its version, so if it is not already at the destination there is nothing
    /// to compare against.
    ///
    /// `servers` are tried in order, as in [`Refresher::refresh_with_progress`]. When `policy`
    /// asks for a signature, the package's own detached `.sig` is downloaded alongside it into
    /// `<cache_dir>/<file_name>.sig`. That is the path `piko_sig::Keyring::check` already looks
    /// for beside a package it is asked to verify. Nothing is verified here, because this crate
    /// only fetches bytes. The check that matters happens later, by whoever calls
    /// `Keyring::check`. It runs against the policy that actually applies to this package, which
    /// can differ per repository, unlike a database's single `SigLevel`.
    ///
    /// The download goes through `<cache_dir>/<file_name>.part`, the name pacman uses, and an
    /// interrupted one is resumed: by the next server after a server fails, and by the next call
    /// after a cancellation or a crash. Each request asks for the bytes the partial file does not
    /// hold yet. See [`piko_db_write::ResumableFile`] for which partial file is continued.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if no server could supply the package, if it exceeded its declared
    /// [`PackageFetch::size`] or [`Limits::max_package_bytes`], or if the download was
    /// cancelled. Nothing reaches `<cache_dir>/<file_name>`. The bytes received stay in the
    /// partial file, for a later call to continue, except after a size overrun, which empties
    /// it.
    pub fn fetch_package_with_progress(
        &self,
        cache_dir: &Path,
        wanted: PackageFetch<'_>,
        cancel: &Cancel,
        progress: &(dyn Fn(Event) + Sync),
    ) -> Result<PathBuf> {
        self.fetch_one(cache_dir, wanted, Concurrency::default(), 0, cancel, progress)
    }

    /// One package's download, as worker `worker` of a batch — see [`Self::refresh_one`] for
    /// what `worker` decides.
    fn fetch_one(
        &self,
        cache_dir: &Path,
        wanted: PackageFetch<'_>,
        concurrency: Concurrency,
        worker: usize,
        cancel: &Cancel,
        progress: &(dyn Fn(Event) + Sync),
    ) -> Result<PathBuf> {
        let PackageFetch {
            file_name,
            repo_name,
            servers,
            cache_servers,
            policy,
            size,
            signature_only,
        } = wanted;
        let caches = servers.get(..cache_servers).unwrap_or(servers);
        let mirrors = servers.get(cache_servers..).unwrap_or_default();
        // The failure of a request to `server`, recorded unless `server` is a cache.
        let failed = |server: &str| {
            if !caches.iter().any(|cache| cache == server) {
                self.report_failure(server, progress);
            }
        };
        if servers.is_empty() {
            return Err(Error::NoServers { repo: repo_name.to_owned() });
        }
        std::fs::create_dir_all(cache_dir).map_err(|source| Error::Io {
            path: cache_dir.to_path_buf(),
            action: IoAction::Create,
            source,
        })?;

        let name = file_name.to_string();
        let destination = cache_dir.join(&name);
        let sig_destination = cache_dir.join(format!("{name}.sig"));
        let package = Package {
            name: &name,
            sig_destination: &sig_destination,
            policy,
            bound: Bound::package(size, self.limits.max_package_bytes),
        };
        // One partial file for every server: what one server delivered before it failed, the
        // next one continues. `None` when the package is in place already.
        let mut part = if signature_only { None } else { Some(ResumableFile::open(&destination)?) };

        let mut attempts = Vec::new();
        // Every worker asks every cache first, in the configured order. Only the mirrors are
        // spread across workers: a rotation of the whole list would start some workers past the
        // caches, and a cache exists to be asked before any mirror.
        for server in caches.iter().chain(concurrency.servers_for(mirrors, worker)) {
            let url = format!("{}/{name}", server.trim_end_matches('/'));
            if self.health.skips(server) {
                attempts
                    .push((without_credentials(&url).into_owned(), health::skipped_reason(server)));
                continue;
            }
            match self.fetch_package_from(
                &url,
                part.as_mut(),
                package,
                Controls { cancel, progress },
            ) {
                Ok(signature) => {
                    // Nothing below talks to a server, so a failure here is local and final.
                    //
                    // The signature lands first. A `.sig` with no package beside it says nothing
                    // false, because the bytes under a package's name never change. A package
                    // with no `.sig` is one that `SigLevel` refuses.
                    if let Signature::Downloaded(signature) = signature {
                        signature.commit()?;
                    }
                    if let Some(part) = part.take() {
                        part.commit()?;
                    }
                    progress(Event::Installed);
                    return Ok(destination);
                }
                Err(error) if error.stops_every_server() => return Err(error),
                Err(error) => {
                    failed(server);
                    let reason = attempt_reason(&url, &error);
                    attempts.push((without_credentials(&url).into_owned(), reason));
                }
            }
        }
        let file = if signature_only { format!("{name}.sig") } else { name };
        Err(Error::AllServersFailed { file, attempts })
    }

    /// Asks one server for a package, into `part`, then for its signature. With no `part`, the
    /// package is in place, and only the signature is asked for.
    ///
    /// The next server is asked for the signature that this one could not supply. The complete
    /// package stays in `part`, and the next server sends no byte of it again when its `%CSIZE%`
    /// is known. A package's bytes never change under its name, so a signature from another
    /// server vouches for the same file, as a `.sig` left from an earlier download does.
    ///
    /// # Errors
    ///
    /// Whatever [`Self::fetch_resumable`] and [`Self::fetch_signature`] return, and
    /// [`Uncheckable::Absent`] when the server has no signature and the policy requires one.
    fn fetch_package_from(
        &self,
        url: &str,
        part: Option<&mut ResumableFile>,
        package: Package<'_>,
        controls: Controls<'_>,
    ) -> Result<Signature> {
        let Package { name, sig_destination, policy, bound } = package;
        let Controls { cancel, progress } = controls;
        if let Some(part) = part {
            self.fetch_resumable(url, part, name, bound, controls)?;
        }
        let signature =
            self.fetch_signature(url, sig_destination, name, policy, cancel, progress)?;
        if matches!(signature, Signature::Absent) && !policy.optional {
            let url = without_credentials(&format!("{url}.sig")).into_owned();
            return Err(Error::SignatureUncheckable {
                file: name.to_owned(),
                reason: Uncheckable::Absent { url },
            });
        }
        Ok(signature)
    }

    /// Refreshes every repository in `repos`, `concurrency.downloads()` at a time.
    ///
    /// Returns one result per entry, in `repos` order, regardless of the order the transfers
    /// actually finished in. A caller reports failures in configuration order, and its output
    /// does not depend on which mirror happened to be quick. A repository that fails does not
    /// stop the others.
    ///
    /// Nothing is reported from a worker. Results come back as data for the caller to print
    /// once the batch has joined. That is why parallelism cannot interleave one repository's
    /// error into another's.
    ///
    /// `progress` is called with the repository's index into `repos`, from whichever worker
    /// owns that transfer. See [`Event`](crate::Event) for what an event may and may not be used
    /// for.
    ///
    /// # Errors
    ///
    /// Per entry, as [`Refresher::refresh`]. A `lock` for another database path fails every
    /// entry with [`Error::WrongLock`] before any I/O. A `repos` naming the same *file* twice
    /// fails every entry with [`Error::DuplicateTarget`] before any I/O. Two workers would otherwise
    /// race for one atomic-write temporary. One repository named twice is not a duplicate:
    /// its `.db` and its `.files` are two destinations.
    #[expect(
        clippy::too_many_arguments,
        reason = "the same concerns `refresh_with_progress` names, minus the repository (now a \
                  list) and plus how many at a time"
    )]
    pub fn refresh_all(
        &self,
        sync_dir: &Path,
        lock: &DbLock,
        repos: &[RepoRefresh<'_>],
        keyring: Option<&Keyring>,
        concurrency: Concurrency,
        force: bool,
        cancel: &Cancel,
        progress: &(dyn Fn(usize, Event) + Sync),
    ) -> Vec<Result<Refreshed>> {
        if let Err(Error::WrongLock { lock, sync_dir }) = check_lock(sync_dir, lock) {
            return repos
                .iter()
                .map(|_| Err(Error::WrongLock { lock: lock.clone(), sync_dir: sync_dir.clone() }))
                .collect();
        }
        // The key is the file name, not the repository name. A `--files` batch names one
        // repository twice, on purpose. Its `.db` and its `.files` are two destinations, so
        // two workers cannot race for one temporary.
        if let Some(duplicate) =
            first_duplicate(repos.iter().map(|repo| repo.kind.file_name(repo.name)))
        {
            return repos
                .iter()
                .map(|_| Err(Error::DuplicateTarget { file: duplicate.clone() }))
                .collect();
        }
        // Input order. Unlike packages, databases carry no size to schedule on, and a
        // `mirrorlist` is already sorted by how fast its mirrors are.
        let schedule: Vec<usize> = (0..repos.len()).collect();
        pool::run(
            repos,
            &schedule,
            concurrency.downloads().min(repos.len()),
            cancel,
            |job| {
                let sink = |event: Event| progress(job.index, event);
                self.refresh_one(
                    sync_dir,
                    *job.item,
                    keyring,
                    concurrency,
                    force,
                    job.worker,
                    cancel,
                    &sink,
                )
            },
            || Err(Error::Cancelled),
        )
    }

    /// Downloads every package in `wanted` into `cache_dir`, `concurrency.downloads()` at a time,
    /// largest first.
    ///
    /// Returns one result per entry, in `wanted` order, for the same reason
    /// [`Refresher::refresh_all`] does. Verifies nothing — see
    /// [`Refresher::fetch_package_with_progress`] for why that stays with the caller.
    ///
    /// Largest-first is [`PackageFetch::size`]'s only job: a 3 GiB package started last would run
    /// alone at the end.
    ///
    /// # Errors
    ///
    /// Per entry, as [`Refresher::fetch_package`]. A `wanted` naming the same file twice fails
    /// every entry with [`Error::DuplicateTarget`], as [`Refresher::refresh_all`] does.
    pub fn fetch_packages(
        &self,
        cache_dir: &Path,
        wanted: &[PackageFetch<'_>],
        concurrency: Concurrency,
        cancel: &Cancel,
        progress: &(dyn Fn(Event) + Sync),
    ) -> Vec<Result<PathBuf>> {
        self.fetch_packages_with(cache_dir, wanted, concurrency, cancel, progress, &|_| {})
    }

    /// As [`Refresher::fetch_packages`], and calls `fetched` with the index into `wanted` of each
    /// package as soon as its file, and its `.sig` if one was asked for, are in `cache_dir`.
    ///
    /// `fetched` is not called for a package that fails. It runs on the thread of the transfer,
    /// before that thread starts another one. So it must hand its work over rather than do it.
    ///
    /// # Errors
    ///
    /// As [`Refresher::fetch_packages`].
    pub fn fetch_packages_with(
        &self,
        cache_dir: &Path,
        wanted: &[PackageFetch<'_>],
        concurrency: Concurrency,
        cancel: &Cancel,
        progress: &(dyn Fn(Event) + Sync),
        fetched: &(dyn Fn(usize) + Sync),
    ) -> Vec<Result<PathBuf>> {
        if let Some(duplicate) =
            first_duplicate(wanted.iter().map(|fetch| fetch.file_name.to_string()))
        {
            return wanted
                .iter()
                .map(|_| Err(Error::DuplicateTarget { file: duplicate.clone() }))
                .collect();
        }
        let mut schedule: Vec<usize> = (0..wanted.len()).collect();
        schedule.sort_by_key(|index| {
            std::cmp::Reverse(wanted.get(*index).and_then(|fetch| fetch.size).unwrap_or(0))
        });
        pool::run(
            wanted,
            &schedule,
            concurrency.downloads().min(wanted.len()),
            cancel,
            |job| {
                let result =
                    self.fetch_one(cache_dir, *job.item, concurrency, job.worker, cancel, progress);
                if result.is_ok() {
                    fetched(job.index);
                }
                result
            },
            || Err(Error::Cancelled),
        )
    }
}

/// Copies `reader` into `writer`, refusing to exceed `bound`.
///
/// Bounded as it goes rather than checked afterwards: a bound that
/// fires only after the work is done has not prevented anything. Cancellation is checked the
/// same way, once per chunk, for the same reason.
///
/// `on_chunk` receives the size of the chunk just written, not the running total. See
/// [`Event::Progress`] for why a total is unusable once more than one file is in flight. The
/// total is still kept here, because that is what `bound` is checked against.
fn stream_bounded(
    reader: &mut impl Read,
    writer: &mut impl Write,
    bound: Bound,
    name: &str,
    cancel: &Cancel,
    on_chunk: impl FnMut(u64),
) -> Result<u64> {
    stream_bounded_from(reader, writer, bound, 0, name, cancel, on_chunk)
}

/// [`stream_bounded`], for a file that already holds `start` bytes.
///
/// `bound` applies to `start` and the bytes read together, as libalpm's progress callback checks
/// `initial_size + dlnow` against the package's size (`dload.c`). A resumed download can then
/// never grow past what one download in a single attempt could. The return value counts
/// `start` too.
fn stream_bounded_from(
    reader: &mut impl Read,
    writer: &mut impl Write,
    bound: Bound,
    start: u64,
    name: &str,
    cancel: &Cancel,
    mut on_chunk: impl FnMut(u64),
) -> Result<u64> {
    let mut buffer = vec![0_u8; 64 * 1024];
    let mut total = start;
    loop {
        if cancel.is_requested() {
            return Err(Error::Cancelled);
        }
        let read = reader.read(&mut buffer).map_err(|source| Error::Io {
            path: PathBuf::from(name),
            action: IoAction::ReadDownload,
            source,
        })?;
        if read == 0 {
            return Ok(total);
        }
        total = total.saturating_add(read as u64);
        if total > bound.bytes() {
            return Err(bound.exceeded(name));
        }
        let chunk = buffer.get(..read).unwrap_or_default();
        writer.write_all(chunk).map_err(|source| Error::Io {
            path: PathBuf::from(name),
            action: IoAction::WriteDownload,
            source,
        })?;
        on_chunk(read as u64);
    }
}

/// The failure of one request to `url`, which the next server may not share.
fn server_failure(url: &str, reason: impl Into<String>) -> Error {
    Error::Request { url: without_credentials(url).into_owned(), reason: reason.into() }
}

/// What a `Content-Range` value says of the body that follows it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ContentRange {
    /// The first byte the body covers.
    first: u64,
    /// The size of the whole file, or `None` when the server does not know it.
    length: Option<u64>,
}

/// Parses a `Content-Range` value, if it is well formed.
///
/// The grammar is `bytes <first>-<last>/<length>`, with `*` for an unknown length (RFC 9110
/// §14.4). A value with `last` before `first`, or anything else in it, is refused whole. The
/// helper's header is hostile input, and a lenient read here would join a body at the wrong
/// byte.
fn content_range(value: &str) -> Option<ContentRange> {
    let digits = |text: &str| {
        (!text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| text.parse::<u64>().ok())
            .flatten()
    };
    let range = value.trim().strip_prefix("bytes ")?;
    let (span, length) = range.split_once('/')?;
    let (first, last) = span.split_once('-')?;
    let (first, last) = (digits(first)?, digits(last)?);
    if last < first {
        return None;
    }
    let length = match length {
        "*" => None,
        length => Some(digits(length).filter(|length| *length > last)?),
    };
    Some(ContentRange { first, length })
}

/// Empties `part`, whose bytes are no prefix of the package, and tells the sink that they have to
/// be received again.
///
/// A sink never counted more than the package can hold: a plan leaves out at most its size.
fn start_over(
    part: &mut ResumableFile,
    bound: Bound,
    progress: &(dyn Fn(Event) + Sync),
) -> Result<()> {
    let bytes = part.len()?.min(bound.bytes());
    part.truncate(0)?;
    if bytes > 0 {
        progress(Event::Discarded { kind: Kind::Package, bytes });
    }
    Ok(())
}

/// The existing database's mtime in seconds since the Unix epoch.
///
/// `fetch` stamped it with the server's own `Last-Modified`, so this is what that server said
/// about the file's age. `None` when there is no file, and for the epoch, which `fetch` stamps
/// when the server gave no date it could use.
fn local_stamp(path: &Path) -> Option<u64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(modified.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs()).filter(|secs| *secs > 0)
}

/// The day names of an IMF-fixdate, from Monday, as [`time::Weekday::number_days_from_monday`]
/// counts them.
const HTTP_DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

/// The month names of an IMF-fixdate, from January.
const HTTP_MONTHS: [&str; 12] =
    ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// Formats seconds-since-epoch as an RFC 7231 IMF-fixdate.
///
/// The calendar arithmetic is `time`'s. The text is written here: the nearest well-known
/// format `time` offers (`Rfc2822`) writes `+0000` where HTTP wants `GMT`.
///
/// The input is a file mtime, so it is disk-derived and therefore attacker-influenced. It is
/// clamped to \[1970, 9999\]. A clamped date makes the conditional request wrong at worst, and a
/// mtime outside that range is already nonsense.
fn http_date(seconds: u64) -> String {
    /// 9999-12-31T23:59:59Z, past which the four-digit year would not fit anyway.
    const MAX: i64 = 253_402_300_799;

    let seconds = i64::try_from(seconds).unwrap_or(MAX).min(MAX);
    let moment = time::OffsetDateTime::from_unix_timestamp(seconds)
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
    let weekday = usize::from(moment.weekday().number_days_from_monday());
    let weekday = HTTP_DAYS.get(weekday).copied().unwrap_or("Thu");
    let month = usize::from(u8::from(moment.month()).saturating_sub(1));
    let month = HTTP_MONTHS.get(month).copied().unwrap_or("Jan");
    let (day, year) = (moment.day(), moment.year());
    let (hour, minute, second) = moment.to_hms();

    format!("{weekday}, {day:02} {month} {year:04} {hour:02}:{minute:02}:{second:02} GMT")
}

/// Parses an RFC 7231 IMF-fixdate into seconds since the epoch.
///
/// The inverse of [`http_date`], and only that format. The obsolete RFC 850 and asctime forms
/// a recipient is meant to accept do not appear on `Last-Modified` from any real mirror.
/// Failing to parse simply means the file is not stamped, so the next refresh re-downloads
/// rather than misbehaving.
///
/// A date that does not exist, such as 31 February, is refused. So is a leap second
/// (`23:59:60`): [`http_date`] cannot produce one, so accepting it would parse to the next
/// minute and render back differently, and the conditional request would stop matching.
fn parse_http_date(value: &str) -> Option<u64> {
    // "Wed, 19 Aug 2026 09:57:55 GMT"
    let rest = value.split_once(", ")?.1;
    let mut parts = rest.split(' ');
    let day: u8 = parts.next()?.parse().ok()?;
    let month_name = parts.next()?;
    let year: i32 = parts.next()?.parse().ok()?;
    let clock = parts.next()?;
    if parts.next() != Some("GMT") || !(1970..=9999).contains(&year) {
        return None;
    }
    let month = HTTP_MONTHS.iter().position(|name| *name == month_name)?;
    let month = time::Month::try_from(u8::try_from(month).ok()?.saturating_add(1)).ok()?;

    let mut clock = clock.split(':');
    let hour: u8 = clock.next()?.parse().ok()?;
    let minute: u8 = clock.next()?.parse().ok()?;
    let second: u8 = clock.next()?.parse().ok()?;
    if clock.next().is_some() {
        return None;
    }

    let date = time::Date::from_calendar_date(year, month, day).ok()?;
    let time = time::Time::from_hms(hour, minute, second).ok()?;
    u64::try_from(time::PrimitiveDateTime::new(date, time).assume_utc().unix_timestamp()).ok()
}

/// Refreshes one repository with default bounds.
///
/// # Errors
///
/// As [`Refresher::refresh`].
#[expect(
    clippy::too_many_arguments,
    reason = "the same concerns `Refresher::refresh` names, with the bounds defaulted away"
)]
pub fn refresh(
    sync_dir: &Path,
    lock: &DbLock,
    repo: &str,
    servers: &[String],
    keyring: Option<&Keyring>,
    policy: Policy,
    force: bool,
    cancel: &Cancel,
) -> Result<Refreshed> {
    Refresher::default().refresh(sync_dir, lock, repo, servers, keyring, policy, force, cancel)
}

/// Checks that `lock` is the `db.lck` of the database path that holds `sync_dir`.
///
/// This is checked rather than assumed, because the failure it prevents is silent. The refresh
/// would write an unlocked `sync` directory, while a lock is held over an unrelated one.
fn check_lock(sync_dir: &Path, lock: &DbLock) -> Result<()> {
    if lock.path().parent() == sync_dir.parent() {
        return Ok(());
    }
    Err(Error::WrongLock { lock: lock.path().to_path_buf(), sync_dir: sync_dir.to_path_buf() })
}

#[cfg(test)]
#[expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failing assertion in a test should abort it loudly"
)]
mod tests {
    use super::*;

    /// Checked against `date -u -d @<n> '+%a, %d %b %Y %H:%M:%S GMT'`. A hand-rolled date is
    /// exactly the kind of code that is confidently wrong.
    #[test]
    fn http_dates_match_the_reference_format() {
        assert_eq!(http_date(0), "Thu, 01 Jan 1970 00:00:00 GMT");
        assert_eq!(http_date(1_000_000_000), "Sun, 09 Sep 2001 01:46:40 GMT");
        assert_eq!(http_date(1_755_000_000), "Tue, 12 Aug 2025 12:00:00 GMT");
        // A leap day: where civil-from-days goes wrong if it is going to.
        assert_eq!(http_date(1_709_164_800), "Thu, 29 Feb 2024 00:00:00 GMT");
    }

    /// The two halves must be exact inverses, or a stamped file sends back a value the server
    /// does not recognize. That is the whole point of pairing them.
    #[test]
    fn parsing_and_formatting_round_trip() {
        for seconds in [0_u64, 1_000_000_000, 1_755_000_000, 1_709_164_800, 1_787_133_475] {
            let rendered = http_date(seconds);
            assert_eq!(parse_http_date(&rendered), Some(seconds), "{rendered}");
        }
    }

    #[test]
    fn a_content_range_is_read_strictly() {
        assert_eq!(
            content_range("bytes 1000-4095/4096"),
            Some(ContentRange { first: 1000, length: Some(4096) })
        );
        assert_eq!(content_range("bytes 0-0/*"), Some(ContentRange { first: 0, length: None }));
        for bad in [
            "bytes 1000-999/4096",
            "bytes 1000-4096/4096",
            "bytes +1000-4095/4096",
            "bytes -4095/4096",
            "bytes 1000-/4096",
            "bytes */4096",
            "items 1000-4095/4096",
            "bytes 1000-4095",
            "bytes 1000-4095/4096/1",
        ] {
            assert_eq!(content_range(bad), None, "{bad:?}");
        }
    }

    /// The exact string this machine's mirror serves.
    #[test]
    fn a_real_last_modified_header_parses() {
        let parsed = parse_http_date("Tue, 18 Aug 2026 18:18:06 GMT").expect("a valid date");
        assert_eq!(http_date(parsed), "Tue, 18 Aug 2026 18:18:06 GMT");
    }

    #[test]
    fn malformed_dates_are_rejected_rather_than_guessed() {
        for bad in [
            "",
            "not a date",
            // A locale-translated date. A measurement taken under a non-English locale is
            // meaningless without this case.
            "mar., 18 aout 2026 18:18:06 GMT",
            // Obsolete formats: valid HTTP, deliberately unsupported, must not misparse.
            "Tuesday, 18-Aug-26 18:18:06 GMT",
            "Tue Aug 18 18:18:06 2026",
            // Right shape, wrong zone.
            "Tue, 18 Aug 2026 18:18:06 UTC",
            "Tue, 18 Aug 2026 25:00:00 GMT",
            "Tue, 18 Xxx 2026 18:18:06 GMT",
            // A leap second, which `http_date` cannot produce, so it would not survive a round
            // trip.
            "Tue, 18 Aug 2026 23:59:60 GMT",
            // A day the month does not have.
            "Sat, 31 Feb 2026 00:00:00 GMT",
        ] {
            assert_eq!(parse_http_date(bad), None, "{bad} was accepted");
        }
    }

    /// `DisableDownloadTimeout` removes the stall bound and nothing else.
    #[test]
    fn disable_download_timeout_removes_the_stall_bound_only() {
        let dir = tempfile::tempdir().unwrap();
        let options = |text: &str| {
            let path = dir.path().join("pacman.conf");
            std::fs::write(&path, text).unwrap();
            piko_db::config::PacmanConfig::open(&path).unwrap().options
        };
        let default = Limits::default();

        let kept = DownloadSettings::from_options(&options("[options]\n")).limits;
        assert_eq!(kept.stall_timeout, default.stall_timeout);
        assert!(kept.stall_timeout.is_some());

        let disabled =
            DownloadSettings::from_options(&options("[options]\nDisableDownloadTimeout\n")).limits;
        assert_eq!(disabled.stall_timeout, None);
        assert_eq!(disabled.timeout, default.timeout);
        assert_eq!(disabled.max_bytes, default.max_bytes);
    }

    #[test]
    fn a_repository_with_no_servers_is_refused_before_any_io() {
        let dir = tempfile::tempdir().unwrap();
        let lock = DbLock::acquire(dir.path()).unwrap();
        let error = Refresher::default()
            .refresh(
                &dir.path().join("sync"),
                &lock,
                "core",
                &[],
                None,
                Policy::for_database(Default::default()),
                false,
                &Cancel::new(),
            )
            .unwrap_err();
        assert!(matches!(error, Error::NoServers { .. }), "{error:?}");
    }

    #[test]
    fn a_lock_for_another_database_path_is_refused_before_any_io() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let lock = DbLock::acquire(other.path()).unwrap();
        let sync = dir.path().join("sync");
        let error = Refresher::default()
            .refresh(
                &sync,
                &lock,
                "core",
                &["http://127.0.0.1:9/core".to_owned()],
                None,
                Policy::for_database(Default::default()),
                false,
                &Cancel::new(),
            )
            .unwrap_err();
        assert!(matches!(error, Error::WrongLock { .. }), "{error:?}");
        assert!(!sync.exists(), "the refresh created the sync directory before refusing");
    }

    #[test]
    fn the_size_bound_fires_during_the_stream_not_after() {
        let mut source = std::io::repeat(0_u8).take(1024 * 1024);
        let mut sink = Vec::new();
        let error = stream_bounded(
            &mut source,
            &mut sink,
            Bound::Limit(4096),
            "core.db",
            &Cancel::new(),
            |_| {},
        )
        .unwrap_err();
        assert!(matches!(error, Error::TooLarge { .. }), "{error:?}");
        // The bound stopped the copy rather than letting it finish and complaining.
        assert!(sink.len() <= 64 * 1024 + 4096, "wrote {} bytes past the bound", sink.len());
    }

    #[test]
    fn a_stream_past_its_declared_size_names_the_declared_size() {
        let mut source = std::io::repeat(0_u8).take(1024 * 1024);
        let mut sink = Vec::new();
        let name = "foo-1.0.0-1-x86_64.pkg.tar.zst";
        let error = stream_bounded(
            &mut source,
            &mut sink,
            Bound::Declared(4096),
            name,
            &Cancel::new(),
            |_| {},
        )
        .unwrap_err();
        assert!(matches!(error, Error::LargerThanDeclared { declared: 4096, .. }), "{error:?}");
        assert!(sink.len() <= 64 * 1024 + 4096, "wrote {} bytes past the bound", sink.len());
    }

    /// A declared size only tightens the bound. It never lifts the ceiling, and no declared size
    /// leaves the ceiling alone.
    #[test]
    fn a_declared_size_only_tightens_the_bound() {
        assert!(matches!(Bound::package(Some(10), 100), Bound::Declared(10)));
        assert!(matches!(Bound::package(Some(100), 100), Bound::Declared(100)));
        assert!(matches!(Bound::package(Some(101), 100), Bound::Limit(100)));
        assert!(matches!(Bound::package(None, 100), Bound::Limit(100)));
    }

    #[test]
    fn a_stream_within_the_bound_is_copied_whole() {
        let mut source = std::io::Cursor::new(b"core.db contents".to_vec());
        let mut sink = Vec::new();
        stream_bounded(
            &mut source,
            &mut sink,
            Bound::Limit(1024),
            "core.db",
            &Cancel::new(),
            |_| {},
        )
        .unwrap();
        assert_eq!(sink, b"core.db contents");
    }

    #[test]
    fn a_cancelled_stream_stops_and_reports_it() {
        let mut source = std::io::repeat(0_u8).take(1024 * 1024);
        let mut sink = Vec::new();
        let cancel = Cancel::new();
        cancel.request();
        let error = stream_bounded(
            &mut source,
            &mut sink,
            Bound::Limit(1024 * 1024),
            "core.db",
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(matches!(error, Error::Cancelled), "{error:?}");
        assert!(sink.is_empty(), "nothing should have been written once already cancelled");
    }

    /// No previous database means an unconditional request.
    #[test]
    fn a_missing_database_has_no_stamp() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(local_stamp(&dir.path().join("core.db")), None);
    }

    /// The stamp is the file's mtime, and the header carries that second back unchanged.
    #[test]
    fn an_existing_database_yields_a_conditional_header() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("core.db");
        std::fs::write(&path, b"x").unwrap();
        let stamp = 1_757_000_000;
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(stamp))
            .unwrap();

        assert_eq!(local_stamp(&path), Some(stamp));
        assert_eq!(parse_http_date(&http_date(stamp)), Some(stamp));
    }

    /// `fetch` stamps the epoch when the server gave no usable date. That is no stamp, so the
    /// next request is unconditional.
    #[test]
    fn an_epoch_stamp_is_no_stamp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("core.db");
        std::fs::write(&path, b"x").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH)
            .unwrap();

        assert_eq!(local_stamp(&path), None);
    }
}
