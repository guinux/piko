//! The service on a real bus: a private `dbus-daemon`, with a stand-in for polkit on it.
//!
//! The socket-pair tests cannot hold what needs a bus: a sender on each message, signals that go
//! to one name, and `NameOwnerChanged`. These tests start `/usr/bin/dbus-daemon`, which is not
//! part of the build, so they are `#[ignore]`d. Run them with
//! `cargo test -p piko-daemon -- --ignored`.

#![expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::pin::Pin;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use piko_dbus::{Error, ManagerProxy, TransactionProxy, outcome};
use zbus::export::futures_core::Stream;
use zbus::message::Type;
use zbus::{MatchRule, MessageStream, OwnedVariant, interface};

use crate::authority::Authority;
use crate::service::Service;
use crate::tests::{Guard, System, next, service};

/// A private bus, stopped when this is dropped.
struct Bus {
    daemon: Child,
    address: String,
    _dir: tempfile::TempDir,
}

impl Bus {
    /// Starts a `dbus-daemon` that lets every connection own a name and call any other, and lets
    /// none read a message sent to another.
    fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("bus.conf");
        std::fs::write(
            &config,
            format!(
                "<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN\"\n\
                 \"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\">\n\
                 <busconfig>\n\
                   <type>session</type>\n\
                   <listen>unix:dir={}</listen>\n\
                   <auth>EXTERNAL</auth>\n\
                   <policy context=\"default\">\n\
                     <allow send_destination=\"*\"/>\n\
                     <allow receive_sender=\"*\"/>\n\
                     <allow own=\"*\"/>\n\
                   </policy>\n\
                 </busconfig>\n",
                dir.path().display()
            ),
        )
        .unwrap();
        let mut daemon = Command::new("dbus-daemon")
            .arg(format!("--config-file={}", config.display()))
            .args(["--nofork", "--print-address=1"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut address = String::new();
        BufReader::new(daemon.stdout.take().unwrap()).read_line(&mut address).unwrap();
        Self { daemon, address: address.trim().to_owned(), _dir: dir }
    }

    fn connect(&self) -> zbus::Connection {
        zbus::block_on(async {
            zbus::connection::Builder::address(self.address.as_str()).build().await
        })
        .unwrap()
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

/// A stand-in for polkit's authority: an answer for each action, and a record of the kind of
/// each subject it was asked about, with the action. `dismissed` marks each refusal as a
/// dismissed authentication dialog, as polkit does.
struct Polkit {
    authorize: fn(&str) -> bool,
    dismissed: bool,
    subjects: Arc<Mutex<Vec<(String, String)>>>,
}

#[interface(name = "org.freedesktop.PolicyKit1.Authority")]
impl Polkit {
    async fn check_authorization(
        &self,
        subject: (String, HashMap<String, OwnedVariant>),
        action: String,
        _details: HashMap<String, String>,
        _flags: u32,
        _cancellation: String,
    ) -> ((bool, bool, HashMap<String, String>),) {
        let authorized = (self.authorize)(&action);
        self.subjects.lock().unwrap().push((subject.0, action));
        let mut details = HashMap::new();
        if !authorized && self.dismissed {
            details.insert("polkit.dismissed".to_owned(), "true".to_owned());
        }
        ((authorized, false, details),)
    }
}

/// The service, served on `bus` as it is on the system bus, with polkit answering `authorize`.
struct Served {
    service: Arc<Service>,
    subjects: Arc<Mutex<Vec<(String, String)>>>,
    _polkit: zbus::Connection,
}

fn serve(bus: &Bus, system: &System, authorize: bool) -> Served {
    serve_with(bus, system, if authorize { |_| true } else { |_| false })
}

/// The service, served on `bus`, with polkit answering `authorize` for each action.
fn serve_with(bus: &Bus, system: &System, authorize: fn(&str) -> bool) -> Served {
    serve_polkit(bus, system, Polkit { authorize, dismissed: false, subjects: Arc::default() })
}

/// The service, served on `bus`, with `stand_in` as polkit.
fn serve_polkit(bus: &Bus, system: &System, stand_in: Polkit) -> Served {
    let subjects = Arc::clone(&stand_in.subjects);
    let polkit = bus.connect();
    zbus::block_on(async {
        polkit.object_server().at("/org/freedesktop/PolicyKit1/Authority", stand_in).await?;
        polkit.request_name("org.freedesktop.PolicyKit1").await
    })
    .unwrap();

    let service = service(system.conf());
    let connection = bus.connect();
    let departures = zbus::block_on(async {
        let authority = Authority::polkit(&connection).await?;
        crate::start(&service, &connection, authority).await
    })
    .unwrap();
    let watched = Arc::clone(&service);
    // Ends when the bus stops.
    std::thread::spawn(move || {
        let _connection = connection;
        zbus::block_on(crate::watch_departures(&watched, departures));
    });
    Served { service, subjects, _polkit: polkit }
}

/// The transaction object at `path`, as `connection` sees it.
async fn transaction<'a>(
    connection: &'a zbus::Connection,
    path: zbus::OwnedObjectPath,
) -> TransactionProxy<'a> {
    TransactionProxy::builder(connection).path(path).build().await.unwrap()
}

/// Asks the service to remove `foo`, from `connection`.
async fn remove_foo(connection: &zbus::Connection) -> Result<zbus::OwnedObjectPath, Error> {
    let manager = ManagerProxy::new(connection).await.unwrap();
    manager.remove(&["foo"], HashMap::new()).await.map_err(Error::from)
}

/// polkit is asked about the caller's unique bus name, never its process: for the plan, then
/// for the change, at `Commit`.
#[test]
#[ignore = "starts a dbus-daemon"]
fn polkit_is_asked_about_the_callers_bus_name() {
    let _guard = Guard::new();
    let (bus, system) = (Bus::start(), System::new());
    let served = serve(&bus, &system, false);
    let caller = bus.connect();

    let error = zbus::block_on(remove_foo(&caller)).unwrap_err();

    let plan = piko_dbus::action::PLAN.to_owned();
    assert_eq!(error, Error::NotAuthorized(plan.clone()));
    let bus_name = "system-bus-name".to_owned();
    assert_eq!(*served.subjects.lock().unwrap(), [(bus_name.clone(), plan.clone())]);
    drop(served);

    let (bus, system) = (Bus::start(), System::new());
    let served = serve_with(&bus, &system, |action| action == piko_dbus::action::PLAN);
    let caller = bus.connect();
    let error = zbus::block_on(async {
        let transaction = transaction(&caller, remove_foo(&caller).await.unwrap()).await;
        let mut planned = transaction.receive_planned().await.unwrap();
        transaction.start().await.unwrap();
        next(&mut planned).await;
        let error = Error::from(transaction.commit().await.unwrap_err());
        transaction.cancel().await.unwrap();
        error
    });
    let remove = piko_dbus::action::REMOVE.to_owned();
    assert_eq!(error, Error::NotAuthorized(remove.clone()));
    assert_eq!(*served.subjects.lock().unwrap(), [(bus_name.clone(), plan), (bus_name, remove)]);
}

/// A dismissed authentication dialog answers `Dismissed`, not `NotAuthorized`, and leaves the
/// plan to commit again.
#[test]
#[ignore = "starts a dbus-daemon"]
fn a_dismissed_dialog_answers_dismissed_and_keeps_the_plan() {
    let _guard = Guard::new();
    let (bus, system) = (Bus::start(), System::new());
    let authorize = |action: &str| action == piko_dbus::action::PLAN;
    let _served = serve_polkit(
        &bus,
        &system,
        Polkit { authorize, dismissed: true, subjects: Arc::default() },
    );
    let caller = bus.connect();
    let (first, second) = zbus::block_on(async {
        let transaction = transaction(&caller, remove_foo(&caller).await.unwrap()).await;
        let mut planned = transaction.receive_planned().await.unwrap();
        transaction.start().await.unwrap();
        next(&mut planned).await;
        let first = Error::from(transaction.commit().await.unwrap_err());
        let second = Error::from(transaction.commit().await.unwrap_err());
        transaction.cancel().await.unwrap();
        (first, second)
    });
    let remove = piko_dbus::action::REMOVE.to_owned();
    assert_eq!(first, Error::Dismissed(remove.clone()));
    assert_eq!(second, Error::Dismissed(remove));
}

/// Only the caller that created a transaction may call it, and its signals reach that caller
/// alone.
#[test]
#[ignore = "starts a dbus-daemon"]
fn a_transaction_answers_and_signals_its_owner_alone() {
    let _guard = Guard::new();
    let (bus, system) = (Bus::start(), System::new());
    let _served = serve(&bus, &system, true);
    let (owner, other) = (bus.connect(), bus.connect());

    zbus::block_on(async {
        let path = remove_foo(&owner).await.unwrap();
        let rule = MatchRule::builder().msg_type(Type::Signal).path(path.as_str()).build().unwrap();
        let mut overheard = MessageStream::for_match_rule(rule, &other, None).await.unwrap();

        let intruder = transaction(&other, path.clone()).await;
        let error = Error::from(intruder.start().await.unwrap_err());
        assert!(matches!(error, Error::NotAuthorized(_)), "{error:?}");

        let mine = transaction(&owner, path).await;
        let mut planned = mine.receive_planned().await.unwrap();
        let mut finished = mine.receive_finished().await.unwrap();
        mine.start().await.unwrap();
        next(&mut planned).await;
        let error = Error::from(intruder.commit().await.unwrap_err());
        assert!(matches!(error, Error::NotAuthorized(_)), "{error:?}");
        mine.cancel().await.unwrap();
        assert_eq!(next(&mut finished).await.args().unwrap().outcome, outcome::DECLINED);

        // The bus has had time to route anything it would.
        std::thread::sleep(Duration::from_millis(200));
        let mut context = Context::from_waker(Waker::noop());
        let heard = Pin::new(&mut overheard).poll_next(&mut context);
        assert!(matches!(heard, Poll::Pending), "another caller received a signal: {heard:?}");
    });
    assert!(system.installed());
}

/// A caller that leaves the bus cancels its transaction, and the service takes the next one.
#[test]
#[ignore = "starts a dbus-daemon"]
fn a_caller_that_leaves_frees_the_service() {
    let (bus, system) = (Bus::start(), System::new());
    let served = serve(&bus, &system, true);

    let leaving = bus.connect();
    zbus::block_on(async {
        let path = remove_foo(&leaving).await.unwrap();
        transaction(&leaving, path).await.start().await.unwrap();
    });
    assert!(served.service.check_free().is_err());
    zbus::block_on(leaving.close()).unwrap();

    let deadline = Instant::now().checked_add(Duration::from_secs(10)).unwrap();
    while served.service.check_free().is_err() {
        assert!(Instant::now() < deadline, "the transaction outlived its caller");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(system.installed());
    let next_caller = bus.connect();
    assert!(zbus::block_on(remove_foo(&next_caller)).is_ok());
}
