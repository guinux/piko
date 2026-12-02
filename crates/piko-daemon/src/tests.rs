//! The service end to end, over a socket pair with no bus daemon: a removal from a fixture
//! system, from `Remove` to `Finished`.
//!
//! With no bus, a message names no sender. The transactions here are owned by `None`, and their
//! signals go to the one peer.

#![expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]

use std::collections::HashMap;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::task::Poll;
use std::time::Duration;

use piko_dbus::{Error, ManagerProxy, TransactionProxy, outcome, step};
use piko_txn::history::LocalZone;
use zbus::connection::Builder;
use zbus::export::futures_core::Stream;

use crate::authority::Authority;
use crate::manager::Manager;
use crate::service::{Config, Service, Timeouts};

/// A client connected to a manager that answers `authorized` to every check, over a socket
/// pair with no bus daemon.
///
/// The server half is built on a thread of its own, because each side's handshake waits for
/// the other's.
pub(crate) fn connect(
    authorized: bool,
    service: Arc<Service>,
) -> (zbus::Connection, zbus::Connection) {
    let (server_end, client_end) = UnixStream::pair().unwrap();
    let server = std::thread::spawn(move || {
        zbus::block_on(async {
            Builder::unix_stream(server_end)
                .p2p()
                .server(zbus::Guid::generate())
                .serve_at(
                    piko_dbus::MANAGER_PATH,
                    Manager::new(Authority::Fixed(authorized), service),
                )
                .build()
                .await
                .unwrap()
        })
    });
    let client = zbus::block_on(Builder::unix_stream(client_end).p2p().build()).unwrap();
    (server.join().unwrap(), client)
}

/// A service whose `pacman.conf` does not exist, for a test that never starts a transaction.
pub(crate) fn unused_service() -> Arc<Service> {
    service(PathBuf::from("/nonexistent/pacman.conf"))
}

/// A service that reads `pacman_conf`, and waits a few seconds for a caller.
pub(crate) fn service(pacman_conf: PathBuf) -> Arc<Service> {
    let wait = Duration::from_secs(20);
    Service::new(Config {
        pacman_conf,
        timeouts: Timeouts { start: wait, answer: wait, idle: wait },
        zone: LocalZone::UTC,
        ownership: piko_txn::extract::Ownership::Inherit,
        staging: std::env::temp_dir().join(format!("piko-daemon-test-{}", std::process::id())),
    })
}

/// A root with `foo` installed, and a `pacman.conf` that names it.
pub(crate) struct System {
    dir: tempfile::TempDir,
}

impl System {
    pub(crate) fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        let entry = root.join("var/lib/pacman/local/foo-1.0.0-1");
        std::fs::create_dir_all(&entry).unwrap();
        std::fs::write(root.join("var/lib/pacman/local/ALPM_DB_VERSION"), "9\n").unwrap();
        std::fs::write(entry.join("desc"), piko_db::fixture::MINIMAL_DESC_V1).unwrap();
        std::fs::write(entry.join("files"), piko_db::fixture::MINIMAL_FILES).unwrap();
        std::fs::write(
            entry.join("mtree"),
            piko_db::fixture::gzip(piko_db::fixture::MINIMAL_MTREE_V2.as_bytes()),
        )
        .unwrap();
        std::fs::create_dir_all(root.join("usr/bin")).unwrap();
        std::fs::write(root.join("usr/bin/foo"), "foo\n").unwrap();
        std::fs::create_dir_all(root.join("var/cache/pacman/pkg")).unwrap();
        std::fs::create_dir_all(root.join("var/log")).unwrap();
        std::fs::write(root.join("var/log/pacman.log"), "").unwrap();
        // `pacman.conf`'s paths are resolved when it is read, so each one exists.
        std::fs::create_dir_all(root.join("etc/pacman.d/gnupg")).unwrap();

        let r = root.display();
        let conf = format!(
            "[options]\nRootDir = {r}/\nDBPath = {r}/var/lib/pacman/\n\
             CacheDir = {r}/var/cache/pacman/pkg/\nLogFile = {r}/var/log/pacman.log\n\
             GPGDir = {r}/etc/pacman.d/gnupg/\nLocalFileSigLevel = Never\n"
        );
        std::fs::write(dir.path().join("pacman.conf"), conf).unwrap();
        Self { dir }
    }

    pub(crate) fn conf(&self) -> PathBuf {
        self.dir.path().join("pacman.conf")
    }

    pub(crate) fn root(&self) -> PathBuf {
        self.dir.path().join("root")
    }

    pub(crate) fn installed(&self) -> bool {
        self.root().join("var/lib/pacman/local/foo-1.0.0-1").exists()
    }
}

/// Ends the test process when a test takes more than a minute.
///
/// A signal the service never sends leaves the client waiting for ever. Failing loudly is
/// better than a test run that never ends. The guard is released when it is dropped.
pub(crate) struct Guard(#[expect(dead_code, reason = "dropping it releases the guard")] Sender<()>);

impl Guard {
    pub(crate) fn new() -> Self {
        let (sender, receiver) = mpsc::channel::<()>();
        std::thread::spawn(move || {
            if receiver.recv_timeout(Duration::from_secs(60)) == Err(RecvTimeoutError::Timeout) {
                eprintln!("a piko-daemon test waited a minute for a signal");
                std::process::exit(1);
            }
        });
        Self(sender)
    }
}

/// The next item of `stream`.
pub(crate) async fn next<S: Stream + Unpin>(stream: &mut S) -> S::Item {
    std::future::poll_fn(|context| Pin::new(&mut *stream).poll_next(context)).await.unwrap()
}

/// What a client sees of one removal: the steps planned, and the outcome.
struct Seen {
    steps: Vec<(String, String, String)>,
    outcome: String,
}

/// Asks the service of `system` to remove `foo` with `options`, then commits the plan, or
/// cancels it. A refused removal has no plan, and no step.
fn remove_foo(system: &System, commit: bool, options: HashMap<&str, zbus::Variant<'_>>) -> Seen {
    let _guard = Guard::new();
    let (_server, client) = connect(true, service(system.conf()));
    zbus::block_on(async {
        let manager = ManagerProxy::new(&client).await.unwrap();
        let path = manager.remove(&["foo"], options).await.unwrap();
        let transaction = TransactionProxy::builder(&client).path(path).build().await.unwrap();
        let mut planned = transaction.receive_planned().await.unwrap();
        let mut finished = transaction.receive_finished().await.unwrap();

        transaction.start().await.unwrap();
        // The plan, or the end of a transaction that ended before its plan.
        let planned = std::future::poll_fn(|context| {
            if let Poll::Ready(signal) = Pin::new(&mut planned).poll_next(context) {
                return Poll::Ready(Ok(signal.unwrap().args().unwrap().steps));
            }
            Pin::new(&mut finished)
                .poll_next(context)
                .map(|signal| Err(signal.unwrap().args().unwrap().outcome))
        })
        .await;
        let steps = match planned {
            Ok(steps) => steps,
            Err(outcome) => return Seen { steps: Vec::new(), outcome },
        };
        if commit {
            transaction.commit().await.unwrap();
        } else {
            transaction.cancel().await.unwrap();
        }
        let outcome = next(&mut finished).await.args().unwrap().outcome;
        Seen { steps, outcome }
    })
}

#[test]
fn a_committed_removal_removes_the_package_and_says_so() {
    let system = System::new();

    let seen = remove_foo(&system, true, HashMap::new());

    assert_eq!(seen.steps, [(step::REMOVE.to_owned(), "foo".to_owned(), "1.0.0-1".to_owned())]);
    assert_eq!(seen.outcome, outcome::COMMITTED);
    assert!(!system.installed());
    assert!(!system.root().join("usr/bin/foo").exists());
    assert!(!system.root().join("var/lib/pacman/db.lck").exists());
}

#[test]
fn a_removal_cancelled_at_the_plan_changes_nothing() {
    let system = System::new();

    let seen = remove_foo(&system, false, HashMap::new());

    assert_eq!(seen.outcome, outcome::DECLINED);
    assert!(system.installed());
    assert!(system.root().join("usr/bin/foo").exists());
}

/// A call out of turn is refused, and changes nothing: `Commit` before the plan, `Answer` to a
/// question never asked.
#[test]
fn a_call_out_of_turn_is_an_invalid_state() {
    let system = System::new();
    let (_server, client) = connect(true, service(system.conf()));
    zbus::block_on(async {
        let manager = ManagerProxy::new(&client).await.unwrap();
        let path = manager.remove(&["foo"], HashMap::new()).await.unwrap();
        let transaction = TransactionProxy::builder(&client).path(path).build().await.unwrap();

        let error = Error::from(transaction.commit().await.unwrap_err());
        assert!(matches!(error, Error::InvalidState(_)), "{error:?}");
        let error = Error::from(transaction.answer(1, &[0]).await.unwrap_err());
        assert!(matches!(error, Error::InvalidState(_)), "{error:?}");
        transaction.cancel().await.unwrap();
    });
    assert!(system.installed());
}

/// A removal the planner refuses ends with its reason, as a message.
#[test]
fn a_refused_removal_sends_its_reason_as_a_message() {
    let system = System::new();
    let _guard = Guard::new();
    let (_server, client) = connect(true, service(system.conf()));
    let (notice, outcome) = zbus::block_on(async {
        let manager = ManagerProxy::new(&client).await.unwrap();
        let path = manager.remove(&["bar"], HashMap::new()).await.unwrap();
        let transaction = TransactionProxy::builder(&client).path(path).build().await.unwrap();
        let mut notices = transaction.receive_notice().await.unwrap();
        let mut finished = transaction.receive_finished().await.unwrap();
        transaction.start().await.unwrap();
        let signal = next(&mut notices).await;
        let notice = signal.args().unwrap();
        let notice = (notice.level, piko_dbus::decode_message(&notice.message).unwrap());
        let outcome = next(&mut finished).await.args().unwrap().outcome;
        (notice, outcome)
    });
    let (level, message) = notice;
    assert_eq!(level, piko_dbus::level::ERROR);
    assert_eq!(message.id(), "solve-not-installed");
    assert_eq!(outcome, outcome::REFUSED);
}

/// A package file for `bar` 1.0.0-1, for any architecture, that ships `usr/bin/bar`.
fn bar_package() -> tempfile::NamedTempFile {
    let mut builder = tar::Builder::new(Vec::new());
    let mut add = |path: &str, contents: &[u8], directory: bool| {
        let mut header = tar::Header::new_gnu();
        header.set_mode(if directory { 0o755 } else { 0o644 });
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(0);
        header.set_size(u64::try_from(contents.len()).unwrap());
        if directory {
            header.set_entry_type(tar::EntryType::Directory);
        }
        header.set_cksum();
        builder.append_data(&mut header, path, contents).unwrap();
    };
    let pkginfo = "pkgname = bar\npkgbase = bar\npkgver = 1.0.0-1\npkgdesc = An example package\n\
                   url = https://example.org/\nbuilddate = 1733737242\n\
                   packager = Foobar McFooface <foobar@mcfooface.org>\nsize = 4\narch = any\n\
                   license = MIT\n";
    add(".PKGINFO", pkginfo.as_bytes(), false);
    add("usr/", b"", true);
    add("usr/bin/", b"", true);
    add("usr/bin/bar", b"bar\n", false);
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), builder.into_inner().unwrap()).unwrap();
    file
}

/// A package file passed by descriptor is copied, planned and installed.
#[test]
fn a_package_file_passed_by_descriptor_is_installed() {
    let _guard = Guard::new();
    let system = System::new();
    let package = bar_package();
    let (_server, client) = connect(true, service(system.conf()));
    let seen = zbus::block_on(async {
        let manager = ManagerProxy::new(&client).await.unwrap();
        let file = std::fs::File::open(package.path()).unwrap();
        let descriptor = zbus::Fd::from(std::os::fd::OwnedFd::from(file));
        let path = manager.install_files(&[descriptor], HashMap::new()).await.unwrap();
        let transaction = TransactionProxy::builder(&client).path(path).build().await.unwrap();
        let mut planned = transaction.receive_planned().await.unwrap();
        let mut finished = transaction.receive_finished().await.unwrap();
        transaction.start().await.unwrap();
        let steps = next(&mut planned).await.args().unwrap().steps;
        transaction.commit().await.unwrap();
        let outcome = next(&mut finished).await.args().unwrap().outcome;
        Seen { steps, outcome }
    });

    assert_eq!(seen.steps, [(step::INSTALL.to_owned(), "bar".to_owned(), "1.0.0-1".to_owned())]);
    assert_eq!(seen.outcome, outcome::COMMITTED);
    assert_eq!(std::fs::read(system.root().join("usr/bin/bar")).unwrap(), b"bar\n");
    assert!(system.root().join("var/lib/pacman/local/bar-1.0.0-1").is_dir());
}

/// Calls `call` on a fresh manager, starts the transaction, and returns its outcome. For a
/// request that finishes without a plan to confirm.
fn outcome_of<F, R>(system: &System, call: F) -> String
where
    F: FnOnce(ManagerProxy<'static>) -> R,
    R: std::future::Future<Output = zbus::Result<zbus::OwnedObjectPath>>,
{
    let _guard = Guard::new();
    let (_server, client) = connect(true, service(system.conf()));
    zbus::block_on(async {
        let manager = ManagerProxy::new(&client).await.unwrap();
        let path = call(manager).await.unwrap();
        let transaction = TransactionProxy::builder(&client).path(path).build().await.unwrap();
        let mut finished = transaction.receive_finished().await.unwrap();
        transaction.start().await.unwrap();
        next(&mut finished).await.args().unwrap().outcome
    })
}

/// With no repository configured, a refresh has nothing to fetch and completes, and an upgrade
/// has nothing to do.
#[test]
fn a_refresh_and_an_upgrade_run_through_the_libraries() {
    let system = System::new();

    let refreshed =
        outcome_of(&system, |manager| async move { manager.refresh(HashMap::new()).await });
    let upgraded =
        outcome_of(&system, |manager| async move { manager.upgrade(HashMap::new()).await });

    assert_eq!(refreshed, outcome::COMMITTED);
    assert_eq!(upgraded, outcome::NOTHING_TO_DO);
    assert!(system.installed());
}

/// An option reaches the plan: under `nodeps`, a target another package depends on is still
/// removed.
#[test]
fn a_removal_option_reaches_the_plan() {
    let system = System::new();
    let entry = system.root().join("var/lib/pacman/local/baz-1.0.0-1");
    std::fs::create_dir_all(&entry).unwrap();
    let desc = piko_db::fixture::MINIMAL_DESC_V1
        .replacen("%NAME%\nfoo", "%NAME%\nbaz", 1)
        .replacen("%BASE%\nfoo", "%BASE%\nbaz", 1)
        .replacen("%VALIDATION%", "%DEPENDS%\nfoo\n\n%VALIDATION%", 1);
    std::fs::write(entry.join("desc"), desc).unwrap();
    std::fs::write(entry.join("files"), "%FILES%\n\n").unwrap();

    let refused = remove_foo(&system, true, HashMap::new());
    assert_eq!(refused.outcome, outcome::REFUSED);
    assert!(system.installed());

    let options = HashMap::from([(piko_dbus::option::NODEPS, zbus::Variant::from(true))]);
    let removed = remove_foo(&system, true, options);
    assert_eq!(removed.outcome, outcome::COMMITTED);
    assert!(!system.installed());
}
