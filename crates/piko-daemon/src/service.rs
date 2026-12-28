//! What the service holds between calls: the one transaction that runs, and how long it has
//! been idle.

use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use piko_dbus::Error;
use piko_net::Cancel;
use piko_txn::extract::Ownership;
use piko_txn::history::LocalZone;

use crate::transaction::Control;

/// How long the service waits for a caller, and for work.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Timeouts {
    /// From the creation of a transaction to its `Start`.
    pub(crate) start: Duration,
    /// For each `Answer`, and for `Commit` once the plan is sent. A `Commit` that asks polkit,
    /// and a refusal, start it again: the user is there, and authenticates.
    pub(crate) answer: Duration,
    /// From the plan to the `Commit` that runs it, in all. Nothing starts it again, so a caller
    /// whose `Commit` polkit refuses again and again cannot hold the one transaction for ever.
    pub(crate) confirm: Duration,
    /// With no transaction and no call, before the service exits. D-Bus activation starts it
    /// again.
    pub(crate) idle: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            start: Duration::from_secs(60),
            answer: Duration::from_secs(15 * 60),
            confirm: Duration::from_secs(60 * 60),
            idle: Duration::from_secs(60),
        }
    }
}

/// What the service reads at its start, and never from a caller.
#[derive(Debug)]
pub(crate) struct Config {
    /// The `pacman.conf` every transaction reads. Its `RootDir` and `DBPath` name the system
    /// the service changes.
    pub(crate) pacman_conf: PathBuf,
    pub(crate) timeouts: Timeouts,
    /// The time zone of the history records.
    pub(crate) zone: LocalZone,
    /// Whether a package's files get the owners its archive names. Always in the service,
    /// which runs as root; a test that is not root cannot set them.
    pub(crate) ownership: Ownership,
    /// The directory a transaction copies the package files it is given into. The service
    /// creates it with mode 0700 for each copy, and removes it after. Not in `/run`, which a
    /// tmpfs holds in memory: a copy can be as large as a package file.
    pub(crate) staging: PathBuf,
    /// Whether a commit asks logind to refuse a shutdown and a suspend. Always in the service; a
    /// test on a socket pair has no logind to answer it.
    pub(crate) keep_awake: bool,
}

impl Config {
    /// The configuration of the installed service.
    pub(crate) fn system() -> Self {
        Self {
            pacman_conf: PathBuf::from("/etc/pacman.conf"),
            timeouts: Timeouts::default(),
            zone: LocalZone::capture(),
            ownership: Ownership::FromArchive,
            staging: PathBuf::from("/var/cache/piko-daemon"),
            keep_awake: true,
        }
    }
}

/// The state every object of the service shares.
#[derive(Debug)]
pub(crate) struct Service {
    pub(crate) config: Config,
    state: Mutex<State>,
    /// Signalled when a transaction ends.
    ended: Condvar,
    /// The listings of the keys that run: one at a time.
    pub(crate) listing_keys: Arc<AtomicUsize>,
    /// The listings of the pending files that run: one at a time.
    pub(crate) listing_pending: Arc<AtomicUsize>,
    /// The reads of a pending file that run: at most `piko_dbus::MAX_READS`.
    pub(crate) reading_pending: Arc<AtomicUsize>,
}

#[derive(Debug)]
struct State {
    /// The number of the next transaction.
    next: u64,
    active: Option<Active>,
    /// When the last transaction ended, or when the service started.
    idle_since: Instant,
    /// The service has decided to exit, and takes no new transaction.
    closing: bool,
    /// What a call of the manager changes on the system now, as the refusal of another one says
    /// it: a pending file, or the services. That and a transaction exclude each other.
    held: Option<&'static str>,
    /// The calls of the manager in progress. An idle service waits for them before it exits.
    calls: usize,
    /// The transactions that are over, and whose caller is not told yet ([`Ending`]).
    ending: usize,
}

impl State {
    /// Why the service takes no new transaction and no [`Hold`] now, if it does not.
    fn busy(&self) -> Option<Error> {
        if self.closing {
            Some(stopping())
        } else if self.active.is_some() {
            Some(Error::Busy("another transaction runs".to_owned()))
        } else {
            self.held.map(|busy| Error::Busy(busy.to_owned()))
        }
    }

    /// Whether a transaction or a [`Hold`] runs, or a transaction ends: what even a shutdown waits
    /// for.
    const fn working(&self) -> bool {
        self.active.is_some() || self.held.is_some() || self.ending > 0
    }
}

/// The refusal of a service that exits.
fn stopping() -> Error {
    Error::Stopping("the service is stopping; call again".to_owned())
}

#[derive(Debug)]
struct Active {
    number: u64,
    /// The unique bus name of its caller. `None` only on a connection with no bus, in the tests.
    owner: Option<String>,
    cancel: Cancel,
    control: Sender<Control>,
}

/// The service, held for a call that changes the system outside a transaction. Dropping it frees
/// the service.
#[derive(Debug)]
pub(crate) struct Hold(Arc<Service>);

impl Drop for Hold {
    fn drop(&mut self) {
        let mut state = self.0.state();
        state.held = None;
        state.idle_since = Instant::now();
        drop(state);
        self.0.ended.notify_all();
    }
}

/// A call of the manager in progress. Dropping it ends the call.
///
/// The service does not exit for being idle while a call runs, and its idle time starts again
/// when the call ends. A call can wait for polkit as long as the user takes to authenticate, and
/// a listing can take seconds: an exit in the middle would leave the caller with no answer.
#[derive(Debug)]
pub(crate) struct Call(Arc<Service>);

impl Drop for Call {
    fn drop(&mut self) {
        let mut state = self.0.state();
        state.calls = state.calls.saturating_sub(1);
        state.idle_since = Instant::now();
        drop(state);
        self.0.ended.notify_all();
    }
}

/// The transaction a call reserved: its number and its object path. Dropping it ends the
/// transaction, and frees the service for the next one.
///
/// The worker holds it, so the service is freed however the worker ends: at the end of its run,
/// when it unwinds, or when its thread never starts.
#[derive(Debug)]
#[must_use = "dropping the reservation frees the service at once"]
pub(crate) struct Reservation {
    pub(crate) number: u64,
    pub(crate) path: String,
    service: Arc<Service>,
}

impl Reservation {
    /// Frees the service for the next transaction, and keeps it running until the [`Ending`] is
    /// dropped.
    ///
    /// A caller can ask for its next transaction as soon as it reads `Finished`, so the service is
    /// free before that signal is sent.
    pub(crate) fn end(self) -> Ending {
        let service = Arc::clone(&self.service);
        let mut state = service.state();
        state.ending = state.ending.saturating_add(1);
        drop(state);
        // `self` is dropped here: the count above is there first, so the service never looks idle.
        Ending(service)
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.service.release(self.number);
    }
}

/// A transaction that is over, while the service sends `Finished` and removes its object. Another
/// one can start. The service does not exit until this is dropped.
#[derive(Debug)]
pub(crate) struct Ending(Arc<Service>);

impl Drop for Ending {
    fn drop(&mut self) {
        let mut state = self.0.state();
        state.ending = state.ending.saturating_sub(1);
        state.idle_since = Instant::now();
        drop(state);
        self.0.ended.notify_all();
    }
}

impl Service {
    /// A service with no transaction, idle from now.
    pub(crate) fn new(config: Config) -> Arc<Self> {
        Arc::new(Self {
            config,
            state: Mutex::new(State {
                next: 1,
                active: None,
                idle_since: Instant::now(),
                closing: false,
                held: None,
                calls: 0,
                ending: 0,
            }),
            ended: Condvar::new(),
            listing_keys: Arc::new(AtomicUsize::new(0)),
            listing_pending: Arc::new(AtomicUsize::new(0)),
            reading_pending: Arc::new(AtomicUsize::new(0)),
        })
    }

    /// The state. A thread that panicked while it held the lock left nothing half-written:
    /// each change below is one assignment.
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Refuses a request while another transaction runs, or while the service exits.
    ///
    /// Asked before polkit, so a user is not asked for a password for a request that is refused
    /// anyway. [`Service::reserve`] asks again, because polkit can take as long as the user takes.
    pub(crate) fn check_free(&self) -> Result<(), Error> {
        self.state().busy().map_or(Ok(()), Err)
    }

    /// Starts a call of the manager, until the [`Call`] is dropped.
    ///
    /// # Errors
    ///
    /// [`Error::Stopping`] when the service exits: a new instance takes the call.
    pub(crate) fn enter(self: &Arc<Self>) -> Result<Call, Error> {
        let mut state = self.state();
        if state.closing {
            return Err(stopping());
        }
        state.calls = state.calls.saturating_add(1);
        Ok(Call(Arc::clone(self)))
    }

    /// Makes the transaction of `owner` the one that runs, until the [`Reservation`] is
    /// dropped.
    ///
    /// # Errors
    ///
    /// [`Error::Busy`] when another transaction or a [`Hold`] runs, and [`Error::Stopping`] when
    /// the service exits.
    pub(crate) fn reserve(
        self: &Arc<Self>,
        owner: Option<String>,
        cancel: Cancel,
        control: Sender<Control>,
    ) -> Result<Reservation, Error> {
        let mut state = self.state();
        if let Some(busy) = state.busy() {
            return Err(busy);
        }
        let number = state.next;
        state.next = number.saturating_add(1);
        state.active = Some(Active { number, owner, cancel, control });
        Ok(Reservation {
            number,
            path: format!("{}/{number}", piko_dbus::TRANSACTION_PATH_PREFIX),
            service: Arc::clone(self),
        })
    }

    /// Holds the service for a call that changes the system outside a transaction, until the
    /// [`Hold`] is dropped. `busy` is what another request is told meanwhile. No transaction starts.
    ///
    /// Asked after polkit, as [`Service::reserve`] is: a transaction can start while polkit
    /// asks the user. A pending file must not be resolved while a commit writes it, and a service
    /// must not restart on files that a commit replaces.
    ///
    /// # Errors
    ///
    /// [`Error::Busy`] when a transaction or another [`Hold`] runs, and [`Error::Stopping`] when
    /// the service exits.
    pub(crate) fn hold(self: &Arc<Self>, busy: &'static str) -> Result<Hold, Error> {
        let mut state = self.state();
        if let Some(busy) = state.busy() {
            return Err(busy);
        }
        state.held = Some(busy);
        Ok(Hold(Arc::clone(self)))
    }

    /// Ends the transaction `number`. The service is idle from now.
    fn release(&self, number: u64) {
        let mut state = self.state();
        if state.active.as_ref().is_some_and(|active| active.number == number) {
            state.active = None;
            state.idle_since = Instant::now();
        }
        drop(state);
        self.ended.notify_all();
    }

    /// Cancels the transaction of `name`, which has left the bus.
    ///
    /// Nobody can answer its questions, confirm it or read its signals any more. A transaction
    /// that already commits stops between two steps, as when its caller calls `Cancel`.
    pub(crate) fn owner_left(&self, name: &str) {
        let state = self.state();
        if let Some(active) = &state.active
            && active.owner.as_deref() == Some(name)
        {
            active.cancel.request();
            // The worker may have ended already, and dropped its receiver.
            let _ = active.control.send(Control::Cancel);
        }
    }

    /// Refuses every new transaction, and cancels the one that runs.
    ///
    /// For a terminate request: systemd sends one to stop the service, and at shutdown. A
    /// transaction that commits stops between two steps, so the service never exits in the
    /// middle of a package. [`Service::wait_until_idle`] returns once it has ended.
    pub(crate) fn shut_down(&self) {
        let mut state = self.state();
        state.closing = true;
        if let Some(active) = &state.active {
            active.cancel.request();
            // The worker may have ended already, and dropped its receiver.
            let _ = active.control.send(Control::Cancel);
        }
        drop(state);
        self.ended.notify_all();
    }

    /// Blocks until the service has been idle for [`Timeouts::idle`], or until no transaction, no
    /// [`Hold`] and no [`Ending`] is left after [`Service::shut_down`]. From then on it refuses every
    /// new transaction and every new call.
    ///
    /// An idle service also waits for the calls in progress, and is idle from the end of the
    /// last one. A shutdown does not wait for them: they write nothing, and a stop must not
    /// wait for a user to authenticate.
    pub(crate) fn wait_until_idle(&self) {
        let idle = self.config.timeouts.idle;
        let mut state = self.state();
        loop {
            let waited = state.idle_since.elapsed();
            let called = state.calls > 0;
            if !state.working() && (state.closing || (!called && waited >= idle)) {
                state.closing = true;
                return;
            }
            let left = if state.working() || called { idle } else { idle.saturating_sub(waited) };
            state = self
                .ended
                .wait_timeout(state, left)
                .map_or_else(|poisoned| poisoned.into_inner().0, |(state, _)| state);
        }
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use std::sync::mpsc;

    use super::*;

    fn service(idle: Duration) -> Arc<Service> {
        Service::new(Config {
            pacman_conf: PathBuf::from("/nonexistent"),
            timeouts: Timeouts { idle, ..Timeouts::default() },
            zone: LocalZone::UTC,
            ownership: Ownership::Inherit,
            staging: PathBuf::from("/nonexistent"),
            keep_awake: false,
        })
    }

    #[test]
    fn a_second_transaction_is_refused_while_one_runs() {
        let service = service(Duration::from_secs(60));
        let (control, _receiver) = mpsc::channel();
        let first = service.reserve(Some(":1.1".to_owned()), Cancel::new(), control.clone());
        let first = first.unwrap();
        assert!(matches!(service.check_free(), Err(Error::Busy(_))));
        let second = service.reserve(Some(":1.2".to_owned()), Cancel::new(), control.clone());
        assert!(matches!(second, Err(Error::Busy(_))));
        let first_path = first.path.clone();
        drop(first);
        let third = service.reserve(Some(":1.2".to_owned()), Cancel::new(), control).unwrap();
        assert_ne!(third.path, first_path);
    }

    /// The service is freed however the worker ends, since its reservation frees it when
    /// dropped: a worker that unwinds, or whose thread never starts, does not hold it for ever.
    #[test]
    fn a_dropped_reservation_frees_the_service() {
        let service = service(Duration::from_secs(60));
        let (control, _receiver) = mpsc::channel();
        let reserved = service.reserve(None, Cancel::new(), control.clone()).unwrap();
        assert!(matches!(service.check_free(), Err(Error::Busy(_))));
        let unwinding = std::thread::spawn(move || {
            let _held = reserved;
            std::panic::resume_unwind(Box::new("the worker failed"));
        });
        assert!(unwinding.join().is_err());
        assert!(service.check_free().is_ok());
        assert!(service.reserve(None, Cancel::new(), control).is_ok());
    }

    /// The service takes the next transaction before the caller of the last one is told that it
    /// ended, and does not exit until that caller is told.
    #[test]
    fn an_ending_transaction_frees_the_service_and_keeps_it_running() {
        let service = service(Duration::from_secs(3600));
        let (control, _receiver) = mpsc::channel();
        let ending = service.reserve(None, Cancel::new(), control.clone()).unwrap().end();
        let next = service.reserve(None, Cancel::new(), control);
        drop(next.unwrap());

        service.shut_down();
        let waiting = Arc::clone(&service);
        let exit = std::thread::spawn(move || waiting.wait_until_idle());
        std::thread::sleep(Duration::from_millis(50));
        assert!(!exit.is_finished(), "the service exited before `Finished` was sent");
        drop(ending);
        exit.join().unwrap();
    }

    /// Only the caller's own departure cancels its transaction.
    #[test]
    fn a_caller_that_leaves_the_bus_cancels_its_transaction() {
        let service = service(Duration::from_secs(60));
        let (control, receiver) = mpsc::channel();
        let cancel = Cancel::new();
        let _reserved = service.reserve(Some(":1.7".to_owned()), cancel.clone(), control).unwrap();

        service.owner_left(":1.8");
        assert!(!cancel.is_requested());
        assert!(receiver.try_recv().is_err());

        service.owner_left(":1.7");
        assert!(cancel.is_requested());
        assert!(matches!(receiver.try_recv(), Ok(Control::Cancel)));
    }

    /// A terminate request cancels the transaction that runs, and the service waits for it to
    /// end before it exits.
    #[test]
    fn a_shutdown_cancels_the_transaction_and_waits_for_it() {
        let service = service(Duration::from_secs(3600));
        let (control, receiver) = mpsc::channel();
        let cancel = Cancel::new();
        let reserved = service.reserve(None, cancel.clone(), control).unwrap();

        service.shut_down();
        assert!(cancel.is_requested());
        assert!(matches!(receiver.try_recv(), Ok(Control::Cancel)));
        assert!(matches!(service.check_free(), Err(Error::Stopping(_))));

        let waiting = Arc::clone(&service);
        let exit = std::thread::spawn(move || waiting.wait_until_idle());
        std::thread::sleep(Duration::from_millis(50));
        assert!(!exit.is_finished(), "the service exited while a transaction ran");
        drop(reserved);
        exit.join().unwrap();
    }

    /// An idle service waits for a call in progress, such as one polkit asks a user about, and
    /// is idle from its end. A shutdown does not wait for it.
    #[test]
    fn a_call_in_progress_keeps_an_idle_service_running() {
        let service = service(Duration::from_millis(200));
        let call = service.enter().unwrap();
        let waiting = Arc::clone(&service);
        let exit = std::thread::spawn(move || waiting.wait_until_idle());
        std::thread::sleep(Duration::from_millis(400));
        assert!(!exit.is_finished(), "the service exited during a call");
        drop(call);
        std::thread::sleep(Duration::from_millis(50));
        assert!(!exit.is_finished(), "the idle time did not start again at the end of the call");
        exit.join().unwrap();
        assert!(matches!(service.enter(), Err(Error::Stopping(_))), "it took a call");

        let stopping = self::service(Duration::from_secs(3600));
        let _call = stopping.enter().unwrap();
        stopping.shut_down();
        stopping.wait_until_idle();
    }

    /// A [`Hold`] and a transaction exclude each other, and the service waits for a [`Hold`] before
    /// it exits.
    #[test]
    fn a_hold_excludes_a_transaction() {
        let (control, _receiver) = mpsc::channel();
        let held = service(Duration::from_secs(3600));
        let hold = held.hold("a file is written").unwrap();
        let busy = Err(Error::Busy("a file is written".to_owned()));
        assert_eq!(held.check_free(), busy);
        assert_eq!(held.hold("another one").map(drop), busy);
        assert!(held.reserve(None, Cancel::new(), control.clone()).is_err());

        held.shut_down();
        let waiting = Arc::clone(&held);
        let exit = std::thread::spawn(move || waiting.wait_until_idle());
        std::thread::sleep(Duration::from_millis(50));
        assert!(!exit.is_finished(), "the service exited while it was held");
        drop(hold);
        exit.join().unwrap();

        let committing = service(Duration::from_secs(3600));
        let reserved = committing.reserve(None, Cancel::new(), control).unwrap();
        assert!(matches!(committing.hold("busy"), Err(Error::Busy(_))));
        drop(reserved);
        assert!(committing.hold("busy").is_ok());
    }

    #[test]
    fn an_idle_service_stops_taking_transactions() {
        let service = service(Duration::from_millis(10));
        service.wait_until_idle();
        let (control, _receiver) = mpsc::channel();
        assert!(matches!(service.check_free(), Err(Error::Stopping(_))));
        assert!(service.reserve(None, Cancel::new(), control).is_err());
    }
}
