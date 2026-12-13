//! The program on a real bus, and the system files it is installed with.
//!
//! The tests on a bus start `/usr/bin/dbus-daemon`, which is not part of the build, with a
//! stand-in for the panel on it, so they are `#[ignore]`d. Run them with
//! `cargo test -p piko-updates -- --ignored`.

#![expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use piko_db::fixture::{PackageSpec, Scenario};
use piko_dbus::updates::{BUS_NAME, CHECK_TIMER, INTERFACE, PATH, SERVICE, UpdatesProxy};
use piko_txn::session::UpdateCheck;
use zbus::{OwnedVariant, interface};

use crate::icon::WATCHER;
use crate::notification::{SHELL, SHELL_PATH};
use crate::popup::{SERVER, SERVER_PATH};
use crate::program::{self, Settings};
use crate::worker::Worker;

/// A private bus, stopped when this is dropped.
struct Bus {
    daemon: Child,
    address: String,
    _dir: tempfile::TempDir,
}

impl Bus {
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
        zbus::block_on(zbus::connection::Builder::address(self.address.as_str()).build()).unwrap()
    }

    fn has(&self, name: &str) -> bool {
        zbus::block_on(async {
            let connection =
                zbus::connection::Builder::address(self.address.as_str()).build().await?;
            let bus = zbus::fdo::DBusProxy::new(&connection).await?;
            zbus::Result::Ok(bus.name_has_owner(name.try_into()?).await?)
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

/// A stand-in for the panel: the name of each icon registered with it.
#[derive(Clone, Default)]
struct Panel(Arc<Mutex<Vec<String>>>);

#[interface(name = "org.kde.StatusNotifierWatcher")]
impl Panel {
    fn register_status_notifier_item(&self, service: String) {
        self.0.lock().unwrap().push(service);
    }
}

/// A stand-in for GNOME Shell: each notification it shows, by application and identifier.
#[derive(Clone, Default)]
struct Shell(Arc<Mutex<Notifications>>);

/// The text of each key of a notification, under its application and its identifier.
type Notifications = BTreeMap<(String, String), BTreeMap<String, String>>;

#[interface(name = "org.gtk.Notifications")]
impl Shell {
    fn add_notification(&self, app: String, id: String, content: HashMap<String, OwnedVariant>) {
        let content = content
            .into_iter()
            .map(|(key, value)| (key, String::try_from(value).unwrap()))
            .collect();
        self.0.lock().unwrap().insert((app, id), content);
    }

    fn remove_notification(&self, app: String, id: String) {
        self.0.lock().unwrap().remove(&(app, id));
    }
}

impl Shell {
    /// The value of `key` in the notification of the updates.
    fn get(&self, key: &str) -> Option<String> {
        let id = ("org.manjaro.Piko".to_owned(), "updates".to_owned());
        self.0.lock().unwrap().get(&id)?.get(key).cloned()
    }
}

/// A stand-in for the notification server of another desktop: the text of each notification it was
/// sent, whose identifier is its place from 1, and the identifiers it was asked to remove.
#[derive(Clone, Default)]
struct Server(Arc<Mutex<(Vec<String>, Vec<u32>)>>);

#[interface(name = "org.freedesktop.Notifications")]
impl Server {
    #[expect(clippy::too_many_arguments, reason = "the protocol sets the arguments")]
    fn notify(
        &self,
        _app: String,
        replaces: u32,
        _icon: String,
        summary: String,
        _body: String,
        actions: Vec<String>,
        hints: HashMap<String, OwnedVariant>,
        _timeout: i32,
    ) -> u32 {
        assert_eq!(replaces, 0);
        assert_eq!(actions, ["default", "Show the updates"]);
        assert!(hints.contains_key("desktop-entry"));
        let sent = &mut self.0.lock().unwrap().0;
        sent.push(summary);
        u32::try_from(sent.len()).unwrap()
    }

    fn close_notification(&self, id: u32) {
        self.0.lock().unwrap().1.push(id);
    }
}

impl Server {
    fn sent(&self) -> Vec<String> {
        self.0.lock().unwrap().0.clone()
    }

    fn removed(&self) -> Vec<u32> {
        self.0.lock().unwrap().1.clone()
    }
}

/// A stand-in for the graphical frontend: each action it was started with, and its token.
#[derive(Clone, Default)]
struct Frontend(Arc<Mutex<Vec<Start>>>);

/// The name of an action, and the activation token that came with it.
type Start = (String, Option<String>);

#[interface(name = "org.freedesktop.Application")]
impl Frontend {
    fn activate_action(
        &self,
        action: String,
        _parameters: Vec<OwnedVariant>,
        mut platform: HashMap<String, OwnedVariant>,
    ) {
        let token = platform.remove("activation-token").map(|it| String::try_from(it).unwrap());
        self.0.lock().unwrap().push((action, token));
    }
}

/// A system with `vim` 1.0.0-1 installed and 2.0.0-1 in `core`, and a server-less `pacman.conf`.
struct System {
    dir: tempfile::TempDir,
}

impl System {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let system = Self { dir };
        let path = system.path();
        std::fs::write(
            path.join("pacman.conf"),
            format!(
                "[options]\nDBPath = {}\nSigLevel = Never\n[core]\n",
                path.join("db").display()
            ),
        )
        .unwrap();
        std::fs::create_dir_all(path.join("db/sync")).unwrap();
        std::fs::create_dir_all(path.join("db/local")).unwrap();
        std::fs::write(path.join("db/local/ALPM_DB_VERSION"), "9\n").unwrap();
        system.install("1.0.0-1");
        let scenario = Scenario::new().repo("core", [PackageSpec::new("vim", "2.0.0-1")]).build();
        let database = scenario.repos().first().unwrap().path().to_owned();
        std::fs::copy(database, path.join("db/sync/core.db")).unwrap();
        system
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    /// Makes `version` the installed version of `vim`, as an upgrade does.
    fn install(&self, version: &str) {
        let local = self.path().join("db/local");
        let entry = local.join(format!("vim-{version}"));
        std::fs::create_dir(&entry).unwrap();
        std::fs::write(entry.join("desc"), format!("%NAME%\nvim\n\n%VERSION%\n{version}\n\n"))
            .unwrap();
        let old = local.join("vim-1.0.0-1");
        if old != entry && old.exists() {
            std::fs::remove_dir_all(old).unwrap();
        }
    }

    fn settings(&self, bus: &Bus, idle: Duration) -> Settings {
        Settings {
            conf: self.path().join("pacman.conf"),
            check: UpdateCheck::new(self.path().join("cache")),
            worker: Worker::Here,
            bus: Some(bus.address.clone()),
            idle,
            interval: Duration::from_millis(50),
        }
    }
}

/// Waits until `done`, at most ten seconds.
fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(10), "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A check shows the icon, with its text and its menu. An upgrade by any tool removes it, and the
/// program then exits.
#[test]
#[ignore = "starts a dbus-daemon"]
fn the_icon_shows_after_a_check_and_goes_with_the_last_update() {
    let (bus, system) = (Bus::start(), System::new());
    let panel = Panel::default();
    let host = bus.connect();
    zbus::block_on(async {
        host.object_server().at("/StatusNotifierWatcher", panel.clone()).await?;
        host.request_name(WATCHER).await
    })
    .unwrap();
    let settings = system.settings(&bus, Duration::from_millis(500));
    let program = std::thread::spawn(move || program::run(settings));
    until("the name is owned", || bus.has(BUS_NAME));

    let client = bus.connect();
    let updates = zbus::block_on(UpdatesProxy::new(&client)).unwrap();
    let entry = ("vim".to_owned(), "1.0.0-1".to_owned(), "2.0.0-1".to_owned());
    assert_eq!(zbus::block_on(updates.updates()).unwrap(), [entry]);
    assert_eq!(zbus::block_on(updates.count()).unwrap(), 1);
    assert!(panel.0.lock().unwrap().is_empty(), "reading a property shows no icon");

    zbus::block_on(updates.check(true)).unwrap();
    until("the icon is registered", || !panel.0.lock().unwrap().is_empty());
    let name = panel.0.lock().unwrap().first().unwrap().clone();
    let item = zbus::block_on(zbus::Proxy::new(
        &client,
        name.clone(),
        "/StatusNotifierItem",
        "org.kde.StatusNotifierItem",
    ))
    .unwrap();
    type ToolTip = (String, Vec<(i32, i32, Vec<u8>)>, String, String);
    let tip: ToolTip = zbus::block_on(item.get_property("ToolTip")).unwrap();
    assert_eq!(tip.2, "One update is available");
    let title: String = zbus::block_on(item.get_property("Title")).unwrap();
    assert_eq!(title, "piko");
    let menu: zbus::OwnedObjectPath = zbus::block_on(item.get_property("Menu")).unwrap();
    let layout = zbus::block_on(client.call_method(
        Some(name.as_str()),
        menu.as_str(),
        Some("com.canonical.dbusmenu"),
        "GetLayout",
        &(0_i32, -1_i32, Vec::<String>::new()),
    ))
    .unwrap();
    assert_eq!(layout.body().signature().to_string_no_parens(), "u(ia{sv}av)");

    system.install("2.0.0-1");
    until("the icon is removed", || !bus.has(&name));
    until("the program exits", || program.is_finished());
    program.join().unwrap().unwrap();
    assert!(!bus.has(BUS_NAME));
}

/// GNOME Shell gets a notification at each check, with the priority that shows it over the windows.
/// The program stays to remove it after the upgrade, then exits.
#[test]
#[ignore = "starts a dbus-daemon"]
fn gnome_shell_gets_a_notification_that_goes_with_the_last_update() {
    let (bus, system) = (Bus::start(), System::new());
    let shell = Shell::default();
    let host = bus.connect();
    zbus::block_on(async {
        host.object_server().at(SHELL_PATH, shell.clone()).await?;
        host.request_name(SHELL).await
    })
    .unwrap();
    let idle = Duration::from_millis(500);
    let settings = system.settings(&bus, idle);
    let program = std::thread::spawn(move || program::run(settings));
    until("the name is owned", || bus.has(BUS_NAME));
    let client = bus.connect();
    let updates = zbus::block_on(UpdatesProxy::new(&client)).unwrap();
    assert_eq!(zbus::block_on(updates.count()).unwrap(), 1);
    assert_eq!(shell.get("title"), None, "reading a property sends no notification");

    zbus::block_on(updates.check(true)).unwrap();
    until("the notification is sent", || shell.get("title").is_some());
    assert_eq!(shell.get("priority").unwrap(), "normal");
    assert_eq!(shell.get("title").unwrap(), "One update is available");
    assert_eq!(shell.get("default-action").unwrap(), "app.show-updates");

    shell.0.lock().unwrap().clear();
    zbus::block_on(updates.check(true)).unwrap();
    until("the next check sends it again", || shell.get("title").is_some());
    std::thread::sleep(idle.saturating_mul(2));
    assert!(!program.is_finished(), "the program stays to remove the notification");

    system.install("2.0.0-1");
    until("the notification is removed", || shell.get("title").is_none());
    until("the program exits", || program.is_finished());
    program.join().unwrap().unwrap();
}

/// A desktop with another notification server gets a new notification at each check, in place of the
/// last one. A click starts the frontend with the token of the click. The program stays while a
/// click can come, and the upgrade removes the notification.
#[test]
#[ignore = "starts a dbus-daemon"]
fn another_server_gets_a_notification_whose_click_shows_the_updates() {
    let (bus, system) = (Bus::start(), System::new());
    let (server, frontend) = (Server::default(), Frontend::default());
    let host = bus.connect();
    zbus::block_on(async {
        host.object_server().at(SERVER_PATH, server.clone()).await?;
        host.object_server().at("/org/manjaro/Piko", frontend.clone()).await?;
        host.request_name("org.manjaro.Piko").await?;
        host.request_name(SERVER).await
    })
    .unwrap();
    let emit = |name: &str, body: (u32, &str)| {
        zbus::block_on(host.emit_signal(None::<&str>, SERVER_PATH, SERVER, name, &body)).unwrap();
    };
    let close = |id: u32| {
        zbus::block_on(host.emit_signal(
            None::<&str>,
            SERVER_PATH,
            SERVER,
            "NotificationClosed",
            &(id, 1_u32),
        ))
        .unwrap();
    };
    let idle = Duration::from_millis(500);
    let settings = system.settings(&bus, idle);
    let program = std::thread::spawn(move || program::run(settings));
    until("the name is owned", || bus.has(BUS_NAME));
    let client = bus.connect();
    let updates = zbus::block_on(UpdatesProxy::new(&client)).unwrap();

    zbus::block_on(updates.check(true)).unwrap();
    until("the notification is sent", || server.sent().len() == 1);
    assert_eq!(server.sent(), ["One update is available"]);
    zbus::block_on(updates.check(true)).unwrap();
    until("the next check sends a new one", || server.sent().len() == 2);
    assert_eq!(server.removed(), [1]);
    close(1);
    std::thread::sleep(idle.saturating_mul(2));
    assert!(!program.is_finished(), "the program stays for the click on the second one");

    emit("ActionInvoked", (7, "default"));
    emit("ActivationToken", (2, "token"));
    emit("ActionInvoked", (2, "default"));
    until("the frontend is started", || !frontend.0.lock().unwrap().is_empty());
    let click = ("show-updates".to_owned(), Some("token".to_owned()));
    assert_eq!(*frontend.0.lock().unwrap(), [click]);

    system.install("2.0.0-1");
    until("the notification is removed", || server.removed() == [1, 2]);
    until("the program exits", || program.is_finished());
    program.join().unwrap().unwrap();
}

/// With no panel, the program exits once the notification is closed, whatever updates are left.
#[test]
#[ignore = "starts a dbus-daemon"]
fn the_program_exits_once_its_notification_is_closed() {
    let (bus, system) = (Bus::start(), System::new());
    let server = Server::default();
    let host = bus.connect();
    zbus::block_on(async {
        host.object_server().at(SERVER_PATH, server.clone()).await?;
        host.request_name(SERVER).await
    })
    .unwrap();
    let idle = Duration::from_millis(500);
    let settings = system.settings(&bus, idle);
    let program = std::thread::spawn(move || program::run(settings));
    until("the name is owned", || bus.has(BUS_NAME));
    let client = bus.connect();
    let updates = zbus::block_on(UpdatesProxy::new(&client)).unwrap();
    zbus::block_on(updates.check(true)).unwrap();
    until("the notification is sent", || server.sent().len() == 1);
    std::thread::sleep(idle.saturating_mul(2));
    assert!(!program.is_finished(), "the program stays for the click");
    zbus::block_on(host.emit_signal(
        None::<&str>,
        SERVER_PATH,
        SERVER,
        "NotificationClosed",
        &(1_u32, 2_u32),
    ))
    .unwrap();
    until("the program exits", || program.is_finished());
    program.join().unwrap().unwrap();
}

/// With no panel that takes icons and no notification server, the updates are published and the program exits.
#[test]
#[ignore = "starts a dbus-daemon"]
fn without_a_panel_the_program_publishes_and_exits() {
    let (bus, system) = (Bus::start(), System::new());
    let settings = system.settings(&bus, Duration::from_millis(500));
    let program = std::thread::spawn(move || program::run(settings));
    until("the name is owned", || bus.has(BUS_NAME));
    let client = bus.connect();
    let updates = zbus::block_on(UpdatesProxy::new(&client)).unwrap();
    zbus::block_on(updates.check(true)).unwrap();
    until("the check is dated", || zbus::block_on(updates.checked_at()).unwrap_or(1) > 0);
    until("the program exits", || program.is_finished());
    program.join().unwrap().unwrap();
}

/// The end of the session ends the program, even while it shows its icon.
#[test]
#[ignore = "starts a dbus-daemon"]
fn the_program_ends_with_the_bus() {
    let (bus, system) = (Bus::start(), System::new());
    let settings = system.settings(&bus, Duration::from_secs(3600));
    let program = std::thread::spawn(move || program::run(settings));
    until("the name is owned", || bus.has(BUS_NAME));
    drop(bus);
    until("the program exits", || program.is_finished());
    program.join().unwrap().unwrap();
}

/// The system files name what the code names.
#[test]
fn the_system_files_match_the_interface() {
    let activation = include_str!("../data/org.manjaro.Piko.Updates1.service");
    assert!(activation.contains(&format!("\nName={BUS_NAME}\n")));
    assert!(activation.contains(&format!("\nSystemdService={SERVICE}\n")));
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("data");
    for unit in [SERVICE, CHECK_TIMER] {
        assert!(data.join(unit).is_file(), "{unit}");
    }
    let unit = include_str!("../data/piko-updates.service");
    assert!(unit.contains(&format!("\nBusName={BUS_NAME}\n")));
    let check = include_str!("../data/piko-updates-check.service");
    let binary = "/usr/lib/piko/piko-updates";
    assert!(activation.contains(&format!("\nExec={binary}\n")));
    assert!(unit.contains(&format!("\nExecStart={binary}\n")));
    assert!(check.contains(&format!("\nExecStart={binary} check\n")));
    assert_eq!(INTERFACE, BUS_NAME);
    assert_eq!(PATH, format!("/{}", BUS_NAME.replace('.', "/")));
}
