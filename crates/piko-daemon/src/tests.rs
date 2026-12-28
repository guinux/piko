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
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::task::Poll;
use std::time::Duration;

use piko_dbus::{
    Error, ManagerProxy, StepEntry, TransactionProxy, cause, change, outcome, resolution, step,
    verdict,
};
use piko_txn::history::LocalZone;
use zbus::connection::Builder;
use zbus::export::futures_core::Stream;

use crate::authority::{Authority, Gate};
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
    connect_with(Authority::fixed(authorized), service)
}

/// A client connected to a manager that asks `authority`, as [`connect`] does.
pub(crate) fn connect_with(
    authority: Authority,
    service: Arc<Service>,
) -> (zbus::Connection, zbus::Connection) {
    let (server_end, client_end) = UnixStream::pair().unwrap();
    let server = std::thread::spawn(move || {
        zbus::block_on(async {
            Builder::unix_stream(server_end)
                .p2p()
                .server(zbus::Guid::generate())
                .serve_at(piko_dbus::MANAGER_PATH, Manager::new(Arc::new(authority), service))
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
    Service::new(config(pacman_conf))
}

/// A service that reads `pacman_conf`, and waits for a caller as `timeouts` says.
fn service_with(pacman_conf: PathBuf, timeouts: Timeouts) -> Arc<Service> {
    Service::new(Config { timeouts, ..config(pacman_conf) })
}

/// The configuration of a service that reads `pacman_conf`, and waits a few seconds for a caller.
///
/// Each service has a staging directory of its own: a copy removes what its directory holds,
/// and the tests run in parallel.
pub(crate) fn config(pacman_conf: PathBuf) -> Config {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    let wait = Duration::from_secs(20);
    Config {
        pacman_conf,
        timeouts: Timeouts { start: wait, answer: wait, confirm: wait, idle: wait },
        zone: LocalZone::UTC,
        ownership: piko_txn::extract::Ownership::Inherit,
        staging: std::env::temp_dir()
            .join(format!("piko-daemon-test-{}-{number}", std::process::id())),
        keep_awake: false,
    }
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

    /// Lists `etc/foo.conf` in the `%BACKUP%` of `foo`, with `target` as its contents, and
    /// `pacnew` beside it.
    pub(crate) fn with_pacnew(self, target: &[u8], pacnew: &[u8]) -> Self {
        self.with_pacnew_of("foo.conf", target, pacnew)
    }

    /// As [`System::with_pacnew`], for the file `name` of `etc`.
    fn with_pacnew_of(self, name: &str, target: &[u8], pacnew: &[u8]) -> Self {
        let root = self.root();
        let files = format!(
            "%FILES%\netc/\netc/{name}\nusr/\nusr/bin/\nusr/bin/foo\n\n\
             %BACKUP%\netc/{name}\td41d8cd98f00b204e9800998ecf8427e\n"
        );
        std::fs::write(root.join("var/lib/pacman/local/foo-1.0.0-1/files"), files).unwrap();
        std::fs::write(root.join("etc").join(name), target).unwrap();
        std::fs::write(root.join("etc").join(format!("{name}.pacnew")), pacnew).unwrap();
        self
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

pub(crate) async fn next<S: Stream + Unpin>(stream: &mut S) -> S::Item {
    std::future::poll_fn(|context| Pin::new(&mut *stream).poll_next(context)).await.unwrap()
}

/// What a client sees of one removal: the steps planned, and the outcome.
struct Seen {
    steps: Vec<(String, String, String)>,
    /// The steps of `PlanDetails`, and the disk change.
    details: Option<(Vec<StepEntry>, i64)>,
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
        let mut details = transaction.receive_plan_details().await.unwrap();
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
            Err(outcome) => return Seen { steps: Vec::new(), details: None, outcome },
        };
        // `PlanDetails` comes before `Planned`, when it comes.
        let details = std::future::poll_fn(|context| {
            Poll::Ready(match Pin::new(&mut details).poll_next(context) {
                Poll::Ready(Some(signal)) => {
                    let args = signal.args().unwrap();
                    Some((args.steps, args.disk_change))
                }
                _ => None,
            })
        })
        .await;
        if commit {
            transaction.commit().await.unwrap();
        } else {
            transaction.cancel().await.unwrap();
        }
        let outcome = next(&mut finished).await.args().unwrap().outcome;
        Seen { steps, details, outcome }
    })
}

#[test]
fn a_committed_removal_removes_the_package_and_says_so() {
    let system = System::new();

    let seen = remove_foo(&system, true, HashMap::new());

    assert_eq!(seen.steps, [(step::REMOVE.to_owned(), "foo".to_owned(), "1.0.0-1".to_owned())]);
    let (details, disk_change) = seen.details.unwrap();
    assert_eq!(details.len(), 1, "{details:?}");
    let detail = details.first().unwrap();
    assert_eq!(
        (
            detail.change.as_str(),
            detail.name.as_str(),
            detail.version.as_str(),
            detail.from.as_str()
        ),
        (change::REMOVE, "foo", "1.0.0-1", "")
    );
    assert_eq!((detail.cause.as_str(), detail.cause_package.as_str()), (cause::REQUESTED, ""));
    assert_eq!(disk_change, -i64::try_from(detail.installed_size).unwrap());
    assert_eq!(seen.outcome, outcome::COMMITTED);
    assert!(!system.installed());
    assert!(!system.root().join("usr/bin/foo").exists());
    assert!(!system.root().join("var/lib/pacman/db.lck").exists());
}

/// A hook that does not run is a warning the caller reads before `Finished`. The transaction is
/// complete all the same.
#[test]
fn a_hook_that_does_not_succeed_is_sent_as_a_warning() {
    let system = System::new();
    let hooks = system.root().join("etc/pacman.d/hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    std::fs::write(
        hooks.join("foo.hook"),
        "[Trigger]\nOperation = Remove\nType = Package\nTarget = foo\n\n\
         [Action]\nWhen = PostTransaction\nDepends = absent\nExec = /bin/true\n",
    )
    .unwrap();
    let mut conf = std::fs::read_to_string(system.conf()).unwrap();
    conf.push_str(&format!("HookDir = {}/\n", hooks.display()));
    std::fs::write(system.conf(), conf).unwrap();

    let _guard = Guard::new();
    let (_server, client) = connect(true, service(system.conf()));
    let (level, message, outcome) = zbus::block_on(async {
        let manager = ManagerProxy::new(&client).await.unwrap();
        let path = manager.remove(&["foo"], HashMap::new()).await.unwrap();
        let transaction = TransactionProxy::builder(&client).path(path).build().await.unwrap();
        let mut planned = transaction.receive_planned().await.unwrap();
        let mut notices = transaction.receive_notice().await.unwrap();
        let mut finished = transaction.receive_finished().await.unwrap();
        transaction.start().await.unwrap();
        next(&mut planned).await;
        transaction.commit().await.unwrap();
        let outcome = next(&mut finished).await.args().unwrap().outcome;
        let notice = next(&mut notices).await;
        let args = notice.args().unwrap();
        (args.level.clone(), piko_dbus::decode_message(&args.message).unwrap(), outcome)
    });

    assert_eq!(outcome, outcome::COMMITTED);
    assert_eq!(level, piko_dbus::level::WARNING);
    assert_eq!(message.id(), "txn-hook-failed");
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

/// Asks `authority`'s service of `system` to remove `foo`, plans it, and gives the transaction to
/// `then`, with the stream of its `Finished` signal.
fn plan_removal<T>(
    system: &System,
    authority: Authority,
    then: impl AsyncFnOnce(
        &zbus::Connection,
        &TransactionProxy<'static>,
        &mut piko_dbus::FinishedStream,
    ) -> T,
) -> T {
    plan_removal_on(service(system.conf()), authority, then)
}

/// [`plan_removal`], on `service`.
fn plan_removal_on<T>(
    service: Arc<Service>,
    authority: Authority,
    then: impl AsyncFnOnce(
        &zbus::Connection,
        &TransactionProxy<'static>,
        &mut piko_dbus::FinishedStream,
    ) -> T,
) -> T {
    let _guard = Guard::new();
    let (_server, client) = connect_with(authority, service);
    zbus::block_on(async {
        let manager = ManagerProxy::new(&client).await.unwrap();
        let path = manager.remove(&["foo"], HashMap::new()).await.unwrap();
        let transaction = TransactionProxy::builder(&client).path(path).build().await.unwrap();
        let mut planned = transaction.receive_planned().await.unwrap();
        let mut finished = transaction.receive_finished().await.unwrap();
        transaction.start().await.unwrap();
        next(&mut planned).await;
        then(&client, &transaction, &mut finished).await
    })
}

/// The plan needs the plan action alone, which polkit gives an active session with no
/// password. `Commit` asks for the change, and a refusal leaves the plan to commit again.
#[test]
fn the_plan_needs_the_plan_action_and_commit_the_change() {
    let system = System::new();
    let only_plan = Authority::only(vec![piko_dbus::action::PLAN]);
    let outcome = plan_removal(&system, only_plan, async |_, transaction, finished| {
        let refused = Error::NotAuthorized(piko_dbus::action::REMOVE.to_owned());
        assert_eq!(Error::from(transaction.commit().await.unwrap_err()), refused);
        // The plan is still there: a second try asks polkit again.
        assert_eq!(Error::from(transaction.commit().await.unwrap_err()), refused);
        transaction.cancel().await.unwrap();
        next(finished).await.args().unwrap().outcome
    });
    assert_eq!(outcome, outcome::DECLINED);
    assert!(system.installed());

    let with_remove = Authority::only(vec![piko_dbus::action::PLAN, piko_dbus::action::REMOVE]);
    let outcome = plan_removal(&system, with_remove, async |_, transaction, finished| {
        transaction.commit().await.unwrap();
        next(finished).await.args().unwrap().outcome
    });
    assert_eq!(outcome, outcome::COMMITTED);
    assert!(!system.installed());
}

/// A `Commit` that polkit refuses starts the wait for the next one again, but never past
/// `Timeouts::confirm`: a caller that commits again and again does not keep the plan for ever.
#[test]
fn a_plan_refused_again_and_again_ends_at_its_limit() {
    let system = System::new();
    let wait = Duration::from_secs(20);
    let confirm = Duration::from_millis(300);
    let timeouts = Timeouts { start: wait, answer: wait, confirm, idle: wait };
    let only_plan = Authority::only(vec![piko_dbus::action::PLAN]);
    let service = service_with(system.conf(), timeouts);
    let outcome = plan_removal_on(service, only_plan, async |_, transaction, finished| {
        // Each refusal answers `NotAuthorized`, until the plan has ended: then the object
        // answers that it is over, or is gone.
        while matches!(
            Error::from(transaction.commit().await.unwrap_err()),
            Error::NotAuthorized(_)
        ) {
            std::thread::sleep(Duration::from_millis(50));
        }
        next(finished).await.args().unwrap().outcome
    });
    assert_eq!(outcome, outcome::DECLINED);
    assert!(system.installed());
}

/// A `Cancel` while polkit asks for the change ends the transaction and withdraws the check,
/// and the `Commit` that waited runs nothing, even when polkit answers yes as the two cross.
#[test]
fn a_cancel_while_polkit_asks_runs_nothing() {
    let system = System::new();
    let gate = Arc::new(Gate::default());
    let opened = Arc::clone(&gate);
    let (committed, outcome) =
        plan_removal(&system, Authority::gate(gate), async move |client, transaction, finished| {
            // Another thread acts while this one waits for `Commit`.
            let (client, path) = (client.clone(), transaction.inner().path().to_owned());
            let user = std::thread::spawn(move || {
                while !opened.asked() {
                    std::thread::sleep(Duration::from_millis(10));
                }
                zbus::block_on(async {
                    let transaction =
                        TransactionProxy::builder(&client).path(path).build().await.unwrap();
                    // A second `Commit` while the first asks polkit is out of turn.
                    let error = Error::from(transaction.commit().await.unwrap_err());
                    assert!(matches!(error, Error::InvalidState(_)), "{error:?}");
                    transaction.cancel().await.unwrap();
                });
                while !opened.cancelled() {
                    std::thread::sleep(Duration::from_millis(10));
                }
                opened.open(true);
            });
            let committed = transaction.commit().await.map_err(Error::from);
            user.join().unwrap();
            (committed, next(finished).await.args().unwrap().outcome)
        });
    assert!(matches!(committed, Err(Error::InvalidState(_))), "{committed:?}");
    assert_eq!(outcome, outcome::DECLINED);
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
    bar_package_with("")
}

/// [`bar_package`], with `extra` at the end of its `.PKGINFO`.
fn bar_package_with(extra: &str) -> tempfile::NamedTempFile {
    package("bar", "any", extra)
}

/// A package file for `name` 1.0.0-1 that ships `usr/bin/<name>`.
fn package(name: &str, architecture: &str, extra: &str) -> tempfile::NamedTempFile {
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
    let pkginfo = format!(
        "pkgname = {name}\npkgbase = {name}\npkgver = 1.0.0-1\npkgdesc = An example package\n\
         url = https://example.org/\nbuilddate = 1733737242\n\
         packager = Foobar McFooface <foobar@mcfooface.org>\nsize = 4\narch = {architecture}\n\
         license = MIT\n"
    );
    add(".PKGINFO", format!("{pkginfo}{extra}").as_bytes(), false);
    add("usr/", b"", true);
    add("usr/bin/", b"", true);
    add(&format!("usr/bin/{name}"), format!("{name}\n").as_bytes(), false);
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
        let mut details = transaction.receive_plan_details().await.unwrap();
        let mut planned = transaction.receive_planned().await.unwrap();
        let mut finished = transaction.receive_finished().await.unwrap();
        transaction.start().await.unwrap();
        let signal = next(&mut details).await;
        let args = signal.args().unwrap();
        let details = Some((args.steps, args.disk_change));
        let steps = next(&mut planned).await.args().unwrap().steps;
        transaction.commit().await.unwrap();
        let outcome = next(&mut finished).await.args().unwrap().outcome;
        Seen { steps, details, outcome }
    });

    assert_eq!(seen.steps, [(step::INSTALL.to_owned(), "bar".to_owned(), "1.0.0-1".to_owned())]);
    let (details, _) = seen.details.unwrap();
    assert_eq!(details.len(), 1, "{details:?}");
    let detail = details.first().unwrap();
    assert_eq!(
        (detail.change.as_str(), detail.name.as_str(), detail.from.as_str(), detail.cause.as_str()),
        (change::INSTALL, "bar", "", cause::REQUESTED)
    );
    assert_eq!(seen.outcome, outcome::COMMITTED);
    assert_eq!(std::fs::read(system.root().join("usr/bin/bar")).unwrap(), b"bar\n");
    assert!(system.root().join("var/lib/pacman/local/bar-1.0.0-1").is_dir());
}

/// Every notice of a transaction, with its level and its message identifier, until `Finished`.
async fn notices_until_finished(
    transaction: &TransactionProxy<'_>,
    commit: bool,
) -> (Vec<(String, String)>, String) {
    let mut planned = transaction.receive_planned().await.unwrap();
    let mut notices = transaction.receive_notice().await.unwrap();
    let mut finished = transaction.receive_finished().await.unwrap();
    transaction.start().await.unwrap();
    if commit {
        next(&mut planned).await;
        transaction.commit().await.unwrap();
    }
    let outcome = next(&mut finished).await.args().unwrap().outcome;
    let mut seen = Vec::new();
    // Every notice was sent before `Finished`, on the same connection, so each one is queued.
    while let Some(Some(notice)) = futures_now(&mut notices) {
        let args = notice.args().unwrap();
        let message = piko_dbus::decode_message(&args.message).unwrap();
        seen.push((args.level.clone(), message.id().to_owned()));
    }
    (seen, outcome)
}

/// The next item of `stream` when one is ready, without waiting.
fn futures_now<S: Stream + Unpin>(stream: &mut S) -> Option<Option<S::Item>> {
    let waker = std::task::Waker::noop();
    let mut context = std::task::Context::from_waker(waker);
    match Pin::new(stream).poll_next(&mut context) {
        Poll::Ready(item) => Some(item),
        Poll::Pending => None,
    }
}

/// An unknown key in the `.PKGINFO` of a package file is a warning sent once, before the plan,
/// and the package is installed all the same, as libalpm warns and goes on.
#[test]
fn a_package_file_problem_is_sent_once_as_a_warning() {
    let _guard = Guard::new();
    let system = System::new();
    let package = bar_package_with("colour = blue\n");
    let (_server, client) = connect(true, service(system.conf()));
    let (notices, outcome) = zbus::block_on(async {
        let manager = ManagerProxy::new(&client).await.unwrap();
        let file = std::fs::File::open(package.path()).unwrap();
        let descriptor = zbus::Fd::from(std::os::fd::OwnedFd::from(file));
        let path = manager.install_files(&[descriptor], HashMap::new()).await.unwrap();
        let transaction = TransactionProxy::builder(&client).path(path).build().await.unwrap();
        notices_until_finished(&transaction, true).await
    });

    assert_eq!(outcome, outcome::COMMITTED);
    assert_eq!(notices, [(piko_dbus::level::WARNING.to_owned(), "txn-package-problem".to_owned())]);
}

/// A journal a previous transaction left refuses the next one, and the error comes with the
/// remedy the CLI prints: `piko report`.
#[test]
fn an_unfinished_transaction_is_refused_with_its_remedy() {
    let _guard = Guard::new();
    let system = System::new();
    std::fs::write(
        system.root().join("var/lib/pacman").join(piko_txn::journal::JOURNAL_FILE),
        "not a journal\n",
    )
    .unwrap();
    let (_server, client) = connect(true, service(system.conf()));
    let (notices, outcome) = zbus::block_on(async {
        let manager = ManagerProxy::new(&client).await.unwrap();
        let path = manager.remove(&["foo"], HashMap::new()).await.unwrap();
        let transaction = TransactionProxy::builder(&client).path(path).build().await.unwrap();
        notices_until_finished(&transaction, true).await
    });

    assert_eq!(outcome, outcome::REFUSED);
    let levels: Vec<&str> = notices.iter().map(|(level, _)| level.as_str()).collect();
    assert_eq!(levels, [piko_dbus::level::ERROR, piko_dbus::level::REMEDY], "{notices:?}");
    assert_eq!(notices.last().unwrap().1, "txn-remedy-unfinished");
    assert!(system.installed());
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

/// An update that `IgnorePkg` holds back is a warning, as the CLI prints it. Without it, the user
/// reads that there is nothing to do, and never learns of the new version.
#[test]
fn an_upgrade_that_ignore_pkg_holds_back_says_so() {
    let _guard = Guard::new();
    let system = System::new();
    let sync = system.root().join("var/lib/pacman/sync");
    std::fs::create_dir_all(&sync).unwrap();
    let desc = piko_db::fixture::PackageSpec::new("foo", "2.0.0-1").repo_desc();
    let archive = piko_db::fixture::gzip_tar(&[("foo-2.0.0-1/desc", desc.as_bytes())]);
    std::fs::write(sync.join("core.db"), archive).unwrap();
    let mut conf = std::fs::read_to_string(system.conf()).unwrap();
    conf.push_str("IgnorePkg = fo*\n[core]\nSigLevel = Never\nServer = https://example.org/core\n");
    std::fs::write(system.conf(), conf).unwrap();

    let (_server, client) = connect(true, service(system.conf()));
    let (notices, outcome) = zbus::block_on(async {
        let manager = ManagerProxy::new(&client).await.unwrap();
        let path = manager.upgrade(HashMap::new()).await.unwrap();
        let transaction = TransactionProxy::builder(&client).path(path).build().await.unwrap();
        notices_until_finished(&transaction, false).await
    });

    assert_eq!(outcome, outcome::NOTHING_TO_DO);
    let warning = (piko_dbus::level::WARNING.to_owned(), "solve-note-detailed".to_owned());
    assert_eq!(notices, [warning]);
}

/// The target of a removal that is a pattern says what it selected, before the plan.
#[test]
fn a_pattern_of_a_removal_says_what_it_selected() {
    let _guard = Guard::new();
    let system = System::new();
    let (_server, client) = connect(true, service(system.conf()));
    let (notices, outcome) = zbus::block_on(async {
        let manager = ManagerProxy::new(&client).await.unwrap();
        let path = manager.remove(&["fo*"], HashMap::new()).await.unwrap();
        let transaction = TransactionProxy::builder(&client).path(path).build().await.unwrap();
        notices_until_finished(&transaction, true).await
    });

    assert_eq!(outcome, outcome::COMMITTED);
    let note = (piko_dbus::level::NOTE.to_owned(), "solve-note-detailed".to_owned());
    assert_eq!(notices, [note]);
}

/// Installs `baz`, which depends on `foo`, beside `foo`. Returns its entry directory.
fn install_baz(system: &System) -> PathBuf {
    let entry = system.root().join("var/lib/pacman/local/baz-1.0.0-1");
    std::fs::create_dir_all(&entry).unwrap();
    let desc = piko_db::fixture::MINIMAL_DESC_V1
        .replacen("%NAME%\nfoo", "%NAME%\nbaz", 1)
        .replacen("%BASE%\nfoo", "%BASE%\nbaz", 1)
        .replacen("%VALIDATION%", "%DEPENDS%\nfoo\n\n%VALIDATION%", 1);
    std::fs::write(entry.join("desc"), desc).unwrap();
    std::fs::write(entry.join("files"), "%FILES%\n\n").unwrap();
    entry
}

/// An option reaches the plan: under `nodeps`, a target another package depends on is still
/// removed.
#[test]
fn a_removal_option_reaches_the_plan() {
    let system = System::new();
    install_baz(&system);

    let refused = remove_foo(&system, true, HashMap::new());
    assert_eq!(refused.outcome, outcome::REFUSED);
    assert!(system.installed());

    let options = HashMap::from([(piko_dbus::option::NODEPS, zbus::Variant::from(true))]);
    let removed = remove_foo(&system, true, options);
    assert_eq!(removed.outcome, outcome::COMMITTED);
    assert!(!system.installed());
}

/// Asks to remove `foo`, and returns the options of `RetryWith` if it came, and the outcome.
fn refused_removal_of_foo(system: &System) -> (Option<Vec<String>>, String) {
    let _guard = Guard::new();
    let (_server, client) = connect(true, service(system.conf()));
    zbus::block_on(async {
        let manager = ManagerProxy::new(&client).await.unwrap();
        let path = manager.remove(&["foo"], HashMap::new()).await.unwrap();
        let transaction = TransactionProxy::builder(&client).path(path).build().await.unwrap();
        let mut retry = transaction.receive_retry_with().await.unwrap();
        let mut finished = transaction.receive_finished().await.unwrap();
        transaction.start().await.unwrap();
        let outcome = next(&mut finished).await.args().unwrap().outcome;
        // `RetryWith` comes before `Finished`, when it comes.
        let retry = std::future::poll_fn(|context| {
            Poll::Ready(match Pin::new(&mut retry).poll_next(context) {
                Poll::Ready(Some(signal)) => Some(signal.args().unwrap().options),
                _ => None,
            })
        })
        .await;
        (retry, outcome)
    })
}

/// A removal that an installed package refuses names `cascade`, and `cascade` removes that
/// package too, with the reason in the plan.
#[test]
fn a_removal_its_dependent_refuses_names_cascade_and_cascade_removes_it() {
    let system = System::new();
    let baz = install_baz(&system);

    let (retry, outcome) = refused_removal_of_foo(&system);
    assert_eq!(retry, Some(vec![piko_dbus::option::CASCADE.to_owned()]));
    assert_eq!(outcome, outcome::REFUSED);
    assert!(system.installed());

    let options = HashMap::from([(piko_dbus::option::CASCADE, zbus::Variant::from(true))]);
    let removed = remove_foo(&system, true, options);
    let causes: Vec<(String, String)> =
        removed.details.unwrap().0.into_iter().map(|step| (step.name, step.cause)).collect();
    assert!(causes.contains(&("baz".to_owned(), piko_dbus::cause::CASCADED.to_owned())));
    assert_eq!(removed.outcome, outcome::COMMITTED);
    assert!(!system.installed());
    assert!(!baz.exists());
}

/// Calls `call` on a manager that serves `system` and authorizes everything.
fn with_manager<T>(system: &System, call: impl AsyncFnOnce(&ManagerProxy<'_>) -> T) -> T {
    let _guard = Guard::new();
    let (_server, client) = connect(true, service(system.conf()));
    zbus::block_on(async {
        let manager = ManagerProxy::new(&client).await.unwrap();
        call(&manager).await
    })
}

#[test]
fn a_pending_file_is_listed_read_and_merged() {
    let system = System::new().with_pacnew(b"mine\n", b"theirs\n");
    let root = system.root();
    let pacfile = root.join("etc/foo.conf.pacnew").display().to_string();

    with_manager(&system, async |manager| {
        let (entries, problems) = manager.list_pending().await.unwrap();
        assert!(problems.is_empty(), "{problems:?}");
        let expected = piko_dbus::PendingEntry {
            pacfile: pacfile.clone(),
            target: root.join("etc/foo.conf").display().to_string(),
            kind: "pacnew".to_owned(),
            package: "foo".to_owned(),
            version: "1.0.0-1".to_owned(),
            verdict: verdict::DIFFERS.to_owned(),
        };
        assert_eq!(entries, [expected]);

        let (failure, target_found, target, pacnew, base_found, _) =
            manager.read_pending(&pacfile).await.unwrap();
        assert!(failure.is_empty(), "{failure:?}");
        assert_eq!((target_found, target.as_slice()), (true, &b"mine\n"[..]));
        assert_eq!(pacnew, b"theirs\n");
        assert!(!base_found, "the history does not say where the file comes from");

        let failure = manager.merge_pending(&pacfile, &target, &pacnew, b"merged\n").await.unwrap();
        assert!(failure.is_empty(), "{failure:?}");
        assert!(manager.list_pending().await.unwrap().0.is_empty());
    });
    assert_eq!(std::fs::read(root.join("etc/foo.conf")).unwrap(), b"merged\n");
    assert!(!root.join("etc/foo.conf.pacnew").exists());
}

/// A file that changed after the caller read it is not written over. `ResolvePending` does not say
/// what the caller read, so it merges over the pair as it is.
#[test]
fn a_merge_of_a_pair_that_changed_since_is_refused() {
    let system = System::new().with_pacnew(b"mine\n", b"theirs\n");
    let root = system.root();
    let pacfile = root.join("etc/foo.conf.pacnew").display().to_string();

    with_manager(&system, async |manager| {
        let (_, _, target, pacnew, _, _) = manager.read_pending(&pacfile).await.unwrap();
        std::fs::write(root.join("etc/foo.conf"), b"mine, edited meanwhile\n").unwrap();

        let failure = manager.merge_pending(&pacfile, &target, &pacnew, b"merged\n").await.unwrap();
        assert_eq!(piko_dbus::decode_message(&failure).unwrap().id(), "txn-error-pair-changed");
        assert_eq!(std::fs::read(root.join("etc/foo.conf")).unwrap(), b"mine, edited meanwhile\n");
        assert!(root.join("etc/foo.conf.pacnew").exists());

        let failure =
            manager.resolve_pending(&pacfile, resolution::MERGE, b"merged\n").await.unwrap();
        assert!(failure.is_empty(), "{failure:?}");
    });
    assert_eq!(std::fs::read(root.join("etc/foo.conf")).unwrap(), b"merged\n");
}

/// A path the scan does not report, and a resolution that does not apply to the pair, are
/// refused, and change nothing.
#[test]
fn a_pending_file_is_found_by_a_fresh_scan_and_offered_its_resolutions_alone() {
    let system = System::new().with_pacnew(b"same\n", b"same\n");
    let root = system.root();
    let pacfile = root.join("etc/foo.conf.pacnew").display().to_string();
    let target = root.join("etc/foo.conf").display().to_string();

    with_manager(&system, async |manager| {
        let error = manager.read_pending(&target).await.unwrap_err();
        assert!(matches!(Error::from(error), Error::InvalidArguments(_)));
        let error = manager.resolve_pending(&target, resolution::REMOVE, &[]).await.unwrap_err();
        assert!(matches!(Error::from(error), Error::InvalidArguments(_)));
        // An identical pair can only lose its pending file.
        let error =
            manager.resolve_pending(&pacfile, resolution::OVERWRITE, &[]).await.unwrap_err();
        assert!(matches!(Error::from(error), Error::InvalidArguments(_)));
        assert!(root.join("etc/foo.conf.pacnew").exists());

        let failure = manager.resolve_pending(&pacfile, resolution::REMOVE, &[]).await.unwrap();
        assert!(failure.is_empty(), "{failure:?}");
    });
    assert!(!root.join("etc/foo.conf.pacnew").exists());
    assert_eq!(std::fs::read(root.join("etc/foo.conf")).unwrap(), b"same\n");
}

/// The accounts of a system are in no package. The service says so in the list, and refuses to
/// write over them whatever the caller sends.
#[test]
fn a_protected_file_can_only_lose_its_pending_file() {
    let accounts = b"root:x:0:0::/root:/bin/bash\nalice:x:1000:1000::/home/alice:/bin/bash\n";
    let system =
        System::new().with_pacnew_of("passwd", accounts, b"root:x:0:0::/root:/usr/bin/bash\n");
    let root = system.root();
    let pacfile = root.join("etc/passwd.pacnew").display().to_string();

    with_manager(&system, async |manager| {
        let (entries, _) = manager.list_pending().await.unwrap();
        let verdicts: Vec<&str> = entries.iter().map(|entry| entry.verdict.as_str()).collect();
        assert_eq!(verdicts, [verdict::PROTECTED]);

        for (resolution, merged) in
            [(resolution::OVERWRITE, &b""[..]), (resolution::MERGE, &b"merged\n"[..])]
        {
            let error = manager.resolve_pending(&pacfile, resolution, merged).await.unwrap_err();
            assert!(matches!(Error::from(error), Error::InvalidArguments(_)), "{resolution}");
        }
        assert_eq!(std::fs::read(root.join("etc/passwd")).unwrap(), accounts);

        let failure = manager.resolve_pending(&pacfile, resolution::REMOVE, &[]).await.unwrap();
        assert!(failure.is_empty(), "{failure:?}");
    });
    assert!(!root.join("etc/passwd.pacnew").exists());
    assert_eq!(std::fs::read(root.join("etc/passwd")).unwrap(), accounts);
}

/// A call that waits for polkit keeps an idle service running, so the caller gets the answer
/// the user authenticated for.
#[test]
fn a_call_that_waits_for_polkit_keeps_the_service_running() {
    let _guard = Guard::new();
    let system = System::new().with_pacnew(b"mine\n", b"theirs\n");
    let wait = Duration::from_secs(20);
    let idle = Duration::from_millis(100);
    let service =
        service_with(system.conf(), Timeouts { start: wait, answer: wait, confirm: wait, idle });
    let gate = Arc::new(Gate::default());
    let (_server, client) = connect_with(Authority::gate(Arc::clone(&gate)), Arc::clone(&service));
    let waiting = Arc::clone(&service);
    let exit = std::thread::spawn(move || waiting.wait_until_idle());
    let pacfile = system.root().join("etc/foo.conf.pacnew").display().to_string();
    let reading = std::thread::spawn(move || {
        zbus::block_on(async {
            let manager = ManagerProxy::new(&client).await.unwrap();
            manager.read_pending(&pacfile).await.map(|_| ())
        })
    });
    while !gate.asked() {
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(idle.saturating_mul(3));
    assert!(!exit.is_finished(), "the service exited while polkit asked");
    gate.open(true);
    assert!(reading.join().unwrap().is_ok());
    exit.join().unwrap();
}

/// A resolution is refused while a transaction runs.
#[test]
fn a_resolution_is_busy_while_a_transaction_runs() {
    let system = System::new().with_pacnew(b"mine\n", b"theirs\n");
    let service = service(system.conf());
    let (control, _receiver) = mpsc::channel();
    let _reserved = service.reserve(None, piko_net::Cancel::new(), control).unwrap();
    let (_server, client) = connect(true, service);
    let pacfile = system.root().join("etc/foo.conf.pacnew").display().to_string();
    let error = zbus::block_on(async {
        let manager = ManagerProxy::new(&client).await.unwrap();
        manager.resolve_pending(&pacfile, resolution::REMOVE, &[]).await.unwrap_err()
    });
    assert!(matches!(Error::from(error), Error::Busy(_)));
    assert!(system.root().join("etc/foo.conf.pacnew").exists());
}

/// A restart of services is refused while a transaction runs, and touches nothing on a root that is
/// not the one of the running system.
#[test]
fn services_restart_only_between_transactions_and_on_the_running_system() {
    let system = System::new();
    let service = service(system.conf());
    let (control, _receiver) = mpsc::channel();
    let reserved = service.reserve(None, piko_net::Cancel::new(), control).unwrap();
    let (_server, client) = connect(true, service);
    zbus::block_on(async {
        let manager = ManagerProxy::new(&client).await.unwrap();
        let error = manager.restart_services(&["sshd.service"]).await.unwrap_err();
        assert!(matches!(Error::from(error), Error::Busy(_)));

        drop(reserved);
        let (failure, output) = manager.restart_services(&["sshd.service"]).await.unwrap();
        assert!(failure.is_empty(), "{failure:?}");
        assert!(output.is_empty(), "{output:?}");
    });
}

/// A transaction that starts while polkit asks about a resolution makes that resolution busy:
/// the service is asked again once polkit has answered.
#[test]
fn a_transaction_that_starts_while_polkit_asks_makes_the_resolution_busy() {
    let _guard = Guard::new();
    let system = System::new().with_pacnew(b"mine\n", b"theirs\n");
    let service = service(system.conf());
    let gate = Arc::new(Gate::default());
    let (_server, client) = connect_with(Authority::gate(Arc::clone(&gate)), Arc::clone(&service));
    let pacfile = system.root().join("etc/foo.conf.pacnew").display().to_string();
    let resolving = std::thread::spawn(move || {
        zbus::block_on(async {
            let manager = ManagerProxy::new(&client).await.unwrap();
            manager.resolve_pending(&pacfile, resolution::REMOVE, &[]).await.map(|_| ())
        })
    });
    while !gate.asked() {
        std::thread::sleep(Duration::from_millis(10));
    }
    let (control, _receiver) = mpsc::channel();
    let _reserved = service.reserve(None, piko_net::Cancel::new(), control).unwrap();
    gate.open(true);
    let error = resolving.join().unwrap().unwrap_err();
    assert!(matches!(Error::from(error), Error::Busy(_)));
    assert!(system.root().join("etc/foo.conf.pacnew").exists());
}

/// Installs `bar` from its package file with `options`, commits the plan, and returns the
/// `FileConflicts` signal if one came, and the outcome.
fn install_bar(
    system: &System,
    options: HashMap<&str, zbus::Variant<'_>>,
) -> (Option<(Vec<piko_dbus::ConflictEntry>, u64)>, String) {
    let _guard = Guard::new();
    let package = bar_package();
    let (_server, client) = connect(true, service(system.conf()));
    zbus::block_on(async {
        let manager = ManagerProxy::new(&client).await.unwrap();
        let file = std::fs::File::open(package.path()).unwrap();
        let descriptor = zbus::Fd::from(std::os::fd::OwnedFd::from(file));
        let path = manager.install_files(&[descriptor], options).await.unwrap();
        let transaction = TransactionProxy::builder(&client).path(path).build().await.unwrap();
        let mut conflicts = transaction.receive_file_conflicts().await.unwrap();
        let mut planned = transaction.receive_planned().await.unwrap();
        let mut finished = transaction.receive_finished().await.unwrap();
        transaction.start().await.unwrap();
        next(&mut planned).await;
        transaction.commit().await.unwrap();
        let outcome = next(&mut finished).await.args().unwrap().outcome;
        // `FileConflicts` comes before `Finished`, when it comes.
        let conflicts = std::future::poll_fn(|context| {
            Poll::Ready(match Pin::new(&mut conflicts).poll_next(context) {
                Poll::Ready(Some(signal)) => {
                    let args = signal.args().unwrap();
                    Some((args.conflicts, args.total))
                }
                _ => None,
            })
        })
        .await;
        (conflicts, outcome)
    })
}

/// A file no package owns stops the install, and the caller gets the path. `overwrite`
/// releases it.
#[test]
fn a_file_conflict_is_sent_and_overwrite_releases_it() {
    let system = System::new();
    let bar = system.root().join("usr/bin/bar");
    std::fs::write(&bar, "mine\n").unwrap();

    let (conflicts, outcome) = install_bar(&system, HashMap::new());
    let expected = piko_dbus::ConflictEntry {
        package: "bar".to_owned(),
        path: "usr/bin/bar".to_owned(),
        blocker: piko_dbus::blocker::FILESYSTEM.to_owned(),
        other: String::new(),
    };
    assert_eq!(conflicts, Some((vec![expected], 1)));
    assert_eq!(outcome, outcome::REFUSED);
    assert_eq!(std::fs::read_to_string(&bar).unwrap(), "mine\n");

    // The pattern a frontend builds from the path the refusal named.
    let pattern = piko_txn::conflict::Overwrite::exact_pattern("usr/bin/bar");
    let patterns = zbus::Variant::from(vec![pattern]);
    let (conflicts, outcome) = install_bar(&system, HashMap::from([("overwrite", patterns)]));
    assert_eq!((conflicts, outcome.as_str()), (None, outcome::COMMITTED));
    assert_eq!(std::fs::read_to_string(&bar).unwrap(), "bar\n");
}

/// A system where `baz`, a package of the repository `core`, needs a library that `foo` holds.
fn system_with_a_library() -> System {
    use piko_db::fixture::{ElfSpec, PackageSpec, gzip_tar};
    let system = System::new();
    let entry = install_baz(&system);
    let root = system.root();
    let soname = "libfoo.so.1";
    let foo = "%FILES%\nusr/\nusr/bin/\nusr/bin/foo\nusr/lib/\nusr/lib/libfoo.so.1\n\n";
    std::fs::write(root.join("var/lib/pacman/local/foo-1.0.0-1/files"), foo).unwrap();
    std::fs::write(entry.join("files"), "%FILES%\nusr/\nusr/bin/\nusr/bin/baz\n\n").unwrap();
    std::fs::create_dir_all(root.join("usr/lib")).unwrap();
    let library = ElfSpec { soname: Some(soname), ..ElfSpec::default() };
    std::fs::write(root.join("usr/lib").join(soname), library.build()).unwrap();
    let program = ElfSpec { needed: &[soname], ..ElfSpec::default() };
    std::fs::write(root.join("usr/bin/baz"), program.build()).unwrap();

    let baz = PackageSpec::new("baz", "1.0.0-1").depends(["foo"]);
    let archive = gzip_tar(&[("baz-1.0.0-1/desc", baz.repo_desc().as_bytes())]);
    std::fs::create_dir_all(root.join("var/lib/pacman/sync")).unwrap();
    std::fs::write(root.join("var/lib/pacman/sync/core.db"), archive).unwrap();
    let mut conf = std::fs::read_to_string(system.conf()).unwrap();
    conf.push_str("[core]\nSigLevel = Never\nServer = https://example.org/core\n");
    std::fs::write(system.conf(), conf).unwrap();
    system
}

/// A new `foo` drops the library that `baz` needs. The commit is refused and `RetryWith` names the
/// option, with which the same request goes on and warns.
#[test]
fn a_lost_library_refuses_the_commit_and_names_the_option_that_lets_it_go_on() {
    let system = system_with_a_library();
    let library = system.root().join("usr/lib/libfoo.so.1");
    // `foo` 1.0.0-1 again, without its library.
    let package = package("foo", "any", "");
    let install = |options: HashMap<&'static str, zbus::Variant<'static>>| {
        let _guard = Guard::new();
        let (_server, client) = connect(true, service(system.conf()));
        zbus::block_on(async {
            let manager = ManagerProxy::new(&client).await.unwrap();
            let file = std::fs::File::open(package.path()).unwrap();
            let descriptor = zbus::Fd::from(std::os::fd::OwnedFd::from(file));
            let path = manager.install_files(&[descriptor], options).await.unwrap();
            let transaction = TransactionProxy::builder(&client).path(path).build().await.unwrap();
            let mut retry = transaction.receive_retry_with().await.unwrap();
            let mut notices = transaction.receive_notice().await.unwrap();
            let mut planned = transaction.receive_planned().await.unwrap();
            let mut finished = transaction.receive_finished().await.unwrap();
            transaction.start().await.unwrap();
            next(&mut planned).await;
            transaction.commit().await.unwrap();
            let outcome = next(&mut finished).await.args().unwrap().outcome;
            // Each other signal comes before `Finished`.
            std::future::poll_fn(|context| {
                let mut options = Vec::new();
                while let Poll::Ready(Some(signal)) = Pin::new(&mut retry).poll_next(context) {
                    options.extend(signal.args().unwrap().options);
                }
                let mut said = Vec::new();
                while let Poll::Ready(Some(signal)) = Pin::new(&mut notices).poll_next(context) {
                    let args = signal.args().unwrap();
                    let message = piko_dbus::decode_message(&args.message).unwrap();
                    said.push((args.level.clone(), message.id().to_owned()));
                }
                Poll::Ready((options, said, outcome.clone()))
            })
            .await
        })
    };
    let notice = |level: &str, id: &str| (level.to_owned(), id.to_owned());

    let (options, said, outcome) = install(HashMap::new());
    assert_eq!(outcome, outcome::REFUSED, "{said:?}");
    assert_eq!(options, [piko_dbus::option::ALLOW_BROKEN_LINKS]);
    let refusal = [
        notice(piko_dbus::level::ERROR, "txn-error-broken-links"),
        notice(piko_dbus::level::REMEDY, "txn-remedy-update"),
    ];
    assert_eq!(said, refusal);
    assert!(library.exists());

    let allowed = [(piko_dbus::option::ALLOW_BROKEN_LINKS, zbus::Variant::from(true))];
    let (options, said, outcome) = install(HashMap::from(allowed));
    assert_eq!(outcome, outcome::COMMITTED, "{said:?}");
    assert!(options.is_empty());
    assert_eq!(said, [notice(piko_dbus::level::WARNING, "txn-links-removed")]);
    assert!(!library.exists());
}

/// The listing needs the list-keys action alone, and reads the keyring `pacman.conf` names.
/// A caller polkit refuses gets nothing.
#[test]
fn the_keys_are_listed_with_the_list_keys_action_alone() {
    let system = System::new();
    let _guard = Guard::new();
    let (_server, refused) = connect(false, service(system.conf()));
    let error = zbus::block_on(async {
        let manager = ManagerProxy::new(&refused).await.unwrap();
        manager.list_keys().await.unwrap_err()
    });
    assert_eq!(Error::from(error), Error::NotAuthorized(piko_dbus::action::LIST_KEYS.to_owned()));

    let only_keys = Authority::only(vec![piko_dbus::action::LIST_KEYS]);
    let (_server, client) = connect_with(only_keys, service(system.conf()));
    let (error, home, keys, problems) = zbus::block_on(async {
        let manager = ManagerProxy::new(&client).await.unwrap();
        manager.list_keys().await.unwrap()
    });
    assert!(error.is_empty(), "{:?}", piko_dbus::decode_message(&error));
    assert_eq!(PathBuf::from(home), system.root().join("etc/pacman.d/gnupg/"));
    assert!(keys.is_empty());
    assert!(problems.is_empty());
}

/// A keyring that cannot be opened is a message, not an error of the call.
#[test]
fn a_keyring_that_cannot_be_opened_is_a_message() {
    let system = System::new();
    std::fs::remove_dir(system.root().join("etc/pacman.d/gnupg")).unwrap();
    let (error, _, keys, _) =
        with_manager(&system, async |manager| manager.list_keys().await).unwrap();
    assert!(!error.is_empty());
    assert!(piko_dbus::decode_message(&error).is_ok());
    assert!(keys.is_empty());
}

/// The list needs the list action alone; reading a file still needs the merge action.
#[test]
fn the_pending_files_are_listed_with_the_list_action_alone() {
    let system = System::new().with_pacnew(b"mine\n", b"theirs\n");
    let _guard = Guard::new();
    let only_list = Authority::only(vec![piko_dbus::action::LIST_PENDING]);
    let (_server, client) = connect_with(only_list, service(system.conf()));
    zbus::block_on(async {
        let manager = ManagerProxy::new(&client).await.unwrap();
        let (entries, problems) = manager.list_pending().await.unwrap();
        assert_eq!((entries.len(), problems.len()), (1, 0));
        let pacfile = &entries.first().unwrap().pacfile;
        let error = manager.read_pending(pacfile).await.unwrap_err();
        assert_eq!(Error::from(error), Error::NotAuthorized(piko_dbus::action::MERGE.to_owned()));
    });
}

/// Undoes the last transaction of `system`, allowed `actions`: what the service said, by level and
/// message identifier, and what the plan held.
fn undo(system: &System, actions: Vec<&'static str>) -> (Vec<(String, String)>, Seen) {
    let _guard = Guard::new();
    let (_server, client) = connect_with(Authority::only(actions), service(system.conf()));
    zbus::block_on(async {
        let manager = ManagerProxy::new(&client).await.unwrap();
        let path = manager.undo(HashMap::new()).await.unwrap();
        let transaction = TransactionProxy::builder(&client).path(path).build().await.unwrap();
        let mut notices = transaction.receive_notice().await.unwrap();
        let mut planned = transaction.receive_planned().await.unwrap();
        let mut finished = transaction.receive_finished().await.unwrap();
        transaction.start().await.unwrap();
        let ended = std::future::poll_fn(|context| {
            if let Poll::Ready(signal) = Pin::new(&mut planned).poll_next(context) {
                return Poll::Ready(Ok(signal.unwrap().args().unwrap().steps));
            }
            Pin::new(&mut finished)
                .poll_next(context)
                .map(|signal| Err(signal.unwrap().args().unwrap().outcome))
        })
        .await;
        let seen = match ended {
            Err(outcome) => Seen { steps: Vec::new(), details: None, outcome },
            Ok(steps) => {
                let outcome = if transaction.commit().await.is_ok() {
                    next(&mut finished).await.args().unwrap().outcome
                } else {
                    "not authorized".to_owned()
                };
                Seen { steps, details: None, outcome }
            }
        };
        let mut said = Vec::new();
        while let Some(Some(signal)) = futures_now(&mut notices) {
            let args = signal.args().unwrap();
            let id = piko_dbus::decode_message(&args.message).unwrap().id().to_owned();
            said.push((args.level.clone(), id));
        }
        (said, seen)
    })
}

/// `Commit` asks for the undo action. The plan says which transaction it undoes, and what does
/// not come back.
#[test]
fn an_undo_reverses_the_last_transaction_with_its_own_action() {
    use piko_dbus::{action, level};

    let system = System::new();
    let conf = std::fs::read_to_string(system.conf()).unwrap() + "SigLevel = Never\n";
    std::fs::write(system.conf(), conf).unwrap();
    let (said, seen) = undo(&system, vec![action::PLAN]);
    assert_eq!(seen.outcome, outcome::REFUSED);
    assert_eq!(said, [(level::ERROR.to_owned(), "txn-undo-nothing".to_owned())]);

    let seen = remove_foo(&system, true, HashMap::new());
    assert_eq!(seen.outcome, outcome::COMMITTED);
    let (said, seen) = undo(&system, vec![action::PLAN]);
    assert_eq!(seen.outcome, outcome::REFUSED);
    let ids: Vec<&str> = said.iter().map(|(_, id)| id.as_str()).collect();
    assert_eq!(ids, ["txn-undo-not-cached", "txn-undo-remedy-not-cached"]);

    let cached = system.root().join("var/cache/pacman/pkg/foo-1.0.0-1-x86_64.pkg.tar");
    std::fs::copy(package("foo", "x86_64", "").path(), cached).unwrap();
    let (said, seen) = undo(&system, vec![action::PLAN, action::REMOVE]);
    assert_eq!(seen.outcome, "not authorized");
    assert!(!system.installed());
    let ids: Vec<&str> = said.iter().map(|(_, id)| id.as_str()).collect();
    assert_eq!(ids, ["txn-undo-subject", "txn-undo-limits", "txn-undo-partial-upgrade"]);
    assert_eq!(seen.steps, [(step::INSTALL.to_owned(), "foo".to_owned(), "1.0.0-1".to_owned())]);

    let (_, seen) = undo(&system, vec![action::PLAN, action::UNDO]);
    assert_eq!(seen.outcome, outcome::COMMITTED);
    assert!(system.installed());
}
