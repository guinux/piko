//! Whether the user is told about updates: the systemd timer of `piko-updates`, in the user's own
//! manager.
//!
//! systemd holds the one state. The frontend stores nothing, so a change made with `systemctl`
//! shows here too, and no password is needed.

use piko_dbus::updates::{CHECK_TIMER, SERVICE};
use zbus::{Connection, DBusError, Message};

/// The name of systemd on the session bus, and the interface prefix of its errors.
const SYSTEMD: &str = "org.freedesktop.systemd1";
/// The path of its manager object.
const MANAGER_PATH: &str = "/org/freedesktop/systemd1";
/// The interface of its manager object.
const MANAGER: &str = "org.freedesktop.systemd1.Manager";
/// The error of a file that does not exist.
const FILE_NOT_FOUND: &str = "org.freedesktop.DBus.Error.FileNotFound";
/// The error of a unit systemd holds nothing about, which a stopped unit becomes.
const NO_SUCH_UNIT: &str = "org.freedesktop.systemd1.NoSuchUnit";

/// The state of the automatic check.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum State {
    /// The timer starts with each session.
    On,
    /// The timer is installed, and does not start.
    Off,
    /// `piko-updates` is not installed.
    Missing,
}

/// The state of the automatic check now.
///
/// # Errors
///
/// The reason, in English as the bus gives it, when systemd does not answer.
pub(crate) async fn state() -> Result<State, String> {
    read(&connect().await?).await.map_err(|error| error.to_string())
}

/// Turns the automatic check on or off, from now on and in each later session.
///
/// Turning it off also stops `piko-updates`: its icon goes with it. A program that only
/// publishes the updates starts again for the next client that asks.
///
/// # Errors
///
/// The reason, in English as the bus gives it, when systemd refuses a step.
pub(crate) async fn set(on: bool) -> Result<(), String> {
    write(&connect().await?, on).await.map_err(|error| error.to_string())
}

/// A connection to the session bus.
async fn connect() -> Result<Connection, String> {
    Connection::session().await.map_err(|error| error.to_string())
}

/// Reads the state of the timer.
async fn read(connection: &Connection) -> zbus::Result<State> {
    let answer = match call(connection, "GetUnitFileState", &CHECK_TIMER).await {
        Err(error) if is(&error, FILE_NOT_FOUND) => return Ok(State::Missing),
        answer => answer?,
    };
    let state: String = answer.body().deserialize()?;
    // `enabled-runtime` ends with this session. A masked timer does not start either.
    Ok(if state == "enabled" { State::On } else { State::Off })
}

/// Does what `systemctl --user enable --now` and `disable --now` do.
async fn write(connection: &Connection, on: bool) -> zbus::Result<()> {
    // A slice, because D-Bus sends a Rust array as a structure.
    let files: &[&str] = &[CHECK_TIMER];
    // Not only until the session ends (`runtime`), and no file of another unit is replaced
    // (`force`).
    if on {
        call(connection, "EnableUnitFiles", &(files, false, false)).await?;
        call(connection, "Reload", &()).await?;
        call(connection, "StartUnit", &(CHECK_TIMER, "replace")).await?;
    } else {
        call(connection, "DisableUnitFiles", &(files, false)).await?;
        call(connection, "Reload", &()).await?;
        for unit in [CHECK_TIMER, SERVICE] {
            match call(connection, "StopUnit", &(unit, "replace")).await {
                Err(error) if !is(&error, NO_SUCH_UNIT) => return Err(error),
                _ => {}
            }
        }
    }
    Ok(())
}

/// Calls `method` of systemd.
async fn call<B>(connection: &Connection, method: &str, body: &B) -> zbus::Result<Message>
where
    B: zbus::export::serde::Serialize + zbus::DynamicType,
{
    connection.call_method(Some(SYSTEMD), MANAGER_PATH, Some(MANAGER), method, body).await
}

/// Whether `error` is the D-Bus error `name`.
fn is(error: &zbus::Error, name: &str) -> bool {
    match error {
        zbus::Error::MethodError(each, ..) => each.as_str() == name,
        // zbus gives the standard errors a type of their own.
        zbus::Error::FDO(error) => error.name().as_str() == name,
        _ => false,
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use std::os::unix::net::UnixStream;
    use std::sync::{Arc, Mutex};

    use zbus::connection::Builder;
    use zbus::interface;

    use super::*;

    /// The errors systemd answers with here.
    #[derive(Debug, DBusError)]
    #[zbus(prefix = "org.freedesktop.systemd1")]
    enum Refused {
        #[zbus(error)]
        ZBus(zbus::Error),
        NoSuchUnit(String),
    }

    /// A stand-in for systemd: the state of the timer file, and the calls that change something.
    #[derive(Clone, Default)]
    struct Systemd {
        /// `None`: the file does not exist.
        file: Option<&'static str>,
        calls: Arc<Mutex<Vec<String>>>,
    }

    impl Systemd {
        fn record(&self, call: String) {
            self.calls.lock().unwrap().push(call);
        }
    }

    type Changes = Vec<(String, String, String)>;

    #[interface(name = "org.freedesktop.systemd1.Manager")]
    impl Systemd {
        fn get_unit_file_state(&self, file: &str) -> zbus::fdo::Result<String> {
            assert_eq!(file, CHECK_TIMER);
            let state = self.file.ok_or_else(|| zbus::fdo::Error::FileNotFound(String::new()))?;
            Ok(state.to_owned())
        }

        fn enable_unit_files(&self, files: Vec<String>, run: bool, force: bool) -> (bool, Changes) {
            self.record(format!("enable {} {run} {force}", files.join(" ")));
            (true, Vec::new())
        }

        fn disable_unit_files(&self, files: Vec<String>, run: bool) -> Changes {
            self.record(format!("disable {} {run}", files.join(" ")));
            Vec::new()
        }

        fn reload(&self) {
            self.record("reload".to_owned());
        }

        fn start_unit(&self, unit: &str, _mode: &str) -> zbus::OwnedObjectPath {
            self.record(format!("start {unit}"));
            zbus::OwnedObjectPath::default()
        }

        /// The program does not run, so systemd holds nothing about it.
        fn stop_unit(&self, unit: &str, _mode: &str) -> Result<zbus::OwnedObjectPath, Refused> {
            self.record(format!("stop {unit}"));
            if unit == SERVICE {
                return Err(Refused::NoSuchUnit(unit.to_owned()));
            }
            Ok(zbus::OwnedObjectPath::default())
        }
    }

    /// `systemd` served over a socket pair, and a client of it.
    fn serve(systemd: Systemd) -> (Connection, Connection) {
        let (server_end, client_end) = UnixStream::pair().unwrap();
        let server = std::thread::spawn(move || {
            zbus::block_on(
                Builder::unix_stream(server_end)
                    .p2p()
                    .server(zbus::Guid::generate())
                    .serve_at(MANAGER_PATH, systemd)
                    .build(),
            )
            .unwrap()
        });
        let client = zbus::block_on(Builder::unix_stream(client_end).p2p().build()).unwrap();
        (server.join().unwrap(), client)
    }

    #[test]
    fn the_state_is_the_one_systemd_gives() {
        for (file, expected) in [
            (Some("enabled"), State::On),
            (Some("disabled"), State::Off),
            (Some("masked"), State::Off),
            (None, State::Missing),
        ] {
            let (_server, client) = serve(Systemd { file, ..Systemd::default() });
            assert_eq!(zbus::block_on(read(&client)).unwrap(), expected, "{file:?}");
        }
    }

    #[test]
    fn the_switch_enables_and_starts_or_disables_and_stops() {
        let systemd = Systemd::default();
        let (_server, client) = serve(systemd.clone());
        zbus::block_on(write(&client, true)).unwrap();
        let on = std::mem::take(&mut *systemd.calls.lock().unwrap());
        assert_eq!(
            on,
            [
                "enable piko-updates-check.timer false false",
                "reload",
                "start piko-updates-check.timer"
            ]
        );
        // A program that does not run is no error.
        zbus::block_on(write(&client, false)).unwrap();
        assert_eq!(
            *systemd.calls.lock().unwrap(),
            [
                "disable piko-updates-check.timer false",
                "reload",
                "stop piko-updates-check.timer",
                "stop piko-updates.service"
            ]
        );
    }
}
