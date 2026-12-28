//! The object at `/org/manjaro/Piko1/Transaction/<n>`: what its caller calls, and the signals
//! the worker sends it.

use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use piko_dbus::{ConflictEntry, Error, StepEntry, WireMessage};
use piko_net::Cancel;
use zbus::interface;
use zbus::message::Header;
use zbus::object_server::SignalEmitter;

use crate::authority::Authority;

/// What a call to the object tells the worker.
#[derive(Debug)]
pub(crate) enum Control {
    /// `Start`: plan the transaction.
    Start,
    /// `Answer`: the indices chosen for the question `id`.
    Answer { id: u32, choices: Vec<u32> },
    /// `Commit`: run the planned transaction.
    Commit,
    /// `Commit` asks polkit, or polkit refused it: wait for `Commit` again from now. The user
    /// may take a while to authenticate, and the wait must not end while they do.
    Wait,
    /// `Cancel`, or the caller left the bus.
    Cancel,
}

/// Where the transaction is. A method is accepted only at its own step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    /// Created, and waiting for `Start`.
    Created,
    /// Planning. No call but `Cancel` is expected.
    Planning,
    /// Waiting for the answer to the question of this number.
    Asking(u32),
    /// The plan is sent; waiting for `Commit`.
    Planned,
    /// `Commit` asks polkit for the change. A refusal goes back to `Planned`.
    Authorizing,
    Running,
    /// Over. The object is about to be removed.
    Finished,
}

/// The step of a transaction, which its object and its worker share.
#[derive(Clone, Debug)]
pub(crate) struct SharedPhase(Arc<Mutex<Phase>>);

impl SharedPhase {
    /// A transaction that waits for `Start`.
    pub(crate) fn new() -> Self {
        Self(Arc::new(Mutex::new(Phase::Created)))
    }

    fn lock(&self) -> MutexGuard<'_, Phase> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn get(&self) -> Phase {
        *self.lock()
    }

    pub(crate) fn set(&self, phase: Phase) {
        *self.lock() = phase;
    }

    /// Moves from `from` to `to`, or refuses when the transaction is elsewhere.
    fn advance(&self, from: Phase, to: Phase, method: &str) -> Result<(), Error> {
        let mut phase = self.lock();
        if *phase != from {
            return Err(Error::InvalidState(format!("{method} is not expected now")));
        }
        *phase = to;
        Ok(())
    }
}

/// The service's `org.manjaro.Piko1.Transaction` object.
#[derive(Debug)]
pub(crate) struct TransactionObject {
    /// The unique bus name of the caller that created it.
    pub(crate) owner: Option<String>,
    /// Its number, which names the polkit checks its `Commit` waits for.
    pub(crate) number: u64,
    pub(crate) phase: SharedPhase,
    pub(crate) control: Sender<Control>,
    pub(crate) cancel: Cancel,
    /// What decides whether the caller may change the system.
    pub(crate) authority: Arc<Authority>,
    /// The polkit actions `Commit` asks for: the change itself, which planning did not ask
    /// for, and `overwrite` when the request names patterns.
    pub(crate) commit_actions: Vec<&'static str>,
}

impl TransactionObject {
    /// Refuses a call from anyone but the caller that created the transaction.
    ///
    /// A unique bus name is never given to a second connection while the bus runs, so it names
    /// that caller for the life of the transaction.
    fn check_owner(&self, header: &Header<'_>) -> Result<(), Error> {
        let sender = header.sender().map(|name| name.as_str());
        if sender == self.owner.as_deref() {
            Ok(())
        } else {
            Err(Error::NotAuthorized("only the caller that created the transaction".to_owned()))
        }
    }

    fn send(&self, control: Control) -> Result<(), Error> {
        self.control
            .send(control)
            .map_err(|_| Error::InvalidState("the transaction is over".to_owned()))
    }
}

#[interface(name = "org.manjaro.Piko1.Transaction")]
impl TransactionObject {
    /// Starts planning. Call it once, after subscribing to the signals.
    async fn start(&self, #[zbus(header)] header: Header<'_>) -> Result<(), Error> {
        self.check_owner(&header)?;
        self.phase.advance(Phase::Created, Phase::Planning, "Start")?;
        self.send(Control::Start)
    }

    /// Answers the question `id` with the indices of the chosen choices.
    async fn answer(
        &self,
        id: u32,
        choices: Vec<u32>,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), Error> {
        self.check_owner(&header)?;
        if choices.len() > piko_dbus::MAX_TARGETS {
            return Err(Error::InvalidArguments("too many choices".to_owned()));
        }
        self.phase.advance(Phase::Asking(id), Phase::Planning, "Answer")?;
        self.send(Control::Answer { id, choices })
    }

    /// Runs the planned transaction, once polkit allows the change.
    ///
    /// Most requests ask polkit only for the plan action first, so the user sees the plan before
    /// they authenticate. A request that writes before its plan asked for the change already. A
    /// refusal leaves the plan: the caller may commit again, or cancel. A `Cancel` while polkit
    /// asks ends the transaction, withdraws the authentication dialog, and this call then runs
    /// nothing.
    async fn commit(&self, #[zbus(header)] header: Header<'_>) -> Result<(), Error> {
        self.check_owner(&header)?;
        self.phase.advance(Phase::Planned, Phase::Authorizing, "Commit")?;
        self.send(Control::Wait)?;
        for action in &self.commit_actions {
            let transaction = Some((self.number, &self.cancel));
            if let Err(refused) = self.authority.check(&header, action, transaction).await {
                // The transaction may have ended while polkit asked; then nothing is left to
                // commit, and the refusal is the answer either way.
                if self.phase.advance(Phase::Authorizing, Phase::Planned, "Commit").is_ok() {
                    let _ = self.send(Control::Wait);
                }
                return Err(refused);
            }
        }
        // A `Cancel` while polkit asked may not have reached the worker yet.
        if self.cancel.is_requested() {
            return Err(Error::InvalidState("the transaction is cancelled".to_owned()));
        }
        self.phase.advance(Phase::Authorizing, Phase::Running, "Commit")?;
        self.send(Control::Commit)
    }

    /// Stops the transaction, at whatever step it is.
    async fn cancel(&self, #[zbus(header)] header: Header<'_>) -> Result<(), Error> {
        self.check_owner(&header)?;
        if self.phase.get() == Phase::Finished {
            return Err(Error::InvalidState("the transaction is over".to_owned()));
        }
        self.cancel.request();
        self.send(Control::Cancel)
    }

    /// A choice the plan needs.
    #[zbus(signal)]
    pub(crate) async fn question(
        emitter: &SignalEmitter<'_>,
        id: u32,
        kind: &str,
        subject: &str,
        choices: &[String],
        defaults: &[u32],
    ) -> zbus::Result<()>;

    /// A sentence for the user.
    #[zbus(signal)]
    pub(crate) async fn notice(
        emitter: &SignalEmitter<'_>,
        level: &str,
        message: &WireMessage,
    ) -> zbus::Result<()>;

    /// The plan.
    #[zbus(signal)]
    pub(crate) async fn planned(
        emitter: &SignalEmitter<'_>,
        steps: &[(String, String, String)],
        held: &[String],
        download_size: u64,
    ) -> zbus::Result<()>;

    /// How far the transaction is.
    #[zbus(signal)]
    pub(crate) async fn progress(
        emitter: &SignalEmitter<'_>,
        phase: &str,
        subject: &str,
        done: u64,
        total: u64,
    ) -> zbus::Result<()>;

    /// What a package's scriptlet printed.
    #[zbus(signal)]
    pub(crate) async fn scriptlet_output(
        emitter: &SignalEmitter<'_>,
        package: &str,
        kind: &str,
        succeeded: bool,
        lines: &[String],
    ) -> zbus::Result<()>;

    /// The plan in detail.
    #[zbus(signal)]
    pub(crate) async fn plan_details(
        emitter: &SignalEmitter<'_>,
        steps: &[StepEntry],
        disk_change: i64,
    ) -> zbus::Result<()>;

    /// The paths that refused the transaction.
    #[zbus(signal)]
    pub(crate) async fn file_conflicts(
        emitter: &SignalEmitter<'_>,
        conflicts: &[ConflictEntry],
        total: u64,
    ) -> zbus::Result<()>;

    /// The `.pacnew` and `.pacsave` files the commit left, absolute.
    #[zbus(signal)]
    pub(crate) async fn pending_left(
        emitter: &SignalEmitter<'_>,
        paths: &[String],
    ) -> zbus::Result<()>;

    /// The installed packages that call for a restart.
    #[zbus(signal)]
    pub(crate) async fn restart_advised(
        emitter: &SignalEmitter<'_>,
        packages: &[String],
    ) -> zbus::Result<()>;

    /// The services that still run a file the transaction replaced.
    #[zbus(signal)]
    pub(crate) async fn services_stale(
        emitter: &SignalEmitter<'_>,
        services: &[String],
    ) -> zbus::Result<()>;

    /// The options that can make the same request succeed.
    #[zbus(signal)]
    pub(crate) async fn retry_with(
        emitter: &SignalEmitter<'_>,
        options: &[&str],
    ) -> zbus::Result<()>;

    /// One line a package's scriptlet printed.
    #[zbus(signal)]
    pub(crate) async fn scriptlet_line(
        emitter: &SignalEmitter<'_>,
        package: &str,
        kind: &str,
        line: &str,
    ) -> zbus::Result<()>;

    /// One line a hook printed.
    #[zbus(signal)]
    pub(crate) async fn hook_line(
        emitter: &SignalEmitter<'_>,
        hook: &str,
        line: &str,
    ) -> zbus::Result<()>;

    /// One database of a refresh is done.
    #[zbus(signal)]
    pub(crate) async fn database_refreshed(
        emitter: &SignalEmitter<'_>,
        file: &str,
        result: &str,
    ) -> zbus::Result<()>;

    /// The end of the transaction.
    #[zbus(signal)]
    pub(crate) async fn finished(emitter: &SignalEmitter<'_>, outcome: &str) -> zbus::Result<()>;
}
