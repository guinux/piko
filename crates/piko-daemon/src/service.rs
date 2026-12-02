//! What the service holds between calls: the one transaction that runs, and how long it has
//! been idle.

use std::path::PathBuf;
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
    /// For each `Answer`, and for `Commit` once the plan is sent.
    pub(crate) answer: Duration,
    /// With no transaction, before the service exits. D-Bus activation starts it again.
    pub(crate) idle: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            start: Duration::from_secs(60),
            answer: Duration::from_secs(15 * 60),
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
    /// The waits.
    pub(crate) timeouts: Timeouts,
    /// The time zone of the history records.
    pub(crate) zone: LocalZone,
    /// Whether a package's files get the owners its archive names. Always in the service,
    /// which runs as root; a test that is not root cannot set them.
    pub(crate) ownership: Ownership,
    /// The directory a transaction copies the package files it is given into. Only root may
    /// write it: systemd creates it for the service, with mode 0700.
    pub(crate) staging: PathBuf,
}

impl Config {
    /// The configuration of the installed service.
    pub(crate) fn system() -> Self {
        Self {
            pacman_conf: PathBuf::from("/etc/pacman.conf"),
            timeouts: Timeouts::default(),
            zone: LocalZone::capture(),
            ownership: Ownership::FromArchive,
            staging: PathBuf::from("/run/piko-daemon"),
        }
    }
}

/// The state every object of the service shares.
#[derive(Debug)]
pub(crate) struct Service {
    /// What the service reads at its start.
    pub(crate) config: Config,
    state: Mutex<State>,
    /// Signalled when a transaction ends.
    ended: Condvar,
}

#[derive(Debug)]
struct State {
    /// The number of the next transaction.
    next: u64,
    /// The transaction that runs, if one does.
    active: Option<Active>,
    /// When the last transaction ended, or when the service started.
    idle_since: Instant,
    /// The service has decided to exit, and takes no new transaction.
    closing: bool,
}

/// The transaction that runs.
#[derive(Debug)]
struct Active {
    number: u64,
    /// The unique bus name of its caller. `None` only on a connection with no bus, in the tests.
    owner: Option<String>,
    cancel: Cancel,
    control: Sender<Control>,
}

/// The transaction a call reserved: its number and its object path.
#[derive(Debug)]
pub(crate) struct Reservation {
    pub(crate) number: u64,
    pub(crate) path: String,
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
            }),
            ended: Condvar::new(),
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
        let state = self.state();
        if state.closing {
            return Err(Error::Busy("the service is stopping; call again".to_owned()));
        }
        if state.active.is_some() {
            return Err(Error::Busy("another transaction runs".to_owned()));
        }
        Ok(())
    }

    /// Makes the transaction of `owner` the one that runs.
    ///
    /// # Errors
    ///
    /// [`Error::Busy`] when another transaction runs, or when the service exits.
    pub(crate) fn reserve(
        &self,
        owner: Option<String>,
        cancel: Cancel,
        control: Sender<Control>,
    ) -> Result<Reservation, Error> {
        let mut state = self.state();
        if state.closing {
            return Err(Error::Busy("the service is stopping; call again".to_owned()));
        }
        if state.active.is_some() {
            return Err(Error::Busy("another transaction runs".to_owned()));
        }
        let number = state.next;
        state.next = number.saturating_add(1);
        state.active = Some(Active { number, owner, cancel, control });
        Ok(Reservation { number, path: format!("{}/{number}", piko_dbus::TRANSACTION_PATH_PREFIX) })
    }

    /// Ends the transaction `number`. The service is idle from now.
    pub(crate) fn release(&self, number: u64) {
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

    /// Blocks until the service has been idle for [`Timeouts::idle`], or until no transaction
    /// runs after [`Service::shut_down`]. From then on it refuses every new transaction.
    pub(crate) fn wait_until_idle(&self) {
        let idle = self.config.timeouts.idle;
        let mut state = self.state();
        loop {
            let waited = state.idle_since.elapsed();
            if state.active.is_none() && (state.closing || waited >= idle) {
                state.closing = true;
                return;
            }
            let left = if state.active.is_some() { idle } else { idle.saturating_sub(waited) };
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
        service.release(first.number);
        let third = service.reserve(Some(":1.2".to_owned()), Cancel::new(), control).unwrap();
        assert_ne!(third.path, first.path);
    }

    /// Only the caller's own departure cancels its transaction.
    #[test]
    fn a_caller_that_leaves_the_bus_cancels_its_transaction() {
        let service = service(Duration::from_secs(60));
        let (control, receiver) = mpsc::channel();
        let cancel = Cancel::new();
        service.reserve(Some(":1.7".to_owned()), cancel.clone(), control).unwrap();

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
        assert!(matches!(service.check_free(), Err(Error::Busy(_))));

        let waiting = Arc::clone(&service);
        let exit = std::thread::spawn(move || waiting.wait_until_idle());
        std::thread::sleep(Duration::from_millis(50));
        assert!(!exit.is_finished(), "the service exited while a transaction ran");
        service.release(reserved.number);
        exit.join().unwrap();
    }

    #[test]
    fn an_idle_service_stops_taking_transactions() {
        let service = service(Duration::from_millis(10));
        service.wait_until_idle();
        let (control, _receiver) = mpsc::channel();
        assert!(matches!(service.check_free(), Err(Error::Busy(_))));
        assert!(service.reserve(None, Cancel::new(), control).is_err());
    }
}
