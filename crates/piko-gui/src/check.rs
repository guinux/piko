//! The check for updates that the user asks for: one call of `piko-updates` on the session bus,
//! then the signal that says it ended.
//!
//! `piko-updates` runs as the user and downloads the repository databases into copies of the
//! user's own, so no password is needed. The databases of the system do not change: a refresh
//! that no upgrade follows leaves the system open to a partial upgrade. The upgrade refreshes
//! them, with its one password.
//!
//! The window shows the result, so `piko-updates` shows no icon and sends no notification for it.

use std::pin::Pin;
use std::task::Poll;

use piko_dbus::updates::{Checked, UpdatesProxy};
use zbus::Connection;
use zbus::export::futures_core::Stream;
use zbus::names::UniqueName;

use crate::update_check::is;

/// The error of a name that no program owns and that no file on the bus can start.
const SERVICE_UNKNOWN: &str = "org.freedesktop.DBus.Error.ServiceUnknown";

/// The error of a program that does not know the method.
const UNKNOWN_METHOD: &str = "org.freedesktop.DBus.Error.UnknownMethod";

/// How a check ended.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Ending {
    /// Every repository was checked.
    Complete,
    /// A repository could not be checked, or `piko-updates` stopped before the end.
    Incomplete,
    /// `piko-updates` is not installed.
    Missing,
    /// The check did not start: the reason, in English as the bus gives it.
    Failed(String),
}

/// Checks for updates, over a metered connection too, and returns once the check ended. A check
/// that runs already is the one it waits for.
pub(crate) async fn run() -> Ending {
    match Connection::session().await {
        Ok(connection) => ask(&connection).await,
        Err(error) => Ending::Failed(error.to_string()),
    }
}

async fn ask(connection: &Connection) -> Ending {
    match converse(connection).await {
        Ok(true) => Ending::Complete,
        Ok(false) => Ending::Incomplete,
        Err(error) if is(&error, SERVICE_UNKNOWN) => Ending::Missing,
        Err(error) => Ending::Failed(error.to_string()),
    }
}

/// Asks for the check, and returns whether every repository was checked.
async fn converse(connection: &Connection) -> zbus::Result<bool> {
    let updates = UpdatesProxy::new(connection).await?;
    // Both are subscribed before the call, so no signal is missed.
    let ended = updates.receive_checked().await?;
    let owners = updates.inner().receive_owner_changed().await?;
    match updates.check_quietly(true).await {
        // The program still runs from before an upgrade of piko.
        Err(error) if is(&error, UNKNOWN_METHOD) => updates.check(true).await?,
        answer => answer?,
    }
    follow(ended, owners).await
}

/// Waits for the first of `ended`, and returns what it says.
///
/// `owners` yields each change of the owner of the name, and `None` when the program leaves the
/// bus. The bus stays open then, so `ended` alone would wait for ever. The call can start the
/// program, whose arrival is a change too.
async fn follow(
    mut ended: impl Stream<Item = Checked> + Unpin,
    mut owners: impl Stream<Item = Option<UniqueName<'static>>> + Unpin,
) -> zbus::Result<bool> {
    let mut left = false;
    let signal = std::future::poll_fn(|context| {
        // Asked before the signal: one the program sent before it left is then in the queue.
        while let Poll::Ready(owner) = Pin::new(&mut owners).poll_next(context) {
            left = !matches!(owner, Some(Some(_)));
            // The end of the stream is the end of the connection.
            if owner.is_none() {
                break;
            }
        }
        match Pin::new(&mut ended).poll_next(context) {
            Poll::Pending if left => Poll::Ready(None),
            signal => signal,
        }
    })
    .await;
    signal.map_or(Ok(false), |signal| Ok(*signal.args()?.complete()))
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::time::Duration;

    use piko_dbus::updates::{BUS_NAME, PATH};
    use zbus::object_server::SignalEmitter;

    use super::*;
    use crate::private_bus::Bus;

    /// How long a test waits for what must come.
    const PATIENCE: Duration = Duration::from_secs(10);

    /// A stand-in for a `piko-updates` that does not know `CheckQuietly`.
    struct Older(Sender<bool>);

    #[zbus::interface(name = "org.manjaro.Piko.Updates1")]
    impl Older {
        fn check(&self, metered: bool) {
            self.0.send(metered).unwrap();
        }

        #[zbus(signal)]
        async fn checked(emitter: &SignalEmitter<'_>, complete: bool) -> zbus::Result<()>;
    }

    /// A stand-in for `piko-updates`, which tells the test about each call. It has no `Check`: the
    /// window shows the result itself.
    struct Updates(Sender<bool>);

    #[zbus::interface(name = "org.manjaro.Piko.Updates1")]
    impl Updates {
        fn check_quietly(&self, metered: bool) {
            self.0.send(metered).unwrap();
        }

        #[zbus(signal)]
        async fn checked(emitter: &SignalEmitter<'_>, complete: bool) -> zbus::Result<()>;
    }

    /// `piko-updates` on `bus`, and the calls it gets.
    fn serve(bus: &Bus) -> (Connection, Receiver<bool>) {
        let (called, calls) = mpsc::channel();
        let service = bus.connect();
        zbus::block_on(async {
            service.object_server().at(PATH, Updates(called)).await?;
            service.request_name(BUS_NAME).await
        })
        .unwrap();
        (service, calls)
    }

    /// Asks for a check on `bus`, and gives its ending to the receiver.
    fn asked(bus: &Bus) -> Receiver<Ending> {
        let client = bus.connect();
        let (ended, end) = mpsc::channel();
        std::thread::spawn(move || ended.send(zbus::block_on(ask(&client))));
        end
    }

    #[test]
    #[ignore = "starts a dbus-daemon"]
    fn a_check_lasts_until_its_signal_which_says_whether_it_is_complete() {
        let bus = Bus::start();
        let (service, calls) = serve(&bus);
        for (complete, ending) in [(true, Ending::Complete), (false, Ending::Incomplete)] {
            let end = asked(&bus);
            // The user asks, so a metered connection is used.
            assert!(calls.recv_timeout(PATIENCE).unwrap());
            assert!(end.recv_timeout(Duration::from_millis(200)).is_err());
            let emitter = SignalEmitter::new(&service, PATH).unwrap();
            zbus::block_on(Updates::checked(&emitter, complete)).unwrap();
            assert_eq!(end.recv_timeout(PATIENCE).unwrap(), ending);
        }
    }

    #[test]
    #[ignore = "starts a dbus-daemon"]
    fn a_program_from_before_an_upgrade_is_asked_for_a_plain_check() {
        let bus = Bus::start();
        let (called, calls) = mpsc::channel();
        let service = bus.connect();
        zbus::block_on(async {
            service.object_server().at(PATH, Older(called)).await?;
            service.request_name(BUS_NAME).await
        })
        .unwrap();
        let end = asked(&bus);
        assert!(calls.recv_timeout(PATIENCE).unwrap());
        let emitter = SignalEmitter::new(&service, PATH).unwrap();
        zbus::block_on(Older::checked(&emitter, true)).unwrap();
        assert_eq!(end.recv_timeout(PATIENCE).unwrap(), Ending::Complete);
    }

    #[test]
    #[ignore = "starts a dbus-daemon"]
    fn a_check_whose_program_dies_is_incomplete() {
        let bus = Bus::start();
        let (service, calls) = serve(&bus);
        let end = asked(&bus);
        calls.recv_timeout(PATIENCE).unwrap();
        // The reply to the call leaves before the program does.
        assert!(end.recv_timeout(Duration::from_millis(200)).is_err());
        zbus::block_on(service.close()).unwrap();
        assert_eq!(end.recv_timeout(PATIENCE).unwrap(), Ending::Incomplete);
    }

    #[test]
    #[ignore = "starts a dbus-daemon"]
    fn a_program_that_is_not_installed_is_missing() {
        let bus = Bus::start();
        assert_eq!(asked(&bus).recv_timeout(PATIENCE).unwrap(), Ending::Missing);
    }
}
