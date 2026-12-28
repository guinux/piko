//! The service on a real bus: a private `dbus-daemon`, with stand-ins for polkit and logind on it.
//!
//! The socket-pair tests cannot hold what needs a bus: a sender on each message, signals that go
//! to one name, `NameOwnerChanged`, and a bus that closes the connection of a malformed message. These tests start `/usr/bin/dbus-daemon`, which is not
//! part of the build, so they are `#[ignore]`d. Run them with
//! `cargo test -p piko-daemon -- --ignored`.

#![expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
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
use crate::emitter::Emitter;
use crate::service::{Config, Service};
use crate::tests::{Guard, System, config, next};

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

fn serve_with(bus: &Bus, system: &System, authorize: fn(&str) -> bool) -> Served {
    serve_polkit(bus, system, Polkit { authorize, dismissed: false, subjects: Arc::default() })
}

fn serve_polkit(bus: &Bus, system: &System, stand_in: Polkit) -> Served {
    let subjects = Arc::clone(&stand_in.subjects);
    let polkit = bus.connect();
    zbus::block_on(async {
        polkit.object_server().at("/org/freedesktop/PolicyKit1/Authority", stand_in).await?;
        polkit.request_name("org.freedesktop.PolicyKit1").await
    })
    .unwrap();

    let service = Service::new(Config { keep_awake: true, ..config(system.conf()) });
    let connection = bus.connect();
    let (authority, departures) = zbus::block_on(async {
        let authority = Arc::new(Authority::polkit(&connection).await?);
        let departures = crate::start(&service, &connection, Arc::clone(&authority)).await?;
        zbus::Result::Ok((authority, departures))
    })
    .unwrap();
    let watched = Arc::clone(&service);
    // Ends when the bus stops.
    std::thread::spawn(move || {
        let _connection = connection;
        zbus::block_on(crate::watch_departures(&watched, &authority, departures));
    });
    Served { service, subjects, _polkit: polkit }
}

async fn transaction<'a>(
    connection: &'a zbus::Connection,
    path: zbus::OwnedObjectPath,
) -> TransactionProxy<'a> {
    TransactionProxy::builder(connection).path(path).build().await.unwrap()
}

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

/// Removes `foo` through a transaction of `caller`, and returns its outcome.
fn commit_removal(caller: &zbus::Connection) -> String {
    zbus::block_on(async {
        let transaction = transaction(caller, remove_foo(caller).await.unwrap()).await;
        let mut planned = transaction.receive_planned().await.unwrap();
        let mut finished = transaction.receive_finished().await.unwrap();
        transaction.start().await.unwrap();
        next(&mut planned).await;
        transaction.commit().await.unwrap();
        next(&mut finished).await.args().unwrap().outcome
    })
}

/// A stand-in for logind: what each `Inhibit` asked for, whether `foo` was still installed then,
/// and the other end of the descriptor it gave, which reads the end of file once the lock is
/// released.
struct Logind {
    entry: std::path::PathBuf,
    asked: Arc<Mutex<Vec<(String, String, bool)>>>,
    held: Arc<Mutex<Option<std::io::PipeReader>>>,
}

#[interface(name = "org.freedesktop.login1.Manager")]
impl Logind {
    async fn inhibit(
        &self,
        what: String,
        _who: String,
        _why: String,
        mode: String,
    ) -> zbus::OwnedFd {
        self.asked.lock().unwrap().push((what, mode, self.entry.exists()));
        let (reader, writer) = std::io::pipe().unwrap();
        *self.held.lock().unwrap() = Some(reader);
        std::os::fd::OwnedFd::from(writer).into()
    }
}

/// A commit takes the lock of logind before its first step and releases it before `Finished`. With
/// no logind on the bus, it runs without the lock.
#[test]
#[ignore = "starts a dbus-daemon"]
fn a_commit_keeps_the_machine_on_until_it_ends() {
    let _guard = Guard::new();
    let (bus, system) = (Bus::start(), System::new());
    let _served = serve(&bus, &system, true);
    assert_eq!(commit_removal(&bus.connect()), outcome::COMMITTED);
    assert!(!system.installed());

    let (bus, system) = (Bus::start(), System::new());
    let logind = Logind {
        entry: system.root().join("var/lib/pacman/local/foo-1.0.0-1"),
        asked: Arc::default(),
        held: Arc::default(),
    };
    let (asked, held) = (Arc::clone(&logind.asked), Arc::clone(&logind.held));
    let login1 = bus.connect();
    zbus::block_on(async {
        login1.object_server().at("/org/freedesktop/login1", logind).await?;
        login1.request_name("org.freedesktop.login1").await
    })
    .unwrap();
    let _served = serve(&bus, &system, true);
    assert_eq!(commit_removal(&bus.connect()), outcome::COMMITTED);

    let asked_for = ("shutdown:sleep".to_owned(), "block".to_owned(), true);
    assert_eq!(*asked.lock().unwrap(), [asked_for]);
    let mut reader = held.lock().unwrap().take().unwrap();
    // The end of file comes only when no descriptor of the lock is left. `Guard` ends a wait.
    assert_eq!(reader.read(&mut [0_u8; 1]).unwrap(), 0);
}

/// The bus closes the connection of a service that sends a NUL, which would stop the commit that
/// runs. A program a package runs chooses its output, so a NUL in it is replaced.
#[test]
#[ignore = "starts a dbus-daemon"]
fn a_nul_in_the_output_of_a_program_keeps_the_service_on_the_bus() {
    let _guard = Guard::new();
    let bus = Bus::start();
    let (server, client) = (bus.connect(), bus.connect());
    let owner = client.unique_name().unwrap().as_str().to_owned();
    let path = "/org/manjaro/Piko1/Transaction/1";
    let (mut scriptlet, mut hook, mut progress, mut output) = zbus::block_on(async {
        server.request_name(piko_dbus::BUS_NAME).await.unwrap();
        let transaction = transaction(&client, path.try_into().unwrap()).await;
        (
            transaction.receive_scriptlet_line().await.unwrap(),
            transaction.receive_hook_line().await.unwrap(),
            transaction.receive_progress().await.unwrap(),
            transaction.receive_scriptlet_output().await.unwrap(),
        )
    });

    let emitter = Emitter::new(&server, path, Some(&owner)).unwrap();
    let dirty = "before\0after";
    emitter.scriptlet_line("foo", "post_install", dirty);
    emitter.hook_line(dirty, dirty);
    emitter.progress(piko_dbus::phase::HOOKS, dirty, 0, 1);
    emitter.scriptlet_output("foo", "post_install", true, &[dirty.to_owned()]);

    let clean = "before\u{fffd}after";
    zbus::block_on(async {
        // First: a signal that the bus refused never comes, and the wait for it never ends.
        let bus = zbus::fdo::DBusProxy::new(&server).await.unwrap();
        assert!(bus.get_id().await.is_ok(), "the bus closed the connection of the service");
        assert_eq!(next(&mut scriptlet).await.args().unwrap().line, clean);
        assert_eq!(next(&mut hook).await.args().unwrap().line, clean);
        assert_eq!(next(&mut progress).await.args().unwrap().subject, clean);
        assert_eq!(next(&mut output).await.args().unwrap().lines, [clean]);
    });
}

/// A service that starts removes the copies a killed one left. It leaves them alone while another
/// process owns the name, which can be copying.
#[test]
#[ignore = "starts a dbus-daemon"]
fn a_service_that_starts_removes_the_copies_of_a_killed_one() {
    let _guard = Guard::new();
    let (bus, system) = (Bus::start(), System::new());
    let service = Service::new(config(system.conf()));
    let staging = &service.config.staging;
    let leave_a_copy = || {
        std::fs::create_dir_all(staging).unwrap();
        std::fs::write(staging.join("0"), "a package").unwrap();
    };
    let start = |connection: &zbus::Connection| {
        zbus::block_on(crate::start(&service, connection, Arc::new(Authority::fixed(true))))
    };

    let (first, second) = (bus.connect(), bus.connect());
    leave_a_copy();
    start(&first).unwrap();
    assert!(!staging.exists());

    leave_a_copy();
    let _ = start(&second);
    assert!(staging.exists());
    std::fs::remove_dir_all(staging).unwrap();
}
