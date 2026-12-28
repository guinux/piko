//! The conversation with the piko service: one call of its manager, then the signals of the
//! transaction that call creates.
//!
//! The window never changes the system itself. It asks `piko-daemon`, which runs as root, asks
//! polkit, and sends a signal for each step of the transaction. This module turns those signals
//! into [`Event`]s, and holds no decision of its own.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::pin::Pin;
use std::task::Poll;

use piko_dbus::{ManagerProxy, TransactionProxy, WireMessage, decode_message};
use piko_i18n::Message;
use zbus::export::futures_core::Stream;
use zbus::message::Type;
use zbus::names::{BusName, OwnedUniqueName, UniqueName};
use zbus::{MatchRule, MessageStream, ObjectPath, OwnedObjectPath, Variant};

/// What the user asks the service to do.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Request {
    /// Install these packages from the repositories, by name.
    Install(Vec<String>),
    InstallFiles(Vec<PathBuf>),
    /// Remove these installed packages, by name.
    Remove(Vec<String>),
    /// Upgrade every package the repositories have moved on from.
    Upgrade {
        /// Whether the service downloads the repository databases first: the updates the window
        /// shows come from a check for updates, which changes nothing in the system's.
        refresh: bool,
        /// The updates the window listed when the user asked: the new version of each package, by
        /// name. The service never gets them: its plan is compared with them.
        listed: BTreeMap<String, String>,
    },
    /// Undo the last transaction that is not undone.
    Undo,
    /// Download the repository databases again: those the mirror changed, or every one when
    /// `force` is set, as `pacman -Syy` does.
    Refresh {
        /// Whether every database is downloaded, changed or not.
        force: bool,
    },
}

/// The options of a request, apart from its targets.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Options {
    /// The `overwrite` patterns, for a request that installs files.
    pub(crate) overwrite: Vec<String>,
    /// The `allow-broken-links` option, for an install or an upgrade: go on when a package loses a
    /// library it needs.
    pub(crate) allow_broken_links: bool,
    /// The `cascade` option, for a removal: remove the packages that need a target too.
    pub(crate) cascade: bool,
    /// The `recursive` option, for a removal: remove the dependencies nothing else needs too.
    pub(crate) recursive: bool,
}

/// A choice the plan needs: the `Question` signal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Question {
    /// The number the answer names.
    pub(crate) id: u32,
    /// One of `piko_dbus::question`.
    pub(crate) kind: String,
    /// What the question is about: a group, or a dependency.
    pub(crate) subject: String,
    /// The choices, in the order the service gave them.
    pub(crate) choices: Vec<String>,
    /// The indices the service takes when the answer is not one of the choices.
    pub(crate) defaults: Vec<u32>,
}

/// One step of the plan: the `Planned` signal holds a list of them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Step {
    /// One of `piko_dbus::step`.
    pub(crate) action: String,
    pub(crate) name: String,
    /// The version the step installs, or the version it removes.
    pub(crate) version: String,
}

/// The plan: the `Planned` signal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Planned {
    /// The steps, in the order they run.
    pub(crate) steps: Vec<Step>,
    /// The removed packages `HoldPkg` covers.
    pub(crate) held: Vec<String>,
    /// The bytes to download.
    pub(crate) download: u64,
}

/// One step of `PlanDetails`, as the service described it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Detail {
    /// One of `piko_dbus::change`.
    pub(crate) change: String,
    pub(crate) name: String,
    /// The version the step installs, or the version it removes.
    pub(crate) version: String,
    /// The installed version a change replaces, or nothing.
    pub(crate) from: String,
    /// The bytes still to download.
    pub(crate) download: u64,
    /// The installed size of the incoming or the removed version.
    pub(crate) installed: u64,
    /// The installed size of the version a change replaces.
    pub(crate) replaced: u64,
    /// One of `piko_dbus::cause`, or nothing.
    pub(crate) cause: String,
    /// The package the cause names, or nothing.
    pub(crate) cause_package: String,
}

/// What the service says about each step of the plan: the `PlanDetails` signal.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Details {
    /// The steps, in the order they run.
    pub(crate) steps: Vec<Detail>,
    /// How many bytes the packages take more on the disk, or fewer when negative.
    pub(crate) disk_change: i64,
}

/// How far the transaction is: the `Progress` signal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Progress {
    /// One of `piko_dbus::phase`.
    pub(crate) phase: String,
    /// What the signal is about: a file, a package, or nothing.
    pub(crate) subject: String,
    pub(crate) done: u64,
    pub(crate) total: u64,
}

/// What a scriptlet printed: the `ScriptletOutput` signal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Scriptlet {
    pub(crate) package: String,
    /// The scriptlet function, such as `post_install`.
    pub(crate) kind: String,
    pub(crate) succeeded: bool,
    pub(crate) lines: Vec<String>,
}

/// One path that refused the commit: an entry of the `FileConflicts` signal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Conflict {
    /// The package that ships the path.
    pub(crate) package: String,
    /// The path, relative to the root.
    pub(crate) path: String,
    /// One of `piko_dbus::blocker`.
    pub(crate) blocker: String,
    /// The package or the directory the blocker names, or nothing.
    pub(crate) other: String,
}

/// Why the service could not be asked, or stopped answering.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Failure {
    /// Another transaction runs.
    Busy,
    /// The service exits, and the next call starts a new one.
    Stopping,
    /// polkit did not authorize the user.
    NotAuthorized,
    /// The user dismissed the authentication dialog of polkit.
    Dismissed,
    /// The service cannot be reached: the reason, in English, as the bus gives it.
    Unavailable(String),
    /// The service left the bus before the end of the transaction: it crashed, or was killed.
    Stopped,
    /// A package file cannot be opened: its path and the reason.
    File(PathBuf, String),
    /// Any other error of the bus or the service, in English, as it is given.
    Other(String),
}

/// What happens to a transaction, in the order the service says it.
#[derive(Debug)]
pub(crate) enum Event {
    /// The service authorized the request and created the transaction. The proxy answers
    /// questions, commits and cancels it.
    Opened(TransactionProxy<'static>),
    Question(Question),
    /// A sentence for the user: its level, one of `piko_dbus::level`, and the message, or
    /// `None` when the message cannot be read.
    Notice(String, Option<Message>),
    /// What each step of the plan does, sent before the plan.
    PlanDetails(Details),
    /// The plan, which waits for a commit.
    Planned(Planned),
    /// The paths that refused the commit, at most `piko_dbus::MAX_CONFLICTS`, and how many
    /// there are.
    FileConflicts(Vec<Conflict>, u64),
    /// The options that can make the same request succeed, each a key of `piko_dbus::option`,
    /// sent before the end of a refused plan.
    RetryWith(Vec<String>),
    /// The `.pacnew` and `.pacsave` files the commit left, absolute, sent before the end.
    PendingLeft(Vec<String>),
    /// The installed packages that call for a restart, sent before the end.
    RestartAdvised(Vec<String>),
    /// The services that still run a file the commit replaced, sent before the end.
    ServicesStale(Vec<String>),
    Progress(Progress),
    /// What a scriptlet printed, once the commit is over.
    Scriptlet(Scriptlet),
    /// One line a scriptlet printed, as it is printed: its package, its function and the
    /// line.
    ScriptletLine(String, String, String),
    /// One line a hook printed, as it is printed. The hook is the one the last `Progress` of
    /// the hooks named.
    HookLine(String),
    /// One database of a refresh is done: its file name and one of `piko_dbus::refreshed`.
    Refreshed(String, String),
    /// The end of the transaction: one of `piko_dbus::outcome`.
    Finished(String),
    /// The service could not be asked, or stopped answering. Nothing follows.
    Failed(Failure),
}

/// Asks the service for `request`, with `options`, and gives each event of the transaction to
/// `out`, up to and including `Finished` or `Failed`.
pub(crate) async fn run(request: Request, options: Options, out: impl Fn(Event)) {
    let ended = match zbus::Connection::system().await {
        Ok(connection) => converse(&connection, &request, options, &out).await,
        Err(error) => Err(unavailable(error)),
    };
    if let Err(failure) = ended {
        out(Event::Failed(failure));
    }
}

async fn converse(
    connection: &zbus::Connection,
    request: &Request,
    options: Options,
    out: &impl Fn(Event),
) -> Result<(), Failure> {
    let manager = ManagerProxy::new(connection).await.map_err(unavailable)?;
    let path = call(&manager, request, options).await?;
    let bus = zbus::fdo::DBusProxy::new(connection).await.map_err(failure)?;
    let service = owner(&bus, manager.inner().destination()).await?;

    // Both are subscribed before `Start`, so no signal is missed. A service that left before the
    // second one makes `Start` fail.
    let rule = signals_of(&service, &path).map_err(failure)?;
    let signals = MessageStream::for_match_rule(rule, connection, None).await.map_err(failure)?;
    // A unique name never comes back, so any change of its owner is its end.
    let departure = bus
        .receive_name_owner_changed_with_args(&[(0, service.as_str())])
        .await
        .map_err(failure)?;
    let transaction =
        TransactionProxy::builder(connection).path(path).build().await.map_err(failure)?;
    out(Event::Opened(transaction.clone()));
    transaction.start().await.map_err(failure)?;
    follow(signals, departure, out).await
}

/// Gives the event of each of `signals` to `out`, up to and including `Finished`.
///
/// `departure` yields when the service leaves the bus. The bus stays open then, so `signals`
/// alone would wait for ever.
async fn follow(
    mut signals: impl Stream<Item = zbus::Result<zbus::Message>> + Unpin,
    mut departure: impl Stream + Unpin,
    out: &impl Fn(Event),
) -> Result<(), Failure> {
    let mut left = false;
    loop {
        let next = std::future::poll_fn(|context| {
            // Asked before the signals: zbus queues the messages in the order of the bus, so each
            // signal the service sent before it left, `Finished` too, is then in the queue.
            left = left || Pin::new(&mut departure).poll_next(context).is_ready();
            match Pin::new(&mut signals).poll_next(context) {
                Poll::Pending if left => Poll::Ready(Err(Failure::Stopped)),
                signal => signal.map(Ok),
            }
        })
        .await?;
        let Some(message) = next else {
            return Err(Failure::Unavailable("the connection to the system bus closed".to_owned()));
        };
        let message = message.map_err(failure)?;
        if let Some(event) = event(&message).map_err(failure)? {
            let finished = matches!(event, Event::Finished(_));
            out(event);
            if finished {
                return Ok(());
            }
        }
    }
}

/// The unique name of the connection that owns `name` now: the service that answered the call,
/// and that owns the transaction it created.
async fn owner(
    bus: &zbus::fdo::DBusProxy<'_>,
    name: &BusName<'_>,
) -> Result<OwnedUniqueName, Failure> {
    bus.get_name_owner(name.clone()).await.map_err(|error| failure(error.into()))
}

/// The rule that selects the signals of the transaction at `path`, sent by `service` alone.
///
/// The system bus lets every client send a signal to any other, and the path of a transaction
/// is easy to guess. A rule with no sender would take a plan, a question or an end that another
/// program sent, and show it as the service's. zbus gives the stream only the messages the rule
/// matches, and it matches a unique name only: the well-known name of the service would match
/// any sender.
fn signals_of<'a>(
    service: &'a UniqueName<'_>,
    path: &'a ObjectPath<'_>,
) -> zbus::Result<MatchRule<'a>> {
    MatchRule::builder()
        .msg_type(Type::Signal)
        .sender(service.as_ref())
        .interface(piko_dbus::TRANSACTION_INTERFACE)
        .path(path.as_ref())
        .build()
}

/// Whether `request` takes `overwrite` patterns: the requests that install files.
pub(crate) const fn overwrites(request: &Request) -> bool {
    matches!(
        request,
        Request::Install(_) | Request::InstallFiles(_) | Request::Upgrade { .. } | Request::Undo
    )
}

/// Whether `request` takes `allow-broken-links`: an undo is never refused for a library.
pub(crate) const fn checks_links(request: &Request) -> bool {
    matches!(request, Request::Install(_) | Request::InstallFiles(_) | Request::Upgrade { .. })
}

/// Calls the method of the manager `request` names, and returns the path of the transaction.
async fn call(
    manager: &ManagerProxy<'_>,
    request: &Request,
    wanted: Options,
) -> Result<OwnedObjectPath, Failure> {
    fn names(names: &[String]) -> Vec<&str> {
        names.iter().map(String::as_str).collect()
    }
    let mut options = HashMap::<&str, Variant<'_>>::new();
    if !wanted.overwrite.is_empty() && overwrites(request) {
        options.insert(piko_dbus::option::OVERWRITE, Variant::from(wanted.overwrite));
    }
    if wanted.allow_broken_links && checks_links(request) {
        options.insert(piko_dbus::option::ALLOW_BROKEN_LINKS, Variant::from(true));
    }
    if matches!(request, Request::Remove(_)) {
        if wanted.cascade {
            options.insert(piko_dbus::option::CASCADE, Variant::from(true));
        }
        if wanted.recursive {
            options.insert(piko_dbus::option::RECURSIVE, Variant::from(true));
        }
    }
    let called = match request {
        Request::Install(targets) => manager.install(&names(targets), options).await,
        Request::Remove(targets) => manager.remove(&names(targets), options).await,
        Request::Upgrade { refresh, .. } => {
            if *refresh {
                options.insert(piko_dbus::option::REFRESH, Variant::from(true));
            }
            manager.upgrade(options).await
        }
        Request::Undo => manager.undo(options).await,
        Request::Refresh { force } => {
            if *force {
                options.insert(piko_dbus::option::FORCE, Variant::from(true));
            }
            manager.refresh(options).await
        }
        Request::InstallFiles(paths) => {
            // Each file is opened with the rights of the user, and only its descriptor goes to
            // the service.
            let mut files = Vec::with_capacity(paths.len());
            for path in paths {
                let file = std::fs::File::open(path)
                    .map_err(|error| Failure::File(path.clone(), error.to_string()))?;
                files.push(zbus::Fd::from(std::os::fd::OwnedFd::from(file)));
            }
            manager.install_files(&files, options).await
        }
    };
    called.map_err(failure)
}

/// The event `message` carries, or `None` for a signal this version does not know.
fn event(message: &zbus::Message) -> zbus::Result<Option<Event>> {
    let header = message.header();
    let Some(member) = header.member() else { return Ok(None) };
    let body = message.body();
    let event = match member.as_str() {
        "Question" => {
            let (id, kind, subject, choices, defaults) = body.deserialize()?;
            Event::Question(Question { id, kind, subject, choices, defaults })
        }
        "Notice" => {
            let (level, wire): (String, WireMessage) = body.deserialize()?;
            Event::Notice(level, decode_message(&wire).ok())
        }
        "Planned" => {
            let (steps, held, download): (Vec<(String, String, String)>, Vec<String>, u64) =
                body.deserialize()?;
            let steps = steps
                .into_iter()
                .map(|(action, name, version)| Step { action, name, version })
                .collect();
            Event::Planned(Planned { steps, held, download })
        }
        "PlanDetails" => {
            let (steps, disk_change): (Vec<piko_dbus::StepEntry>, i64) = body.deserialize()?;
            let steps = steps
                .into_iter()
                .map(|step| Detail {
                    change: step.change,
                    name: step.name,
                    version: step.version,
                    from: step.from,
                    download: step.download,
                    installed: step.installed_size,
                    replaced: step.replaced_size,
                    cause: step.cause,
                    cause_package: step.cause_package,
                })
                .collect();
            Event::PlanDetails(Details { steps, disk_change })
        }
        "FileConflicts" => {
            let (entries, total): (Vec<piko_dbus::ConflictEntry>, u64) = body.deserialize()?;
            let conflicts = entries
                .into_iter()
                .map(|entry| Conflict {
                    package: entry.package,
                    path: entry.path,
                    blocker: entry.blocker,
                    other: entry.other,
                })
                .collect();
            Event::FileConflicts(conflicts, total)
        }
        "RetryWith" => Event::RetryWith(body.deserialize()?),
        "PendingLeft" => Event::PendingLeft(body.deserialize()?),
        "RestartAdvised" => Event::RestartAdvised(body.deserialize()?),
        "ServicesStale" => Event::ServicesStale(body.deserialize()?),
        "Progress" => {
            let (phase, subject, done, total) = body.deserialize()?;
            Event::Progress(Progress { phase, subject, done, total })
        }
        "ScriptletOutput" => {
            let (package, kind, succeeded, lines) = body.deserialize()?;
            Event::Scriptlet(Scriptlet { package, kind, succeeded, lines })
        }
        "ScriptletLine" => {
            let (package, kind, line) = body.deserialize()?;
            Event::ScriptletLine(package, kind, line)
        }
        "HookLine" => {
            let (_hook, line): (String, String) = body.deserialize()?;
            Event::HookLine(line)
        }
        "DatabaseRefreshed" => {
            let (file, result) = body.deserialize()?;
            Event::Refreshed(file, result)
        }
        "Finished" => Event::Finished(body.deserialize()?),
        _ => return Ok(None),
    };
    Ok(Some(event))
}

pub(crate) fn failure(error: zbus::Error) -> Failure {
    match piko_dbus::Error::from(error) {
        piko_dbus::Error::Busy(_) => Failure::Busy,
        piko_dbus::Error::Stopping(_) => Failure::Stopping,
        piko_dbus::Error::NotAuthorized(_) => Failure::NotAuthorized,
        piko_dbus::Error::Dismissed(_) => Failure::Dismissed,
        piko_dbus::Error::ZBus(zbus::Error::MethodError(name, text, _))
            if name.as_str() == "org.freedesktop.DBus.Error.ServiceUnknown"
                || name.as_str() == "org.freedesktop.DBus.Error.NameHasNoOwner" =>
        {
            Failure::Unavailable(text.unwrap_or_else(|| name.to_string()))
        }
        other => Failure::Other(other.to_string()),
    }
}

/// The failure of a connection to the system bus.
pub(crate) fn unavailable(error: zbus::Error) -> Failure {
    Failure::Unavailable(error.to_string())
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use std::cell::Cell;
    use std::collections::VecDeque;
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};
    use std::task::{Context, Waker};
    use std::time::Duration;

    use super::*;

    /// A stream that yields what it holds, then waits for ever.
    struct Queue<T>(VecDeque<T>);

    impl<T: Unpin> Stream for Queue<T> {
        type Item = T;

        fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<T>> {
            self.0.pop_front().map_or(Poll::Pending, |item| Poll::Ready(Some(item)))
        }
    }

    /// What [`follow`] answers at once to `signals`, and how many events it gave.
    fn followed(signals: &[zbus::Message], left: bool) -> (Poll<Result<(), Failure>>, usize) {
        let signals = Queue(signals.iter().cloned().map(Ok).collect());
        let departure = Queue(left.then_some(()).into_iter().collect());
        let events = Cell::new(0_usize);
        let out = |_| events.set(events.get().saturating_add(1));
        let answer = std::pin::pin!(follow(signals, departure, &out))
            .poll(&mut Context::from_waker(Waker::noop()));
        (answer, events.into_inner())
    }

    /// A service that dies sends no `Finished`. One that sends it, then leaves, did not stop
    /// part-way.
    #[test]
    fn a_service_that_leaves_the_bus_ends_the_wait() {
        let path = "/org/manjaro/Piko1/Transaction/1";
        let signal = |member| zbus::Message::signal(path, piko_dbus::TRANSACTION_INTERFACE, member);
        let line = signal("HookLine").build(&("hook", "line")).unwrap();
        let finished = signal("Finished").build(&(piko_dbus::outcome::COMMITTED,)).unwrap();

        assert_eq!(followed(std::slice::from_ref(&line), false), (Poll::Pending, 1));
        assert_eq!(
            followed(std::slice::from_ref(&line), true),
            (Poll::Ready(Err(Failure::Stopped)), 1)
        );
        assert_eq!(followed(&[line, finished], true), (Poll::Ready(Ok(())), 2));
    }

    /// A signal another program sends to the path of the transaction is not followed: only the
    /// service that created the transaction is.
    #[test]
    fn a_signal_from_another_sender_is_not_followed() {
        let service = UniqueName::try_from(":1.7").unwrap();
        let path = ObjectPath::try_from("/org/manjaro/Piko1/Transaction/1").unwrap();
        let rule = signals_of(&service, &path).unwrap();
        let finished = |sender: &str, path: &str| {
            zbus::Message::signal(path, piko_dbus::TRANSACTION_INTERFACE, "Finished")
                .sender(sender)
                .build(&(piko_dbus::outcome::COMMITTED,))
                .unwrap()
        };

        assert!(rule.matches(&finished(":1.7", "/org/manjaro/Piko1/Transaction/1")).unwrap());
        assert!(!rule.matches(&finished(":1.99", "/org/manjaro/Piko1/Transaction/1")).unwrap());
        assert!(!rule.matches(&finished(":1.7", "/org/manjaro/Piko1/Transaction/2")).unwrap());
    }

    /// A private bus, stopped when this is dropped.
    struct Bus(Child, String);

    impl Bus {
        fn start() -> Self {
            let mut daemon = Command::new("dbus-daemon")
                .args(["--session", "--nofork", "--print-address=1"])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut address = String::new();
            BufReader::new(daemon.stdout.take().unwrap()).read_line(&mut address).unwrap();
            Self(daemon, address.trim().to_owned())
        }

        fn connect(&self) -> zbus::Connection {
            zbus::block_on(zbus::connection::Builder::address(self.1.as_str()).build()).unwrap()
        }
    }

    impl Drop for Bus {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    const TRANSACTION: &str = "/org/manjaro/Piko1/Transaction/1";

    /// A stand-in for the manager of the service.
    struct Manager;

    #[zbus::interface(name = "org.manjaro.Piko1.Manager")]
    impl Manager {
        fn undo(&self, _options: HashMap<String, zbus::OwnedVariant>) -> OwnedObjectPath {
            ObjectPath::try_from(TRANSACTION).unwrap().into()
        }
    }

    /// A stand-in for a transaction that never ends. `Start` tells the test.
    struct Transaction(std::sync::mpsc::Sender<()>);

    #[zbus::interface(name = "org.manjaro.Piko1.Transaction")]
    impl Transaction {
        fn start(&self) {
            self.0.send(()).unwrap();
        }
    }

    /// The bus itself says that the service died, and the wait ends.
    #[test]
    #[ignore = "starts a dbus-daemon"]
    fn a_service_that_dies_on_a_real_bus_ends_the_wait() {
        let bus = Bus::start();
        let (started, start) = std::sync::mpsc::channel();
        let service = bus.connect();
        zbus::block_on(async {
            service.object_server().at(piko_dbus::MANAGER_PATH, Manager).await?;
            service.object_server().at(TRANSACTION, Transaction(started)).await?;
            service.request_name(piko_dbus::BUS_NAME).await
        })
        .unwrap();

        let client = bus.connect();
        let (ended, end) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let options = Options::default();
            let answer = zbus::block_on(converse(&client, &Request::Undo, options, &|_| {}));
            let _ = ended.send(answer);
        });
        let patience = Duration::from_secs(10);
        start.recv_timeout(patience).unwrap();
        // The reply to `Start` leaves before the service does.
        assert!(end.recv_timeout(Duration::from_millis(200)).is_err());
        zbus::block_on(service.close()).unwrap();

        assert_eq!(end.recv_timeout(patience).unwrap(), Err(Failure::Stopped));
    }
}
