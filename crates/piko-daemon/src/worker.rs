//! The work behind one transaction object, on a thread of its own.
//!
//! The worker refreshes through `piko_txn::session::refresh`, plans through
//! `piko_txn::session::prepare_install` and `prepare_removal`, and runs through
//! `piko_txn::session::execute`, as the CLI does. What is left here is what a service does
//! differently from a terminal: it asks its questions through signals, waits for calls instead
//! of reading a terminal, reads package files from descriptors, and sends every sentence as a
//! message.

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
use piko_db::solve::{Ambiguity, GroupChoice, GroupTarget, InstallQuestions, SolvableId, Universe};
use piko_dbus::{level, outcome, phase, question, refreshed, step};
use piko_i18n::{Localize, Message};
use piko_net::{Cancel, FreshnessPolicy, Outcome};
use piko_txn::file_target::{self, Urls};
use piko_txn::progress::{Event, VerifyEvent};
use piko_txn::session::{
    self, Catalog, InstallRequest, Left, Observer, Overrides, RefreshObserver, RefreshRequest,
    Refusal, RemovalRequest, Settings,
};
use piko_txn::{
    CacheDirSource, PackageSource, ReasonPolicy, Step, TargetKind, Transaction, TransactionPlan,
};

use crate::emitter::Emitter;
use crate::service::{Reservation, Service};
use crate::transaction::{Control, Phase, SharedPhase, TransactionObject};

/// The options of `Install` and `InstallFiles`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct InstallOptions {
    /// `--needed`.
    pub(crate) needed: bool,
    /// `--asdeps`, `--asexplicit`, or neither.
    pub(crate) reasons: ReasonPolicy,
    /// Refresh the databases first, as `-Sy`.
    pub(crate) refresh: bool,
}

/// The options of `Upgrade`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct UpgradeOptions {
    /// Refresh the databases first, as `-Syu`.
    pub(crate) refresh: bool,
    /// Accept an older repository version, as `-Suu`.
    pub(crate) downgrade: bool,
}

/// The options of `Refresh`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RefreshOptions {
    /// Download every database whole, as `-Syy`.
    pub(crate) force: bool,
    /// Also download the file lists, as `-Fy`.
    pub(crate) files: bool,
}

/// What the caller asked for.
#[derive(Debug)]
pub(crate) enum Request {
    /// Install packages: by name from the repositories, and from package files.
    Install { targets: Vec<String>, files: Vec<File>, options: InstallOptions },
    /// Remove installed packages.
    Remove { targets: Vec<String>, options: RemovalRequest },
    /// Upgrade every installed package the repositories have moved on from.
    Upgrade { options: UpgradeOptions },
    /// Download the repository databases again.
    Refresh { options: RefreshOptions },
}

impl Request {
    /// The line the history records for this request.
    fn command(&self) -> String {
        match self {
            Self::Install { targets, files, .. } if files.is_empty() => {
                format!("piko-daemon install {}", targets.join(" "))
            }
            Self::Install { files, .. } => {
                format!("piko-daemon install {} package files", files.len())
            }
            Self::Remove { targets, .. } => format!("piko-daemon remove {}", targets.join(" ")),
            Self::Upgrade { .. } => "piko-daemon upgrade".to_owned(),
            Self::Refresh { .. } => "piko-daemon refresh".to_owned(),
        }
    }
}

/// One transaction's worker.
#[derive(Debug)]
pub(crate) struct Worker {
    pub(crate) service: Arc<Service>,
    pub(crate) connection: zbus::Connection,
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
    /// Runs the transaction to its end, sends `Finished`, removes the object, and frees the
    /// service for the next one.
    pub(crate) fn run(self, request: &Request) {
        let outcome = self.drive(request);
        self.phase.set(Phase::Finished);
        self.emitter.finished(outcome);
        let removed = self
            .connection
            .object_server()
            .remove::<TransactionObject, _>(self.reservation.path.as_str());
        // The object is gone either way once the connection closes.
        let _ = zbus::block_on(removed);
        self.service.release(self.reservation.number);
    }

    /// The transaction from `Start` to its outcome.
    fn drive(&self, request: &Request) -> &'static str {
        let timeouts = self.service.config.timeouts;
        if self.wait(timeouts.start, |control| matches!(control, Control::Start)).is_err() {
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
                let staging = match Staging::copy(&self.staging_dir(), files) {
                    Ok(staging) => staging,
                    Err(message) => {
                        self.emitter.notice(level::ERROR, &message);
                        return outcome::REFUSED;
                    }
                };
                let wanted = InstallRequest {
                    needed: options.needed,
                    sysupgrade: None,
                    reasons: options.reasons,
                    explain: false,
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
                    ..InstallRequest::default()
                };
                self.install(&system, &[], &[], wanted, request)
            }
            Request::Remove { targets, options } => {
                self.remove(&system, targets, *options, request)
            }
            Request::Refresh { options } => self.refresh(&system, options.force, options.files),
        }
    }

    /// Where this transaction copies the package files it is given.
    fn staging_dir(&self) -> PathBuf {
        self.service.config.staging.join(self.reservation.number.to_string())
    }

    /// Waits for the call `accept` takes, ignoring the others.
    fn wait(&self, timeout: Duration, accept: impl Fn(&Control) -> bool) -> Result<Control, Stop> {
        let deadline = Instant::now().checked_add(timeout);
        loop {
            let left = deadline
                .map_or(timeout, |deadline| deadline.saturating_duration_since(Instant::now()));
            match self.control.recv_timeout(left) {
                Ok(Control::Cancel) => return Err(Stop::Declined),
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

    /// Sends `refusal` as an error, its facts and its remedies.
    fn refuse(&self, refusal: &Refusal) -> &'static str {
        self.emitter.notice(level::ERROR, &refusal.summary);
        for fact in &refusal.facts {
            self.emitter.notice(level::FACT, fact);
        }
        for remedy in &refusal.remedies {
            self.emitter.notice(level::REMEDY, remedy);
        }
        outcome::REFUSED
    }

    /// Sends `error` as the reason the transaction stops.
    fn fail(&self, error: &impl Localize) -> &'static str {
        self.emitter.notice(level::ERROR, &error.message());
        outcome::REFUSED
    }

    /// Sends the plan, and waits for `Commit`.
    fn confirm(&self, plan: &TransactionPlan, held: &[String], download_size: u64) -> bool {
        self.phase.set(Phase::Planned);
        self.emitter.planned(&steps(plan), held, download_size);
        self.wait(self.service.config.timeouts.answer, |control| matches!(control, Control::Commit))
            .is_ok()
    }

    /// Refreshes every configured database, and sends `DatabaseRefreshed` for each.
    ///
    /// `COMMITTED` when every database was refreshed, `INCOMPLETE` when one was not.
    fn refresh(&self, system: &System, force: bool, files: bool) -> &'static str {
        let request = RefreshRequest {
            only: &[],
            files,
            force,
            freshness: FreshnessPolicy::new(std::time::SystemTime::now()),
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
        for database in &report.databases {
            let result = match &database.result {
                Ok(done) => match done.outcome {
                    Outcome::UpToDate => refreshed::UP_TO_DATE,
                    Outcome::Kept => refreshed::KEPT,
                    // `Updated`, and an outcome this version does not know: the refresh
                    // succeeded, and a database may have changed.
                    _ => refreshed::UPDATED,
                },
                Err(error) => {
                    self.emitter.notice(level::WARNING, &error.message());
                    refreshed::FAILED
                }
            };
            self.emitter.database_refreshed(&database.file_name(), result);
        }
        if let Some(error) = &report.lock_not_removed {
            self.emitter.notice(level::WARNING, &error.message());
        }
        if self.cancel.is_requested() {
            return outcome::DECLINED;
        }
        if report.complete() { outcome::COMMITTED } else { outcome::INCOMPLETE }
    }

    /// Refreshes before an install or an upgrade. `None` to go on; the outcome to end with
    /// otherwise. pacman's `-Syu` stops when a database cannot be refreshed (`sync.c`), and so
    /// does this.
    fn refresh_first(&self, system: &System) -> Option<&'static str> {
        match self.refresh(system, false, false) {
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
        let removable = match prepared.outcome {
            Ok(removable) => removable,
            Err(refusal) => return self.refuse(&refusal.refusal()),
        };
        if removable.transaction.steps().is_empty() {
            return outcome::NOTHING_TO_DO;
        }
        if !self.confirm(&removable.transaction, &removable.held, 0) {
            return outcome::DECLINED;
        }
        // A removal only frees space, and libalpm checks none for it.
        self.execute(system, removable.transaction, &source, false, request)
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
        let mut opened = Vec::new();
        for opening in session::open_repositories(&system.config, &system.dbpath) {
            match opening.database {
                Ok(database) => opened.push((opening.usage, database)),
                // pacman goes on without a repository it cannot open, and says so.
                Err(error) => self.emitter.notice(level::WARNING, &error.message()),
            }
        }
        let repos: Vec<(DbUsage, &RepoDatabase)> =
            opened.iter().map(|(usage, database)| (*usage, database)).collect();
        let configs: Vec<_> = system.config.registered_repositories().cloned().collect();
        let ignores = IgnoreList::new(&system.settings.ignore_pkg, &system.settings.ignore_group);
        let catalog =
            Catalog { local: &local, repos: &repos, ignores: &ignores, configs: &configs };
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
        let candidates = targets.candidates();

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
        if !self.confirm(&plan, &[], download_size) {
            return outcome::DECLINED;
        }
        let sink = download_sink(Arc::clone(&self.emitter), download_size);
        let source = match system.settings.package_source(&plan, self.cancel.clone(), sink) {
            Ok(source) => source,
            Err(error) => return self.fail(&error),
        };
        self.execute(system, plan, &source, system.settings.check_space, request)
    }

    /// Runs `plan` through `piko_txn::session::execute`, and names its outcome.
    fn execute(
        &self,
        system: &System,
        plan: TransactionPlan,
        source: &dyn PackageSource,
        check_space: bool,
        request: &Request,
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
            .cancel(self.cancel.clone());

        let mut observer = Signals { emitter: &self.emitter };
        let executed = session::execute(transaction, source, &mut observer);
        if let Some(error) = &executed.lock_not_removed {
            self.emitter.notice(level::WARNING, &error.message());
        }
        match executed.outcome {
            Ok(report) => {
                for run in &report.scriptlets {
                    self.emitter.scriptlet_output(
                        &run.package,
                        run.kind.as_str(),
                        run.outcome.succeeded(),
                        &run.outcome.output,
                    );
                }
                outcome::COMMITTED
            }
            Err(stopped) => {
                self.emitter.notice(level::ERROR, &stopped.error.message());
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

/// The download events of a transaction, as `Progress` signals.
///
/// A file sends its own signal when it starts and when it ends. Between them, the bytes of every
/// download are added up, and sent under an empty subject at most ten times a second, against
/// the plan's download size.
fn download_sink(
    emitter: Arc<Emitter>,
    total: u64,
) -> impl Fn(piko_net::Event) + Send + Sync + 'static {
    const INTERVAL: Duration = Duration::from_millis(100);
    let received = Mutex::new((0_u64, None::<Instant>));
    move |event| match event {
        piko_net::Event::Started { file, total: size, .. } => {
            emitter.download(&file, 0, size.unwrap_or(0));
        }
        piko_net::Event::Progress { bytes, .. } => {
            let mut state = received.lock().unwrap_or_else(PoisonError::into_inner);
            state.0 = state.0.saturating_add(bytes);
            let due = state.1.is_none_or(|last| last.elapsed() >= INTERVAL);
            if due {
                state.1 = Some(Instant::now());
                let sum = state.0;
                drop(state);
                emitter.download("", sum, total);
            }
        }
        piko_net::Event::Downloaded { file, .. } => emitter.download(&file, 1, 1),
        _ => {}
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

/// Every index of `choices`, in order.
fn every_index(choices: &[String]) -> Vec<u32> {
    (0..choices.len()).map(|index| u32::try_from(index).unwrap_or(u32::MAX)).collect()
}

impl InstallQuestions for Questions<'_> {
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

/// What `piko_txn::session::execute` reports, as `Progress` signals.
struct Signals<'a> {
    emitter: &'a Emitter,
}

/// `value` as a `u64`, which every `usize` fits on the platforms piko builds for.
fn wide(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

impl Observer for Signals<'_> {
    fn verify(&mut self, event: VerifyEvent) {
        match event {
            VerifyEvent::PackageVerified { index, total, .. } => {
                self.emitter.progress(
                    phase::VERIFY,
                    "",
                    wide(index.saturating_add(1)),
                    wide(total),
                );
            }
            VerifyEvent::ConflictCheckStarted => self.emitter.progress(phase::CONFLICTS, "", 0, 0),
            VerifyEvent::DiskSpaceCheckStarted => {
                self.emitter.progress(phase::DISK_SPACE, "", 0, 0);
            }
            _ => {}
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
            Event::HooksStarted { total } => {
                self.emitter.progress(phase::HOOKS, "", 0, wide(total))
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
            _ => {}
        }
    }
}

/// The package files of one transaction, copied into a directory only root can write.
///
/// The copy is what the service reads. A caller that still holds the file cannot change it
/// between the check and the install, and the service never opens a path a caller chose. The
/// directory is removed when this is dropped.
struct Staging {
    dir: Option<PathBuf>,
    paths: Vec<PathBuf>,
}

impl Staging {
    /// Copies each of `files` into `dir`, which is created with mode 0700, and names each copy
    /// by the compression its first bytes show, as a package file is named.
    fn copy(dir: &Path, files: &[File]) -> Result<Self, Message> {
        if files.is_empty() {
            return Ok(Self { dir: None, paths: Vec::new() });
        }
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(|source| {
            piko_db_write::Error::Io {
                path: dir.to_path_buf(),
                action: piko_db_write::IoAction::CreateDir,
                source,
            }
            .message()
        })?;
        let mut staging = Self { dir: Some(dir.to_path_buf()), paths: Vec::new() };
        for (index, file) in files.iter().enumerate() {
            staging.paths.push(copy_one(dir, index, file)?);
        }
        Ok(staging)
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if let Some(dir) = &self.dir {
            // The directory is below the service's own runtime directory, which systemd
            // removes when the service stops.
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// Copies `file`, as long as it was when the call checked it, to `<dir>/<index>.<suffix>`.
///
/// The copy reads at explicit offsets, so the descriptor's position, which the caller shares,
/// is left alone. A file that shrinks while it is copied is refused.
fn copy_one(dir: &Path, index: usize, file: &File) -> Result<PathBuf, Message> {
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
    let length = file.metadata().map_err(read_error)?.len();
    let mut copy = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&partial)
        .map_err(|source| write_error(piko_db_write::IoAction::Create, source))?;
    let mut buffer = vec![0_u8; 64 * 1024];
    let mut offset = 0_u64;
    while offset < length {
        let wanted =
            usize::try_from(length.saturating_sub(offset)).unwrap_or(usize::MAX).min(buffer.len());
        let Some(chunk) = buffer.get_mut(..wanted) else { break };
        let read = file.read_at(chunk, offset).map_err(read_error)?;
        if read == 0 {
            return Err(read_error(std::io::Error::from(std::io::ErrorKind::UnexpectedEof)));
        }
        let Some(written) = chunk.get(..read) else { break };
        std::io::Write::write_all(&mut copy, written)
            .map_err(|source| write_error(piko_db_write::IoAction::Write, source))?;
        offset = offset.saturating_add(u64::try_from(read).unwrap_or(u64::MAX));
    }
    copy.sync_all().map_err(|source| write_error(piko_db_write::IoAction::Sync, source))?;
    drop(copy);

    let mut reopened = File::open(&partial).map_err(read_error)?;
    let suffix = match piko_db::compression::sniff_file(&mut reopened).map_err(read_error)? {
        Ok(Format::Zstd) => "pkg.tar.zst",
        Ok(Format::Gzip) => "pkg.tar.gz",
        Ok(Format::Xz) => "pkg.tar.xz",
        Ok(Format::Uncompressed) => "pkg.tar",
        Err(unsupported) => return Err(unsupported.message()),
    };
    let named = dir.join(format!("{index}.{suffix}"));
    std::fs::rename(&partial, &named)
        .map_err(|source| write_error(piko_db_write::IoAction::Rename, source))?;
    Ok(named)
}
