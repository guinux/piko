//! The work behind one transaction object, on a thread of its own.
//!
//! The worker refreshes, plans and runs through `piko_txn::session`, as the CLI does. What is left
//! here is what a service does differently from a terminal: it asks its questions through signals,
//! waits for calls instead of reading a terminal, reads package files from descriptors, and sends
//! every sentence as a message.

use std::fs::File;
use std::os::unix::fs::{DirBuilderExt, FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use piko_db::compression::Format;
use piko_db::config::{DbUsage, PacmanConfig};
use piko_db::local::LocalDatabase;
use piko_db::repo::RepoDatabase;
use piko_db::resolve::IgnoreList;
use piko_db::solve::{
    Ambiguity, Expansion, GroupChoice, GroupTarget, InstallQuestions, NoCache, PlanNote, Reach,
    ResolutionNotes, SolvableId, StepDetail, Universe, describe_steps,
};
use piko_dbus::{HISTORY_COMMAND, level, outcome, phase, question, refreshed, step};
use piko_i18n::{Localize, Message};
use piko_net::{Cancel, FreshnessPolicy, Outcome};
use piko_txn::conflict::Overwrite;
use piko_txn::file_target::{self, Urls};
use piko_txn::history::{self, Query};
use piko_txn::progress::{Event, VerifyEvent};
use piko_txn::session::{
    self, Catalog, InstallRequest, Left, Observer, Overrides, RefreshObserver, RefreshRequest,
    Refusal, RemovalRequest, RepositorySet, Settings,
};
use piko_txn::{
    CacheDirSource, PackageSource, ReasonPolicy, Step, TargetKind, Transaction, TransactionPlan,
    Verified,
};

use crate::authority::Authority;
use crate::emitter::Emitter;
use crate::inhibit::{self, AwakeLock};
use crate::service::{Reservation, Service};
use crate::transaction::{Control, Phase, SharedPhase, TransactionObject};

/// The options of `Install` and `InstallFiles`.
#[derive(Clone, Debug)]
pub(crate) struct InstallOptions {
    pub(crate) needed: bool,
    /// `--asdeps`, `--asexplicit`, or neither.
    pub(crate) reasons: ReasonPolicy,
    /// Refresh the databases first, as `-Sy`.
    pub(crate) refresh: bool,
    /// The `--overwrite` patterns.
    pub(crate) overwrite: Vec<String>,
    /// `--allow-broken-links`.
    pub(crate) allow_broken_links: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct UpgradeOptions {
    /// Refresh the databases first, as `-Syu`.
    pub(crate) refresh: bool,
    /// Accept an older repository version, as `-Suu`.
    pub(crate) downgrade: bool,
    /// The `--overwrite` patterns.
    pub(crate) overwrite: Vec<String>,
    /// `--allow-broken-links`.
    pub(crate) allow_broken_links: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct RefreshOptions {
    /// Download every database whole, as `-Syy`.
    pub(crate) force: bool,
    /// Also download the file lists, as `-Fy`.
    pub(crate) files: bool,
}

/// A package file a caller passed, with the length checked before polkit was asked.
#[derive(Debug)]
pub(crate) struct PackageFile {
    pub(crate) file: File,
    /// The length when the call was checked, within `piko_dbus::MAX_FILE_SIZE`. The copy reads
    /// this many bytes and no more, whatever the file holds by then.
    pub(crate) length: u64,
}

#[derive(Debug)]
pub(crate) enum Request {
    /// Install packages: by name from the repositories, and from package files.
    Install { targets: Vec<String>, files: Vec<PackageFile>, options: InstallOptions },
    /// Remove installed packages.
    Remove { targets: Vec<String>, options: RemovalRequest },
    /// Upgrade every installed package the repositories have moved on from.
    Upgrade { options: UpgradeOptions },
    /// Undo the newest transaction that is not undone, with the `--overwrite` patterns.
    Undo { overwrite: Vec<String> },
    /// Download the repository databases again.
    Refresh { options: RefreshOptions },
}

impl Request {
    /// The line the history records for this request.
    fn command(&self) -> String {
        match self {
            Self::Install { targets, files, .. } if files.is_empty() => {
                format!("{HISTORY_COMMAND} install {}", targets.join(" "))
            }
            Self::Install { files, .. } => {
                format!("{HISTORY_COMMAND} install {} package files", files.len())
            }
            Self::Remove { targets, .. } => {
                format!("{HISTORY_COMMAND} remove {}", targets.join(" "))
            }
            Self::Upgrade { .. } => format!("{HISTORY_COMMAND} upgrade"),
            Self::Undo { .. } => format!("{HISTORY_COMMAND} undo"),
            Self::Refresh { .. } => format!("{HISTORY_COMMAND} refresh"),
        }
    }

    /// Whether a package left without a library it needs is a warning. A removal and an undo are
    /// never refused for one.
    const fn allows_broken_links(&self) -> bool {
        match self {
            Self::Install { options, .. } => options.allow_broken_links,
            Self::Upgrade { options } => options.allow_broken_links,
            Self::Undo { .. } | Self::Remove { .. } | Self::Refresh { .. } => false,
        }
    }

    /// The `--overwrite` patterns of this request: none for a removal and a refresh.
    fn overwrite(&self) -> &[String] {
        match self {
            Self::Install { options, .. } => &options.overwrite,
            Self::Upgrade { options } => &options.overwrite,
            Self::Undo { overwrite } => overwrite,
            Self::Remove { .. } | Self::Refresh { .. } => &[],
        }
    }
}

#[derive(Debug)]
pub(crate) struct Worker {
    pub(crate) service: Arc<Service>,
    /// Asked to withdraw the authentication dialog of a `Commit` once the transaction ends.
    pub(crate) authority: Arc<Authority>,
    pub(crate) connection: zbus::Connection,
    /// Ended before `Finished`, or dropped with a worker whose thread never starts.
    pub(crate) reservation: Reservation,
    pub(crate) phase: SharedPhase,
    pub(crate) control: Receiver<Control>,
    pub(crate) cancel: Cancel,
    pub(crate) emitter: Arc<Emitter>,
}

/// Why a wait ended without the call it waited for.
enum Stop {
    /// `Cancel`, a caller that left, or no call before the timeout.
    Declined,
}

/// The configuration a transaction reads, opened.
struct System {
    config: PacmanConfig,
    root: PathBuf,
    dbpath: PathBuf,
    settings: Settings,
}

impl Worker {
    /// Runs the transaction to its end, frees the service for the next one, sends `Finished`, and
    /// removes the object.
    pub(crate) fn run(self, request: &Request) {
        let outcome = guarded(&self.phase, || self.drive(request));
        // A `Commit` may still wait for polkit: a cancel, a caller that left or a plan that
        // ran out of time ended the transaction while the user was asked.
        zbus::block_on(self.authority.cancel_transaction(self.reservation.number));
        self.phase.set(Phase::Finished);
        let path = self.reservation.path.clone();
        // Before `Finished`: a caller that reads it can ask for its next transaction at once.
        let ending = self.reservation.end();
        self.emitter.finished(outcome);
        let removed = self.connection.object_server().remove::<TransactionObject, _>(path.as_str());
        // The object is gone either way once the connection closes.
        let _ = zbus::block_on(removed);
        drop(ending);
    }

    /// The transaction from `Start` to its outcome.
    fn drive(&self, request: &Request) -> &'static str {
        let timeouts = self.service.config.timeouts;
        if self.wait(timeouts.start, None, |control| matches!(control, Control::Start)).is_err() {
            return outcome::DECLINED;
        }
        let system = match self.open_system() {
            Ok(system) => system,
            Err(message) => {
                self.emitter.notice(level::ERROR, &message);
                return outcome::REFUSED;
            }
        };
        match request {
            Request::Install { targets, files, options } => {
                if options.refresh
                    && let Some(stopped) = self.refresh_first(&system)
                {
                    return stopped;
                }
                let total = files.iter().fold(0_u64, |sum, file| sum.saturating_add(file.length));
                let mut sent = None::<Instant>;
                let mut copied = |done: u64| {
                    let due = sent.is_none_or(|last| last.elapsed() >= PROGRESS_INTERVAL);
                    if due || done == total {
                        sent = Some(Instant::now());
                        self.emitter.progress(phase::COPY, "", done, total);
                    }
                };
                let dir = &self.service.config.staging;
                let staging = match Staging::copy(dir, files, &self.cancel, &mut copied) {
                    Ok(staging) => staging,
                    Err(CopyStop::Cancelled) => return outcome::DECLINED,
                    Err(CopyStop::Failed(message)) => {
                        self.emitter.notice(level::ERROR, &message);
                        return outcome::REFUSED;
                    }
                };
                let wanted = InstallRequest {
                    needed: options.needed,
                    sysupgrade: None,
                    reasons: options.reasons,
                    explain: true,
                };
                self.install(&system, targets, &staging.paths, wanted, request)
            }
            Request::Upgrade { options } => {
                if options.refresh
                    && let Some(stopped) = self.refresh_first(&system)
                {
                    return stopped;
                }
                let wanted = InstallRequest {
                    sysupgrade: Some(options.downgrade),
                    explain: true,
                    ..InstallRequest::default()
                };
                self.install(&system, &[], &[], wanted, request)
            }
            Request::Remove { targets, options } => {
                self.remove(&system, targets, *options, request)
            }
            Request::Undo { .. } => self.undo(&system, request),
            Request::Refresh { options } => self.refresh(&system, options.force, options.files),
        }
    }

    /// Waits for the call `accept` takes, ignoring the others. [`Control::Wait`] starts the
    /// `timeout` again: the caller is there, and authenticates. Nothing starts `limit` again:
    /// the wait ends there in any case.
    fn wait(
        &self,
        timeout: Duration,
        limit: Option<Instant>,
        accept: impl Fn(&Control) -> bool,
    ) -> Result<Control, Stop> {
        let mut deadline = Instant::now().checked_add(timeout);
        loop {
            let end = match (deadline, limit) {
                (Some(deadline), Some(limit)) => Some(deadline.min(limit)),
                (deadline, None) => deadline,
                (None, limit) => limit,
            };
            let left = end.map_or(timeout, |end| end.saturating_duration_since(Instant::now()));
            match self.control.recv_timeout(left) {
                Ok(Control::Cancel) => return Err(Stop::Declined),
                Ok(Control::Wait) => deadline = Instant::now().checked_add(timeout),
                Ok(control) if accept(&control) => return Ok(control),
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                    // A timeout means nobody answers. The caller cannot be told why, so the
                    // transaction is cancelled as if it had asked.
                    self.cancel.request();
                    return Err(Stop::Declined);
                }
            }
        }
    }

    /// Reads the service's `pacman.conf`, and what it decides about a transaction.
    fn open_system(&self) -> Result<System, Message> {
        let config = PacmanConfig::open(&self.service.config.pacman_conf)
            .map_err(|error| error.message())?;
        let root = config.options.root_dir.clone();
        let dbpath = config.options.db_path.clone();
        let settings = Settings::from_config(&config, &root, Overrides::default());
        Ok(System { config, root, dbpath, settings })
    }

    /// Sends `refusal` as an error, its facts and its remedies, then the options a retry can
    /// succeed with.
    fn refuse(&self, refusal: &Refusal) -> &'static str {
        self.emitter.notice(level::ERROR, &refusal.summary);
        for fact in &refusal.facts {
            self.emitter.notice(level::FACT, fact);
        }
        for remedy in &refusal.remedies {
            self.emitter.notice(level::REMEDY, remedy);
        }
        if refusal.cascade {
            self.emitter.retry_with(&[piko_dbus::option::CASCADE]);
        }
        outcome::REFUSED
    }

    /// Sends the notes of the library about a plan, which the CLI prints too.
    fn notes(&self, notes: &[PlanNote]) {
        for note in notes {
            let level = if note.is_warning { level::WARNING } else { level::NOTE };
            self.emitter.notice(level, &note.joined());
        }
    }

    /// Sends `error` as the reason the transaction stops.
    fn fail<E: std::error::Error + Localize>(&self, error: &E) -> &'static str {
        self.emitter.notice(level::ERROR, &with_cause(error));
        outcome::REFUSED
    }

    /// Sends the plan, with its details when the plan was solved, and waits for `Commit`.
    fn confirm(
        &self,
        plan: &TransactionPlan,
        details: Option<(&[StepDetail], i64)>,
        held: &[String],
        download_size: u64,
    ) -> bool {
        self.phase.set(Phase::Planned);
        if let Some((details, disk_change)) = details {
            self.emitter.plan_details(details, disk_change);
        }
        self.emitter.planned(&steps(plan), held, download_size);
        let timeouts = self.service.config.timeouts;
        let limit = Instant::now().checked_add(timeouts.confirm);
        self.wait(timeouts.answer, limit, |control| matches!(control, Control::Commit)).is_ok()
    }

    /// Refreshes every configured database, and sends `DatabaseRefreshed` for each.
    ///
    /// `COMMITTED` when every database was refreshed, `INCOMPLETE` when one was not, and `DECLINED`
    /// when a cancel stopped it before the last one.
    fn refresh(&self, system: &System, force: bool, files: bool) -> &'static str {
        // The refresh writes its line to the `LogFile`, as `piko refresh` and pacman do, and
        // records the databases it checked.
        let recording = piko_txn::history::Recording::new(
            &system.dbpath,
            Some(system.settings.log_file.clone()),
            self.service.config.zone,
        );
        let request = RefreshRequest {
            only: &[],
            files,
            force,
            freshness: FreshnessPolicy::new(std::time::SystemTime::now()),
            recording: Some(&recording),
        };
        let observer = RefreshSignals { emitter: &self.emitter };
        let report = match session::refresh(
            &system.config,
            &system.dbpath,
            request,
            &self.cancel,
            &observer,
        ) {
            Ok(report) => report,
            Err(failure) => return self.fail(&failure),
        };
        for problem in &report.problems {
            self.emitter.notice(level::WARNING, &problem.message());
        }
        let zone = self.service.config.zone;
        let date = |at: u64| {
            piko_txn::history::render_timestamp(i64::try_from(at).unwrap_or(i64::MAX), zone)
        };
        let cancelled = self.cancel.is_requested();
        let mut remedies = Vec::new();
        for database in &report.databases {
            let result = match &database.result {
                // The refresh did not reach it, so it did not fail. The history leaves it out too.
                Err(_) if cancelled => continue,
                Ok(done) => {
                    // The notes first, then the conclusion they lead to when the database in
                    // place was kept.
                    let file = database.file_name();
                    for note in &done.notes {
                        let level = if note.is_warning() { level::WARNING } else { level::NOTE };
                        self.emitter.notice(level, &note.message(&file, &date));
                    }
                    if let Some(kept) = done.kept_message(&file, &date) {
                        self.emitter.notice(level::WARNING, &kept);
                    }
                    match done.outcome {
                        Outcome::UpToDate => refreshed::UP_TO_DATE,
                        Outcome::Kept => refreshed::KEPT,
                        // `Updated`, and an outcome this version does not know: the refresh
                        // succeeded, and a database may have changed.
                        _ => refreshed::UPDATED,
                    }
                }
                Err(error) => {
                    self.emitter.notice(level::WARNING, &with_cause(error));
                    // Several databases can lack the same key: each remedy is sent once.
                    for remedy in error.remedies() {
                        if !remedies.contains(&remedy) {
                            remedies.push(remedy);
                        }
                    }
                    refreshed::FAILED
                }
            };
            self.emitter.database_refreshed(&database.file_name(), result);
        }
        for remedy in &remedies {
            self.emitter.notice(level::REMEDY, remedy);
        }
        if let Some(error) = &report.lock_not_removed {
            self.emitter.notice(level::WARNING, &with_cause(error));
        }
        refresh_outcome(report.complete(), cancelled)
    }

    /// Refreshes before an install or an upgrade. `None` to go on; the outcome to end with
    /// otherwise. pacman's `-Syu` stops when a database cannot be refreshed (`sync.c`), and so
    /// does this.
    fn refresh_first(&self, system: &System) -> Option<&'static str> {
        match self.refresh(system, false, false) {
            outcome::COMMITTED if self.cancel.is_requested() => Some(outcome::DECLINED),
            outcome::COMMITTED => None,
            stopped => Some(stopped),
        }
    }

    fn remove(
        &self,
        system: &System,
        targets: &[String],
        wanted: RemovalRequest,
        request: &Request,
    ) -> &'static str {
        let source = match CacheDirSource::new(system.settings.cache_dirs.clone()) {
            Ok(source) => source,
            Err(error) => return self.fail(&error),
        };
        let local = match LocalDatabase::open(system.dbpath.join("local")) {
            Ok(local) => local,
            Err(error) => return self.fail(&error),
        };
        let prepared =
            match session::prepare_removal(&local, targets, wanted, &system.settings.hold_pkg) {
                Ok(prepared) => prepared,
                Err(failure) => return self.refuse(&failure.refusal()),
            };
        // Before the outcome: a refusal can name a package that only a pattern selected.
        let expansions: Vec<PlanNote> = prepared.expansions.iter().map(Expansion::note).collect();
        self.notes(&expansions);
        let removable = match prepared.outcome {
            Ok(removable) => removable,
            Err(refusal) => return self.refuse(&refusal.refusal()),
        };
        if let Some(solved) = &removable.solved {
            self.notes(&solved.plan.notes(&solved.universe, Reach::NamedTargets));
        }
        if removable.transaction.steps().is_empty() {
            return outcome::NOTHING_TO_DO;
        }
        // A `nodeps` removal solves nothing, so it has no details to send.
        let details = removable.solved.as_ref().map(|solved| {
            let details = describe_steps(
                &solved.universe,
                &solved.plan,
                solved.explanation.as_ref(),
                &NoCache,
            );
            (details, solved.plan.installed_size_delta())
        });
        let details = details.as_ref().map(|(details, delta)| (details.as_slice(), *delta));
        if !self.confirm(&removable.transaction, details, &removable.held, 0) {
            return outcome::DECLINED;
        }
        // A removal only frees space, and libalpm checks none for it.
        self.execute(system, removable.transaction, &source, false, request, &[])
    }

    /// Undoes the newest transaction that is not undone. The plan comes with which transaction it
    /// is, and what does not come back.
    fn undo(&self, system: &System, request: &Request) -> &'static str {
        let settings = &system.settings;
        let zone = self.service.config.zone;
        let local = match LocalDatabase::open(system.dbpath.join("local")) {
            Ok(local) => local,
            Err(error) => return self.fail(&error),
        };
        let store = history::store::path(&system.dbpath);
        let records = match history::read(Some(&settings.log_file), Some(&store), &Query::default())
        {
            Ok(records) => records,
            Err(problem) => return self.fail(&problem),
        };
        let found =
            match session::find_undo(&records, &local, &system.root, &system.dbpath, settings) {
                Ok(found) => found,
                Err(failure) => {
                    self.fail(&failure);
                    for remedy in failure.remedies() {
                        self.emitter.notice(level::REMEDY, &remedy);
                    }
                    return outcome::REFUSED;
                }
            };
        let candidates = found.candidates();
        let prepared = match session::prepare_undo(&local, &found, &candidates, &settings.hold_pkg)
        {
            Ok(prepared) => prepared,
            Err(failure) => return self.refuse(&failure.refusal()),
        };
        let ready =
            prepared.transaction(settings).and_then(|plan| Ok((plan, prepared.source(settings)?)));
        let (plan, source) = match ready {
            Ok(ready) => ready,
            Err(error) => return self.fail(&error),
        };
        for note in found.subject(zone).into_iter().chain(found.notes(&system.root)) {
            let level = if note.is_warning { level::WARNING } else { level::NOTE };
            self.emitter.notice(level, &note.message);
        }
        self.notes(&prepared.plan.notes(&prepared.universe, Reach::NamedTargets));
        let details = describe_steps(&prepared.universe, &prepared.plan, None, &NoCache);
        let disk_change = prepared.plan.installed_size_delta();
        if !self.confirm(&plan, Some((&details, disk_change)), &prepared.held, 0) {
            return outcome::DECLINED;
        }
        self.execute(system, plan, source.as_ref(), settings.check_space, request, &[])
    }

    /// Installs `names` from the repositories and the package files at `files`, as `wanted`
    /// asks. An upgrade is an install with no target and `sysupgrade` set.
    fn install(
        &self,
        system: &System,
        names: &[String],
        files: &[PathBuf],
        wanted: InstallRequest,
        request: &Request,
    ) -> &'static str {
        let cache = match CacheDirSource::new(system.settings.cache_dirs.clone()) {
            Ok(cache) => cache,
            Err(error) => return self.fail(&error),
        };
        let local = match LocalDatabase::open(system.dbpath.join("local")) {
            Ok(local) => local,
            Err(error) => return self.fail(&error),
        };
        let RepositorySet { opened, unopened, .. } =
            RepositorySet::new(session::open_repositories(&system.config, &system.dbpath));
        let repos: Vec<(DbUsage, &RepoDatabase)> =
            opened.iter().map(|(usage, database)| (*usage, database)).collect();
        let configs: Vec<_> = system.config.registered_repositories().cloned().collect();
        let ignores = IgnoreList::new(&system.settings.ignore_pkg, &system.settings.ignore_group);
        let catalog = Catalog {
            local: &local,
            repos: &repos,
            unopened: &unopened,
            ignores: &ignores,
            configs: &configs,
        };
        // A caller's names are names, whatever they look like: a file comes as a descriptor,
        // and the service never reads a path a caller chose.
        let kinds: Vec<TargetKind> = names
            .iter()
            .map(|name| TargetKind::Name(name.clone()))
            .chain(files.iter().map(|path| TargetKind::File(path.clone())))
            .collect();
        let targets = match file_target::load_targets(
            &kinds,
            system.settings.signing.file_policies(),
            &system.settings.architecture,
            Urls::Refuse,
            &piko_txn::extract::PackageLimits::default(),
        ) {
            Ok(targets) => targets,
            Err(error) => return self.fail(&error),
        };
        // Before the plan, as libalpm warns when it loads a file. The verification names the
        // problems of the other packages.
        let mut problems_shown = Vec::new();
        for target in &targets.files {
            let name = target.candidate().name().to_string();
            for problem in target.problems() {
                self.emitter.notice(level::WARNING, &problem.message_for(&name));
            }
            problems_shown.push(name);
        }
        let candidates = targets.candidates();

        let reach =
            if wanted.sysupgrade.is_some() { Reach::WholeSystem } else { Reach::NamedTargets };
        let mut questions = Questions { worker: self, next: 1, declined: false };
        let prepared = session::prepare_install(
            catalog,
            &targets,
            &candidates,
            wanted,
            &mut questions,
            &cache,
        );
        if questions.declined {
            return outcome::DECLINED;
        }
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(failure) => return self.refuse(&failure.refusal()),
        };
        for repository in prepared.unopened {
            self.emitter.notice(level::WARNING, &repository.message());
        }
        self.notes(&prepared.plan.plan.notes(&prepared.universe, reach));
        if let Err(error) = prepared.check(&system.settings) {
            return self.fail(&error);
        }
        if prepared.plan.plan.steps().is_empty() {
            return outcome::NOTHING_TO_DO;
        }
        // Built before the plan is sent: the steps a caller confirms are the steps that run.
        // It can open the keyring, which takes no time a caller would notice.
        let plan = match prepared.transaction(&system.settings) {
            Ok(plan) => plan,
            Err(error) => return self.fail(&error),
        };
        let download_size = prepared.plan.plan.download_size();
        let details = describe_steps(
            &prepared.universe,
            &prepared.plan.plan,
            prepared.plan.explanation.as_ref(),
            &cache,
        );
        let disk_change = prepared.plan.plan.installed_size_delta();
        if !self.confirm(&plan, Some((&details, disk_change)), &[], download_size) {
            return outcome::DECLINED;
        }
        let sink = download_sink(Arc::clone(&self.emitter), download_size);
        let source = match system.settings.package_source(&plan, self.cancel.clone(), sink) {
            Ok(source) => source,
            Err(error) => return self.fail(&error),
        };
        for notice in source.download_dir().notices() {
            self.emitter.notice(level::WARNING, &notice);
        }
        let check_space = system.settings.check_space;
        self.execute(system, plan, &source, check_space, request, &problems_shown)
    }

    /// The lock that refuses a shutdown and a suspend, or `None` when logind gives none.
    fn keep_awake(&self) -> Option<AwakeLock> {
        if !self.service.config.keep_awake {
            return None;
        }
        inhibit::keep_awake(&self.connection)
            .inspect_err(|error| {
                eprintln!("piko-daemon: a shutdown can interrupt this transaction: {error}");
            })
            .ok()
    }

    /// Runs `plan` through `piko_txn::session::execute`, and names its outcome.
    fn execute(
        &self,
        system: &System,
        plan: TransactionPlan,
        source: &dyn PackageSource,
        check_space: bool,
        request: &Request,
        problems_shown: &[String],
    ) -> &'static str {
        let settings = &system.settings;
        let recording = piko_txn::history::Recording::new(
            &system.dbpath,
            Some(settings.log_file.clone()),
            self.service.config.zone,
        )
        .command(request.command());
        let transaction = Transaction::from_plan(&system.root, &system.dbpath, plan)
            .scriptlets(true)
            .hook_dirs(settings.hook_dirs.clone())
            .patterns(settings.patterns.clone())
            .recording(recording)
            .check_space(check_space)
            .ownership(self.service.config.ownership)
            .overwrite(Overwrite::from_patterns(request.overwrite().to_vec(), &system.root))
            .allow_broken_links(request.allows_broken_links())
            .cancel(self.cancel.clone());

        let mut observer = Signals { emitter: &self.emitter, hook: String::new(), problems_shown };
        let awake = self.keep_awake();
        let executed = session::execute(transaction, source, &mut observer);
        drop(awake);
        if let Some(error) = &executed.lock_not_removed {
            self.emitter.notice(level::WARNING, &with_cause(error));
        }
        match executed.outcome {
            Ok(report) => {
                self.side_effects(system, &report);
                outcome::COMMITTED
            }
            Err(stopped) => {
                // What the steps that ran left. They are not run again.
                self.side_effects(system, &stopped.report);
                if let piko_txn::Error::FileConflicts { conflicts } = &stopped.error {
                    self.emitter.file_conflicts(conflicts);
                }
                self.emitter.notice(level::ERROR, &with_cause(&stopped.error));
                for remedy in stopped.error.remedies() {
                    self.emitter.notice(level::REMEDY, &remedy);
                }
                if matches!(stopped.error, piko_txn::Error::BrokenLinks { .. }) {
                    self.emitter.retry_with(&[piko_dbus::option::ALLOW_BROKEN_LINKS]);
                }
                match stopped.left {
                    Left::Refused if self.cancel.is_requested() => outcome::DECLINED,
                    Left::Refused => outcome::REFUSED,
                    Left::Unchanged => outcome::UNCHANGED,
                    Left::Cancelled => outcome::CANCELLED,
                    Left::PartWay => outcome::PART_WAY,
                }
            }
        }
    }

    /// Sends what the steps of a commit did that the user must know, whether it completed or
    /// stopped.
    fn side_effects(&self, system: &System, report: &piko_txn::Report) {
        for run in &report.scriptlets {
            self.emitter.scriptlet_output(
                &run.package,
                run.kind.as_str(),
                run.outcome.succeeded(),
                &run.outcome.output,
            );
        }
        for warning in report.warnings() {
            self.emitter.notice(level::WARNING, &warning);
        }
        let notes = [report.stash_note(&system.root), report.modules_note(), report.stale_note()];
        for note in notes.into_iter().flatten() {
            self.emitter.notice(level::NOTE, &note);
        }
        let left = left_behind(&system.root, &report.pacnews, &report.pacsaves);
        if !left.is_empty() {
            self.emitter.pending_left(&left);
        }
        to_restart(&self.emitter, report);
    }
}

/// Sends what still runs an old version after a commit: the packages that call for a restart of the
/// system, then the services.
fn to_restart(emitter: &Emitter, report: &piko_txn::Report) {
    if !report.restart_advised.is_empty() {
        emitter.restart_advised(&report.restart_advised);
    }
    if !report.stale.services.is_empty() {
        emitter.services_stale(&report.stale.services);
    }
}

/// The `.pacnew` and `.pacsave` files a commit left, as `PendingLeft` carries them: joined onto
/// `root`, as `ListPending` names them, the `.pacnew` files first, each in step order.
fn left_behind(root: &Path, pacnews: &[PathBuf], pacsaves: &[PathBuf]) -> Vec<String> {
    pacnews
        .iter()
        .chain(pacsaves)
        .map(|path| root.join(path).to_string_lossy().into_owned())
        .collect()
}

/// Each step of `plan`, as `Planned` carries it: an action, a name and a version.
fn steps(plan: &TransactionPlan) -> Vec<(String, String, String)> {
    plan.steps()
        .iter()
        .map(|each| match each {
            Step::Install { package, .. } => (
                step::INSTALL.to_owned(),
                package.name().to_string(),
                package.version().to_string(),
            ),
            Step::Remove { entry, .. } => {
                (step::REMOVE.to_owned(), entry.name_str().to_owned(), entry.version().to_string())
            }
        })
        .collect()
}

/// The shortest time between two `Progress` signals that count the bytes of a download or a
/// copy.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// The download events of a transaction, as `Progress` signals.
///
/// A file sends its own signal when it starts and when it ends. Between them, the bytes of every
/// download are added up, and sent under an empty subject at most ten times a second, against
/// the plan's download size.
fn download_sink(
    emitter: Arc<Emitter>,
    total: u64,
) -> impl Fn(piko_net::Event) + Send + Sync + 'static {
    /// What the signals under an empty subject carry.
    struct Sum {
        received: u64,
        total: u64,
        sent: Option<Instant>,
    }
    let sum = Mutex::new(Sum { received: 0, total, sent: None });
    move |event| match event {
        piko_net::Event::Started { file, total: size, .. } => {
            emitter.download(&file, 0, size.unwrap_or(0));
        }
        // The plan's download size counts no signature.
        piko_net::Event::Progress { kind: piko_net::Kind::Signature, .. } => {}
        piko_net::Event::Progress { bytes, .. } => {
            let mut sum = sum.lock().unwrap_or_else(PoisonError::into_inner);
            sum.received = sum.received.saturating_add(bytes);
            let due = sum.sent.is_none_or(|last| last.elapsed() >= PROGRESS_INTERVAL);
            if due {
                sum.sent = Some(Instant::now());
                let (received, total) = (sum.received, sum.total);
                drop(sum);
                emitter.download("", received, total);
            }
        }
        piko_net::Event::Discarded { bytes, .. } => {
            let mut sum = sum.lock().unwrap_or_else(PoisonError::into_inner);
            sum.total = sum.total.saturating_add(bytes);
        }
        piko_net::Event::Downloaded { file, .. } => emitter.download(&file, 1, 1),
        other => {
            if let Some(notice) = other.notice() {
                emitter.notice(level::WARNING, &notice);
            }
        }
    }
}

/// The questions of an install plan, asked through `Question` and answered by `Answer`.
struct Questions<'a> {
    worker: &'a Worker,
    /// The number of the next question.
    next: u32,
    /// The caller cancelled, left, or did not answer. Every later question takes its default,
    /// and the transaction ends once the plan returns.
    declined: bool,
}

impl Questions<'_> {
    /// Asks one question, and returns the indices of the chosen `choices`, or `None` when the
    /// caller does not answer.
    fn ask(
        &mut self,
        kind: &str,
        subject: &str,
        choices: &[String],
        defaults: &[u32],
    ) -> Option<Vec<u32>> {
        if self.declined {
            return None;
        }
        let id = self.next;
        self.next = id.saturating_add(1);
        self.worker.phase.set(Phase::Asking(id));
        self.worker.emitter.question(id, kind, subject, choices, defaults);
        let timeout = self.worker.service.config.timeouts.answer;
        let answered = self.worker.wait(
            timeout,
            None,
            |control| matches!(control, Control::Answer { id: asked, .. } if *asked == id),
        );
        self.worker.phase.set(Phase::Planning);
        match answered {
            Ok(Control::Answer { choices, .. }) => Some(choices),
            Ok(_) | Err(Stop::Declined) => {
                self.declined = true;
                None
            }
        }
    }
}

/// The outcome of `drive`, or the outcome of a transaction whose worker panicked in it.
///
/// A panic is a fault of the service, which the default hook writes to its journal. The
/// transaction still ends with `Finished`, so its caller is not left waiting, and its object is
/// still removed. A panic after `Commit` may have stopped the commit part way, as the journal of
/// the transaction then records; before it, nothing has changed.
fn guarded(phase: &SharedPhase, drive: impl FnOnce() -> &'static str) -> &'static str {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(drive)).unwrap_or_else(|_| {
        if phase.get() == Phase::Running { outcome::PART_WAY } else { outcome::REFUSED }
    })
}

/// `name-version` of each package in `ids`.
fn describe(universe: &Universe<'_>, ids: &[SolvableId]) -> Vec<String> {
    ids.iter()
        .map(|id| {
            universe.get(*id).map_or_else(String::new, |package| {
                format!("{}-{}", package.name(), package.version())
            })
        })
        .collect()
}

fn every_index(choices: &[String]) -> Vec<u32> {
    (0..choices.len()).map(|index| u32::try_from(index).unwrap_or(u32::MAX)).collect()
}

/// The outcome of a refresh. A cancel that comes after the last database has nothing left to stop.
const fn refresh_outcome(complete: bool, cancelled: bool) -> &'static str {
    match (complete, cancelled) {
        (true, _) => outcome::COMMITTED,
        (false, true) => outcome::DECLINED,
        (false, false) => outcome::INCOMPLETE,
    }
}

impl InstallQuestions for Questions<'_> {
    fn resolved(&mut self, universe: &Universe<'_>, notes: &ResolutionNotes<'_>) {
        self.worker.notes(&notes.notes(universe));
    }

    fn withheld(&mut self, count: usize) {
        self.worker.notes(&[PlanNote::withheld(count)]);
    }

    fn groups(
        &mut self,
        universe: &Universe<'_>,
        groups: &[GroupTarget],
    ) -> Option<Vec<GroupChoice>> {
        let mut answers = Vec::with_capacity(groups.len());
        for group in groups {
            let choices = describe(universe, &group.members);
            let defaults = every_index(&choices);
            let chosen = match self.ask(question::GROUP, &group.name, &choices, &defaults) {
                // An index that names no member is left out.
                Some(indices) => indices
                    .iter()
                    .filter_map(|index| usize::try_from(*index).ok())
                    .filter_map(|index| group.members.get(index).copied())
                    .collect(),
                None => group.members.to_vec(),
            };
            answers.push(GroupChoice { group: group.name.clone(), chosen });
        }
        Some(answers)
    }

    fn asks_providers(&self) -> bool {
        true
    }

    fn provider(
        &mut self,
        universe: &Universe<'_>,
        question: &Ambiguity,
        relation: &str,
    ) -> SolvableId {
        let first = question.providers.first().copied().unwrap_or(question.dependent);
        let choices = describe(universe, &question.providers);
        let answer = self.ask(question::PROVIDER, relation, &choices, &[0]);
        // An answer that is not one of the providers takes the default, as `plan_install` says.
        answer
            .and_then(|indices| indices.first().copied())
            .and_then(|index| usize::try_from(index).ok())
            .and_then(|index| question.providers.get(index).copied())
            .unwrap_or(first)
    }
}

/// What `piko_txn::session::execute` reports, as `Progress` signals and the output lines of
/// the scriptlets and the hooks.
struct Signals<'a> {
    emitter: &'a Emitter,
    /// The file name of the hook that runs, which its output lines name.
    hook: String,
    /// The packages whose `.PKGINFO` problems were sent before the plan, by name.
    problems_shown: &'a [String],
}

/// The message of `error`, then its cause. The message leaves the cause to the source of the error,
/// which a caller on the bus does not have: "No space left on device" is all that tells a full disk
/// from another failure to write.
fn with_cause<E: std::error::Error + Localize>(error: &E) -> Message {
    match error.source() {
        Some(cause) => Message::new("txn-error-caused")
            .arg("error", error.message())
            .arg("cause", piko_db::printable(&piko_db::with_causes(cause))),
        None => error.message(),
    }
}

/// `value` as a `u64`, which every `usize` fits on the platforms piko builds for.
fn wide(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

impl Observer for Signals<'_> {
    fn verify(&mut self, event: VerifyEvent) {
        match event {
            VerifyEvent::PackageVerified { index, total, .. } => {
                self.emitter.progress(phase::VERIFY, "", wide(index), wide(total));
            }
            VerifyEvent::ConflictCheckStarted => self.emitter.progress(phase::CONFLICTS, "", 0, 0),
            VerifyEvent::LinkCheckStarted => self.emitter.progress(phase::LINKS, "", 0, 0),
            VerifyEvent::DiskSpaceCheckStarted => {
                self.emitter.progress(phase::DISK_SPACE, "", 0, 0);
            }
            _ => {}
        }
    }

    /// Sends what the disk-space estimate could not measure, the files destroyed with no copy, the
    /// packages left without a library, and the `.PKGINFO` problems of the packages not named
    /// before the plan.
    fn verified(&mut self, transaction: &Transaction<Verified<'_>>) {
        for problem in transaction.space_problems() {
            self.emitter.notice(level::WARNING, &problem.message());
        }
        for problem in transaction.stash_problems() {
            self.emitter.notice(level::WARNING, &problem.message());
        }
        for problem in transaction.link_problems() {
            self.emitter.notice(level::WARNING, &problem.message());
        }
        for (package, problems) in transaction.package_problems() {
            if self.problems_shown.iter().any(|name| name == package) {
                continue;
            }
            for problem in &problems {
                self.emitter.notice(level::WARNING, &problem.message_for(package));
            }
        }
    }

    fn commit(&mut self, event: Event<'_>) {
        match event {
            Event::StepStarted { index, total, step, .. } => {
                let subject = match step {
                    Step::Install { package, .. } => package.name().to_string(),
                    Step::Remove { entry, .. } => entry.name_str().to_owned(),
                };
                self.emitter.progress(phase::COMMIT, &subject, wide(index), wide(total));
            }
            Event::FlushStarted { steps } => {
                self.emitter.progress(phase::SYNC, "", 0, wide(steps));
            }
            Event::HooksStarted { total } => {
                self.emitter.progress(phase::HOOKS, "", 0, wide(total));
            }
            Event::HookStarted { index, total, name, description } => {
                self.hook = name.to_owned();
                let subject = description.unwrap_or(name);
                self.emitter.progress(phase::HOOKS, subject, wide(index), wide(total));
            }
            Event::HookOutputLine { line, .. } => self.emitter.hook_line(&self.hook, line),
            Event::ScriptletOutputLine { package, kind, line } => {
                self.emitter.scriptlet_line(package, kind.as_str(), line);
            }
            _ => {}
        }
    }
}

/// The download events of a refresh, as `Progress` signals: one when a file starts, with its
/// size when the server gave it, and one when it ends.
struct RefreshSignals<'a> {
    emitter: &'a Emitter,
}

impl RefreshObserver for RefreshSignals<'_> {
    fn event(&self, _index: usize, event: piko_net::Event) {
        match event {
            piko_net::Event::Started { file, total, .. } => {
                self.emitter.download(&file, 0, total.unwrap_or(0));
            }
            piko_net::Event::Downloaded { file, .. } => self.emitter.download(&file, 1, 1),
            other => {
                if let Some(notice) = other.notice() {
                    self.emitter.notice(level::WARNING, &notice);
                }
            }
        }
    }
}

/// Why the copy of the package files stopped.
#[derive(Debug)]
enum CopyStop {
    /// The transaction was cancelled: by its caller, by the caller's departure, or by a
    /// terminate request.
    Cancelled,
    /// The copy failed, for this reason.
    Failed(Message),
}

impl From<Message> for CopyStop {
    fn from(message: Message) -> Self {
        Self::Failed(message)
    }
}

/// The package files of one transaction, copied into a directory only root can write.
///
/// The copy is what the service reads. A caller that still holds the file cannot change it
/// between the check and the install, and the service never opens a path a caller chose. The
/// directory is removed when this is dropped.
///
/// The directory is on a disk, not on a `tmpfs` such as `/run`: 16 files of up to 16 GiB each
/// would otherwise be held in memory, and a full `/run` stops systemd, logind and the bus from
/// working.
struct Staging {
    dir: Option<PathBuf>,
    paths: Vec<PathBuf>,
}

impl Staging {
    /// Copies each of `files` into `dir`, and names each copy by the compression its first
    /// bytes show, as a package file is named.
    ///
    /// One transaction runs at a time, so `dir` holds only what a process that was killed left
    /// behind: it is removed first, then created again with mode 0700. The copies must fit the
    /// free space of its filesystem.
    ///
    /// The files can hold up to `piko_dbus::MAX_FILES` times `piko_dbus::MAX_FILE_SIZE` bytes,
    /// so `cancel` is checked before each block: a cancel stops the copy within one block, and
    /// the directory is removed. `copied` is told the bytes of every file copied so far, after
    /// each block.
    fn copy(
        dir: &Path,
        files: &[PackageFile],
        cancel: &Cancel,
        copied: &mut dyn FnMut(u64),
    ) -> Result<Self, CopyStop> {
        if files.is_empty() {
            return Ok(Self { dir: None, paths: Vec::new() });
        }
        let dir_error = |action, source| {
            piko_db_write::Error::Io { path: dir.to_path_buf(), action, source }.message()
        };
        remove_copies(dir).map_err(|source| dir_error(piko_db_write::IoAction::Remove, source))?;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(|source| dir_error(piko_db_write::IoAction::CreateDir, source))?;
        // Built before the check, so a refusal removes the directory too.
        let mut staging = Self { dir: Some(dir.to_path_buf()), paths: Vec::new() };
        piko_txn::space::check_download(dir, files.iter().map(|file| file.length))
            .map_err(|error| error.message())?;
        let mut done = 0_u64;
        for (index, file) in files.iter().enumerate() {
            let mut add = |bytes: u64| {
                done = done.saturating_add(bytes);
                copied(done);
            };
            staging.paths.push(copy_one(dir, index, file, cancel, &mut add)?);
        }
        Ok(staging)
    }
}

/// Removes the copies in `dir` that a killed service left behind: up to `piko_dbus::MAX_FILES` times
/// `piko_dbus::MAX_FILE_SIZE` bytes, which nothing else removes until the next copy.
///
/// # Errors
///
/// Why the directory cannot be removed. One that is not there is not an error.
pub(crate) fn remove_copies(dir: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(dir) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if let Some(dir) = &self.dir {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// Copies the first `file.length` bytes of `file`, the length the call checked, to
/// `<dir>/<index>.<suffix>`.
///
/// The copy reads at explicit offsets, so the descriptor's position, which the caller shares,
/// is left alone. A file that grew since the check is copied up to the checked length, and the
/// package it then holds is refused when it is read. A file that shrinks while it is copied is
/// refused. A cancel stops the copy before the next block. `copied` is told the bytes of each
/// block once it is written.
fn copy_one(
    dir: &Path,
    index: usize,
    file: &PackageFile,
    cancel: &Cancel,
    copied: &mut dyn FnMut(u64),
) -> Result<PathBuf, CopyStop> {
    let partial = dir.join(format!("{index}.part"));
    let write_error = |action, source| {
        piko_db_write::Error::Io { path: partial.clone(), action, source }.message()
    };
    let read_error = |source| {
        piko_db::Error::Io {
            path: PathBuf::from(format!("package file {index}")),
            action: piko_db::IoAction::Read,
            source,
        }
        .message()
    };
    let length = file.length;
    let mut copy = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&partial)
        .map_err(|source| write_error(piko_db_write::IoAction::Create, source))?;
    let mut buffer = vec![0_u8; 64 * 1024];
    let mut offset = 0_u64;
    while offset < length {
        if cancel.is_requested() {
            return Err(CopyStop::Cancelled);
        }
        let wanted =
            usize::try_from(length.saturating_sub(offset)).unwrap_or(usize::MAX).min(buffer.len());
        let Some(chunk) = buffer.get_mut(..wanted) else { break };
        let read = file.file.read_at(chunk, offset).map_err(read_error)?;
        if read == 0 {
            return Err(read_error(std::io::Error::from(std::io::ErrorKind::UnexpectedEof)).into());
        }
        let Some(written) = chunk.get(..read) else { break };
        std::io::Write::write_all(&mut copy, written)
            .map_err(|source| write_error(piko_db_write::IoAction::Write, source))?;
        let read = u64::try_from(read).unwrap_or(u64::MAX);
        offset = offset.saturating_add(read);
        copied(read);
    }
    copy.sync_all().map_err(|source| write_error(piko_db_write::IoAction::Sync, source))?;
    drop(copy);

    let mut reopened = File::open(&partial).map_err(read_error)?;
    let suffix = match piko_db::compression::sniff_file(&mut reopened).map_err(read_error)? {
        Ok(Format::Zstd) => "pkg.tar.zst",
        Ok(Format::Gzip) => "pkg.tar.gz",
        Ok(Format::Xz) => "pkg.tar.xz",
        Ok(Format::Uncompressed) => "pkg.tar",
        Err(unsupported) => return Err(unsupported.message().into()),
    };
    let named = dir.join(format!("{index}.{suffix}"));
    std::fs::rename(&partial, &named)
        .map_err(|source| write_error(piko_db_write::IoAction::Rename, source))?;
    Ok(named)
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;
    use crate::tests::{Guard, connect, next, unused_service};

    /// A pending file is named as `ListPending` names it: under the root, the `.pacnew` files
    /// first.
    #[test]
    fn the_files_a_commit_left_are_named_under_the_root() {
        let left = left_behind(
            Path::new("/mnt"),
            &[PathBuf::from("etc/a.conf.pacnew")],
            &[PathBuf::from("etc/b.conf.pacsave")],
        );
        assert_eq!(left, ["/mnt/etc/a.conf.pacnew", "/mnt/etc/b.conf.pacsave"]);
    }

    #[test]
    fn a_cancel_does_not_undo_a_refresh_that_is_complete() {
        assert_eq!(refresh_outcome(true, false), outcome::COMMITTED);
        assert_eq!(refresh_outcome(true, true), outcome::COMMITTED);
        assert_eq!(refresh_outcome(false, true), outcome::DECLINED);
        assert_eq!(refresh_outcome(false, false), outcome::INCOMPLETE);
    }

    /// Each list has its signal, and an empty one has none.
    #[test]
    fn what_calls_for_a_restart_is_sent_to_the_caller() {
        let _guard = Guard::new();
        let (server, client) = connect(true, unused_service());
        let path = "/org/manjaro/Piko1/Transaction/1";
        let emitter = Emitter::new(&server, path, None).unwrap();
        let (mut packages, mut services) = zbus::block_on(async {
            let transaction = piko_dbus::TransactionProxy::builder(&client).path(path);
            let transaction = transaction.build().await.unwrap();
            let packages = transaction.receive_restart_advised().await.unwrap();
            (packages, transaction.receive_services_stale().await.unwrap())
        });

        let mut report = piko_txn::Report::default();
        to_restart(&emitter, &report);
        report.restart_advised = vec!["linux".to_owned()];
        report.stale.services = vec!["sshd.service".to_owned()];
        to_restart(&emitter, &report);

        zbus::block_on(async {
            assert_eq!(next(&mut packages).await.args().unwrap().packages, ["linux"]);
            assert_eq!(next(&mut services).await.args().unwrap().services, ["sshd.service"]);
        });
    }

    /// The sum of a download never passes the total it is sent against: bytes thrown away grow the
    /// total, and a signature, which the plan does not count, is left out.
    #[test]
    fn the_download_sum_stays_within_its_total() {
        use piko_net::{Event, Kind};

        let _guard = Guard::new();
        let (server, client) = connect(true, unused_service());
        let path = "/org/manjaro/Piko1/Transaction/1";
        let emitter = Arc::new(Emitter::new(&server, path, None).unwrap());
        let mut progress = zbus::block_on(async {
            let transaction = piko_dbus::TransactionProxy::builder(&client).path(path);
            transaction.build().await.unwrap().receive_progress().await.unwrap()
        });

        let sink = download_sink(emitter, 100);
        sink(Event::Discarded { kind: Kind::Package, bytes: 40 });
        sink(Event::Progress { kind: Kind::Signature, bytes: 7 });
        sink(Event::Progress { kind: Kind::Package, bytes: 140 });

        zbus::block_on(async {
            let signal = next(&mut progress).await;
            let args = signal.args().unwrap();
            assert_eq!((args.done, args.total), (140, 140));
        });
    }

    /// The copy holds the length the call checked, even when the file grew since, and goes
    /// into a directory of its own, made again with mode 0700 over what a killed process left.
    #[test]
    fn a_copy_reads_the_checked_length_into_a_fresh_private_directory() {
        use std::os::unix::fs::PermissionsExt as _;

        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path().join("staging");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("left-behind"), b"old").unwrap();

        // A zstd frame's magic number, then more than the call checked.
        let mut bytes = vec![0x28, 0xb5, 0x2f, 0xfd];
        bytes.extend([7_u8; 100]);
        let source = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(source.path(), &bytes).unwrap();
        let file = PackageFile { file: File::open(source.path()).unwrap(), length: 10 };

        let mut copied = Vec::new();
        let staging =
            Staging::copy(&dir, &[file], &Cancel::new(), &mut |done| copied.push(done)).unwrap();
        assert_eq!(copied, [10], "the copy reports the bytes it copied");
        assert!(!dir.join("left-behind").exists());
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        assert_eq!(staging.paths, [dir.join("0.pkg.tar.zst")]);
        let copied = std::fs::read(staging.paths.first().unwrap()).unwrap();
        assert_eq!(copied, bytes.get(..10).unwrap());
        drop(staging);
        assert!(!dir.exists());
        assert!(remove_copies(&dir).is_ok(), "nothing left behind is not an error");
    }

    /// A cancel stops the copy before its next block, and removes the directory.
    #[test]
    fn a_cancelled_copy_stops_and_leaves_nothing() {
        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path().join("staging");
        let source = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(source.path(), [0x28, 0xb5, 0x2f, 0xfd, 7, 7]).unwrap();
        let file = PackageFile { file: File::open(source.path()).unwrap(), length: 6 };
        let cancel = Cancel::new();
        cancel.request();

        let stopped = Staging::copy(&dir, &[file], &cancel, &mut drop).map(|_| ()).unwrap_err();
        assert!(matches!(stopped, CopyStop::Cancelled), "{stopped:?}");
        assert!(!dir.exists());
    }

    /// A worker that panics still ends its transaction with an outcome: the system changed
    /// nothing before `Commit`, and may have changed part way after it.
    #[test]
    #[expect(clippy::panic, reason = "the test stands for a fault of the worker")]
    fn a_worker_that_panics_still_ends_its_transaction() {
        let phase = SharedPhase::new();
        assert_eq!(guarded(&phase, || outcome::COMMITTED), outcome::COMMITTED);
        phase.set(Phase::Planned);
        assert_eq!(guarded(&phase, || panic!("a fault while planning")), outcome::REFUSED);
        phase.set(Phase::Running);
        assert_eq!(guarded(&phase, || panic!("a fault while committing")), outcome::PART_WAY);
    }

    /// The library counts the packages it verified from one, so the last one is the total.
    #[test]
    fn the_last_verified_package_is_the_total() {
        let _guard = Guard::new();
        let (server, client) = connect(true, unused_service());
        let emitter = Emitter::new(&server, "/org/manjaro/Piko1/Transaction/1", None).unwrap();
        let mut stream = zbus::MessageStream::from(&client);
        let mut signals = Signals { emitter: &emitter, hook: String::new(), problems_shown: &[] };

        signals.verify(VerifyEvent::PackageVerified { index: 2, total: 2 });

        zbus::block_on(async {
            let verified = next(&mut stream).await.unwrap();
            let body: (String, String, u64, u64) = verified.body().deserialize().unwrap();
            assert_eq!(body, (phase::VERIFY.into(), String::new(), 2, 2));
        });
    }

    #[test]
    fn an_error_is_sent_with_its_cause() {
        let error = piko_txn::Error::Download(piko_net::Error::Io {
            path: "foo.pkg.tar.zst".into(),
            action: piko_net::IoAction::WriteDownload,
            source: std::io::Error::from(std::io::ErrorKind::StorageFull),
        });
        let sent = Message::new("txn-error-caused")
            .arg("error", error.message())
            .arg("cause", std::io::Error::from(std::io::ErrorKind::StorageFull).to_string());
        assert_eq!(with_cause(&error), sent);
        assert_eq!(with_cause(&piko_net::Error::Cancelled), piko_net::Error::Cancelled.message());
    }

    /// The flush of a group of installs is a phase of its own, with the number of packages.
    #[test]
    fn a_flush_is_sent_as_a_phase() {
        let _guard = Guard::new();
        let (server, client) = connect(true, unused_service());
        let emitter = Emitter::new(&server, "/org/manjaro/Piko1/Transaction/1", None).unwrap();
        let mut stream = zbus::MessageStream::from(&client);
        let mut signals = Signals { emitter: &emitter, hook: String::new(), problems_shown: &[] };

        signals.commit(Event::FlushStarted { steps: 3 });

        zbus::block_on(async {
            let flush = next(&mut stream).await.unwrap();
            assert_eq!(flush.header().member().unwrap().as_str(), "Progress");
            let body: (String, String, u64, u64) = flush.body().deserialize().unwrap();
            assert_eq!(body, (phase::SYNC.into(), String::new(), 0, 3));
        });
    }

    /// Each line a scriptlet or a hook prints reaches the caller as it is printed, and each
    /// hook is named by its description as it starts.
    #[test]
    fn the_output_of_scriptlets_and_hooks_is_sent_line_by_line() {
        let _guard = Guard::new();
        let (server, client) = connect(true, unused_service());
        let emitter = Emitter::new(&server, "/org/manjaro/Piko1/Transaction/1", None).unwrap();
        let mut stream = zbus::MessageStream::from(&client);
        let mut signals = Signals { emitter: &emitter, hook: String::new(), problems_shown: &[] };

        signals.commit(Event::ScriptletOutputLine {
            package: "foo",
            kind: piko_txn::scriptlet::Kind::PostInstall,
            line: "updating the cache",
        });
        signals.commit(Event::HookStarted {
            index: 0,
            total: 1,
            name: "30-cache.hook",
            description: Some("Updating the cache..."),
        });
        signals.commit(Event::HookOutputLine { index: 0, total: 1, line: "done" });

        zbus::block_on(async {
            let scriptlet = next(&mut stream).await.unwrap();
            assert_eq!(scriptlet.header().member().unwrap().as_str(), "ScriptletLine");
            let body: (String, String, String) = scriptlet.body().deserialize().unwrap();
            assert_eq!(body, ("foo".into(), "post_install".into(), "updating the cache".into()));

            let started = next(&mut stream).await.unwrap();
            let body: (String, String, u64, u64) = started.body().deserialize().unwrap();
            assert_eq!(body, (phase::HOOKS.into(), "Updating the cache...".into(), 0, 1));

            let line = next(&mut stream).await.unwrap();
            assert_eq!(line.header().member().unwrap().as_str(), "HookLine");
            let body: (String, String) = line.body().deserialize().unwrap();
            assert_eq!(body, ("30-cache.hook".into(), "done".into()));
        });
    }
}
