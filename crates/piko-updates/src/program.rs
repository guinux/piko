//! The program itself: one loop that takes in each event, and keeps the published updates, the
//! icon and the notification in step with what it knows.
//!
//! The loop runs on the main thread. The objects on the bus, the watch on the local database
//! and the thread of a check only send it events, so nothing else changes the state.

use std::path::PathBuf;
use std::pin::Pin;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use piko_dbus::updates::{BUS_NAME, PATH};
use piko_txn::session::UpdateCheck;
use zbus::connection::Builder;
use zbus::export::futures_core::Stream;
use zbus::object_server::InterfaceRef;

use crate::found::{self, Found};
use crate::icon::{Icon, WATCHER};
use crate::popup::Popup;
use crate::published::{self, Published};
use crate::state::State;
use crate::worker::Worker;
use crate::{desktop, notification, watch};

#[derive(Debug)]
pub(crate) enum Event {
    /// Check for updates. Without `metered`, a metered connection downloads nothing. A `quiet`
    /// check makes no icon appear and sends no notification: the client that asks shows its result.
    Check { metered: bool, quiet: bool },
    /// The check ended, and every repository was checked or not.
    Checked { complete: bool },
    /// The local database or the system's repository databases changed, and no transaction runs.
    DatabasesChanged,
    /// The panel that takes icons came, or went.
    Watcher(bool),
    /// Show the updates in the graphical frontend, with the activation token of the click.
    Open(Option<String>),
    /// Hide the icon until the next check.
    Hide,
    /// The notification server closed the notification with this identifier.
    PopupClosed(u32),
    /// The bus is gone, and the session with it.
    Disconnected,
}

/// What the program works on, which a test replaces.
#[derive(Clone, Debug)]
pub(crate) struct Settings {
    /// The `pacman.conf` that names the databases and the repositories.
    pub(crate) conf: PathBuf,
    /// The user's copies of the repository databases.
    pub(crate) check: UpdateCheck,
    /// Where a check and a comparison run.
    pub(crate) worker: Worker,
    /// The address of the bus, or `None` for the session bus.
    pub(crate) bus: Option<String>,
    /// How long the program stays with no icon, no notification and no check.
    pub(crate) idle: Duration,
    /// How often the local database is looked at.
    pub(crate) interval: Duration,
    /// How long a call to another program on a bus waits for its answer.
    pub(crate) timeout: Duration,
}

impl Settings {
    /// A builder of a connection to the bus.
    ///
    /// Each call on it fails after [`Settings::timeout`]. zbus waits for ever by default, and
    /// dbus-broker does not end a call that gets no answer either. The loop makes its calls one
    /// after the other, so a panel or a notification server that hangs would stop it: the icon
    /// would stay, and the program would never exit.
    fn connection(&self) -> Builder<'_> {
        let builder = match &self.bus {
            Some(address) => Builder::address(address.as_str()),
            None => Builder::session(),
        };
        builder.method_timeout(self.timeout)
    }
}

struct Program {
    settings: Settings,
    connection: zbus::Connection,
    published: InterfaceRef<Published>,
    events: Sender<Event>,
    state: State,
    icon: Option<Icon>,
    /// GNOME Shell was sent a notification, not removed since. It does not say that the user
    /// closed it.
    notified: bool,
    /// The last notification another server was sent, not removed since.
    popup: Option<Popup>,
    /// When the last event came, or the last work ended.
    active: Instant,
}

/// Serves the updates until the program has nothing to show and nothing to do.
///
/// # Errors
///
/// When the bus cannot be reached, or the name is taken.
pub(crate) fn run(settings: Settings) -> zbus::Result<()> {
    let (events, received) = mpsc::channel();
    // Watched before the first comparison, so no transaction goes unseen between the two.
    let watched = found::db_path(&settings.conf).and_then(|dbpath| {
        watch::databases(dbpath, settings.interval, events.clone())
            .map_err(|error| error.to_string())
    });
    if let Err(error) = watched {
        eprintln!("piko-updates: the local database is not watched: {error}");
    }
    let found = settings.worker.compare(&settings.conf, &settings.check).unwrap_or_else(|error| {
        eprintln!("piko-updates: {error}");
        Found::default()
    });
    let mut program = zbus::block_on(start(settings, found, events))?;
    program.serve(&received);
    // The name is released first, so the next call starts a new process rather than reaching
    // one that exits.
    let _ = zbus::block_on(program.connection.release_name(BUS_NAME));
    Ok(())
}

/// Connects, serves the object, and owns the name: in that order, so a caller that D-Bus
/// activation started the program for finds the object as soon as the name exists.
async fn start(settings: Settings, found: Found, events: Sender<Event>) -> zbus::Result<Program> {
    let connection = settings.connection().build().await?;
    let server = connection.object_server();
    server.at(PATH, Published::new(found.clone(), events.clone())).await?;
    let published = server.interface::<_, Published>(PATH).await?;
    let watcher = follow_watcher(&connection, events.clone()).await?;
    connection.request_name(BUS_NAME).await?;
    Ok(Program {
        settings,
        connection,
        published,
        events,
        state: State::new(found, watcher),
        icon: None,
        notified: false,
        popup: None,
        active: Instant::now(),
    })
}

/// Whether a panel takes icons now. Each later change is an [`Event::Watcher`].
async fn follow_watcher(
    connection: &zbus::Connection,
    events: Sender<Event>,
) -> zbus::Result<bool> {
    let bus = zbus::fdo::DBusProxy::new(connection).await?;
    let mut changes = bus.receive_name_owner_changed_with_args(&[(0, WATCHER)]).await?;
    let present = bus.name_has_owner(WATCHER.try_into()?).await?;
    std::thread::Builder::new().name("piko-panel".to_owned()).spawn(move || {
        zbus::block_on(async {
            while let Some(signal) =
                std::future::poll_fn(|context| Pin::new(&mut changes).poll_next(context)).await
            {
                let Ok(args) = signal.args() else { continue };
                if events.send(Event::Watcher(args.new_owner().is_some())).is_err() {
                    return;
                }
            }
            let _ = events.send(Event::Disconnected);
        });
    })?;
    Ok(present)
}

impl Program {
    /// Takes in each event, until the program has been idle for [`Settings::idle`].
    fn serve(&mut self, received: &Receiver<Event>) {
        loop {
            let busy = self.state.checking
                || self.icon.is_some()
                || self.notified
                || self.popup.as_ref().is_some_and(Popup::is_open);
            let exit_at = if busy { None } else { self.active.checked_add(self.settings.idle) };
            let event = match exit_at {
                // The program holds a sender, so this waits for the next event.
                None => received.recv().ok(),
                Some(at) => {
                    received.recv_timeout(at.saturating_duration_since(Instant::now())).ok()
                }
            };
            match event {
                Some(Event::Disconnected) => return,
                Some(event) => self.take(event),
                None => return,
            }
            self.active = Instant::now();
        }
    }

    fn take(&mut self, event: Event) {
        match event {
            Event::Check { metered, quiet } => self.check(metered, quiet),
            Event::Checked { complete } => {
                let before = self.state.found.count();
                let tells = self.state.check_ended();
                self.compare();
                if tells {
                    self.notify();
                } else if self.notified_of_updates() && self.state.found.count() != before {
                    self.withdraw();
                }
                log(zbus::block_on(published::announce(&self.published, complete)));
            }
            Event::DatabasesChanged => {
                let before = self.state.found.count();
                self.compare();
                // The notification gives the count: it is sent again with the new one, or
                // removed with the last update.
                if self.notified_of_updates() && self.state.found.count() != before {
                    self.notify();
                }
            }
            Event::Watcher(present) => {
                // Another panel does not know the icon: it is shown again.
                self.state.watcher = false;
                self.show();
                self.state.watcher = present;
                self.show();
            }
            Event::Open(token) => {
                let connection = self.connection.clone();
                // The frontend answers once its window is built, which takes a second.
                let thread = std::thread::Builder::new().name("piko-open".to_owned());
                log(thread.spawn(move || log(desktop::show_updates(&connection, token))));
            }
            Event::Hide => {
                self.state.hide();
                self.show();
            }
            Event::PopupClosed(id) => {
                if let Some(popup) = &mut self.popup {
                    popup.closed(id);
                }
            }
            // The loop ends before it takes this one in.
            Event::Disconnected => {}
        }
    }

    /// Starts a check on a thread of its own, when none runs.
    fn check(&mut self, metered: bool, quiet: bool) {
        if !self.state.ask(quiet) {
            return;
        }
        let settings = self.settings.clone();
        let events = self.events.clone();
        let thread = std::thread::Builder::new().name("piko-check".to_owned());
        let started = thread.spawn(move || {
            let complete = (metered || !desktop::is_metered(settings.timeout))
                && settings.worker.download(&settings.conf, &settings.check);
            let _ = events.send(Event::Checked { complete });
        });
        self.state.checking = started.is_ok();
        log(started);
        self.show();
    }

    /// Compares the installed packages with the databases again, and shows the result. What
    /// was found before stays when the databases cannot be read.
    fn compare(&mut self) {
        let Settings { conf, check, worker, .. } = &self.settings;
        match worker.compare(conf, check) {
            Ok(found) => self.state.found = found,
            Err(error) => eprintln!("piko-updates: {error}"),
        }
        self.show();
    }

    /// Whether a notification was sent, not removed since.
    const fn notified_of_updates(&self) -> bool {
        self.notified || self.popup.is_some()
    }

    /// Removes the notification.
    fn withdraw(&mut self) {
        let Self { connection, popup, .. } = self;
        let last = popup.take();
        self.notified = false;
        log(zbus::block_on(async {
            if let Some(last) = last {
                last.withdraw(connection).await;
            }
            notification::withdraw(connection).await
        }));
    }

    /// Sends the notification in place of the last one, or only removes that one when nothing is
    /// left to update.
    fn notify(&mut self) {
        let count = self.state.found.count();
        if count == 0 {
            self.withdraw();
            return;
        }
        let Self { connection, events, popup, .. } = self;
        let last = popup.take();
        let shown = zbus::block_on(async {
            if let Some(last) = last {
                last.withdraw(connection).await;
            }
            if notification::show(connection, count).await? {
                return Ok((true, None));
            }
            Ok((false, Popup::show(connection, count, events).await?))
        });
        (self.notified, self.popup) = shown.unwrap_or_else(|error: zbus::Error| {
            eprintln!("piko-updates: the notification is not shown: {error}");
            (false, None)
        });
    }

    /// Publishes what the program knows, and shows, updates or removes the icon.
    fn show(&mut self) {
        let Self { state, published, events, settings, .. } = self;
        log(zbus::block_on(published::publish(published, &state.found, state.checking)));
        let count = state.found.count();
        match (&mut self.icon, state.shows_icon()) {
            (Some(icon), true) => log(zbus::block_on(icon.update(count))),
            (None, true) => {
                let shown = zbus::block_on(async {
                    Icon::show(settings.connection(), count, events).await
                });
                match shown {
                    Ok(icon) => self.icon = Some(icon),
                    Err(error) => eprintln!("piko-updates: the icon cannot be shown: {error}"),
                }
            }
            (Some(_), false) => {
                if let Some(icon) = self.icon.take() {
                    log(zbus::block_on(icon.close()));
                }
            }
            (None, false) => {}
        }
    }
}

/// Writes the error of `result` to the log. The program goes on: a panel or a frontend that
/// does not answer changes nothing to what it publishes.
fn log<T, E: std::fmt::Display>(result: Result<T, E>) {
    if let Err(error) = result {
        eprintln!("piko-updates: {error}");
    }
}
