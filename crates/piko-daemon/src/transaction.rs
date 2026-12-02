//! The object at `/org/manjaro/Piko1/Transaction/<n>`: what its caller calls, and the signals
//! the worker sends it.

use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use piko_dbus::{Error, WireMessage};
use piko_net::Cancel;
use zbus::interface;
use zbus::message::Header;
use zbus::object_server::SignalEmitter;

/// What a call to the object tells the worker.
#[derive(Debug)]
pub(crate) enum Control {
    /// `Start`: plan the transaction.
    Start,
    /// `Answer`: the indices chosen for the question `id`.
    Answer { id: u32, choices: Vec<u32> },
    /// `Commit`: run the planned transaction.
    Commit,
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
    /// Running.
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

    /// Moves to `phase`.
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
    pub(crate) phase: SharedPhase,
    pub(crate) control: Sender<Control>,
    pub(crate) cancel: Cancel,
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

    /// Hands `control` to the worker.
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

    /// Runs the planned transaction.
    async fn commit(&self, #[zbus(header)] header: Header<'_>) -> Result<(), Error> {
        self.check_owner(&header)?;
        self.phase.advance(Phase::Planned, Phase::Running, "Commit")?;
        self.send(Control::Commit)
    }

    /// Stops the transaction, at whatever step it is.
    async fn cancel(&self, #[zbus(header)] header: Header<'_>) -> Result<(), Error> {
        self.check_owner(&header)?;
        if *self.phase.lock() == Phase::Finished {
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
