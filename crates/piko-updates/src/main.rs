//! Checks for updates as the user, publishes them on the session bus, and shows an icon in the
//! panel and a notification while some are available.
//!
//! # What this version does
//!
//! It owns `org.manjaro.Piko.Updates1` on the session bus, and serves the interface
//! `piko_dbus::updates` describes. A check downloads the repository databases into copies of the
//! user's own ([`piko_txn::session::UpdateCheck`]), never into the system's: a refresh that no
//! upgrade follows leaves the system open to a partial upgrade. It then compares the installed
//! packages with the newest database of each repository.
//!
//! While updates are available, it shows a `StatusNotifierItem`, which most panels take, KDE
//! Plasma's for example. A click shows the updates in the graphical frontend. Each check that finds
//! updates also sends a notification, with the same click. Both go once a transaction of any tool
//! leaves nothing to update.
//!
//! A systemd timer of the user runs `piko-updates check`, which asks for a check over the bus. The
//! program exits a minute after it has nothing to show, so an up-to-date system has no process of
//! it.
//!
//! # Security
//!
//! It runs as the user and needs no privilege. Each request runs in piko's confined download
//! helper, and each database is checked against the `SigLevel` of its repository before it is
//! read. No transaction reads the copies.

mod desktop;
mod found;
mod i18n;
mod icon;
mod menu;
mod notification;
mod popup;
mod program;
mod published;
mod state;
#[cfg(test)]
mod tests;
mod watch;
mod worker;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use found::Found;
use piko_txn::session::UpdateCheck;
use program::Settings;
use worker::Worker;

/// The configuration file pacman and piko read by default.
const CONFIG_PATH: &str = "/etc/pacman.conf";

const IDLE: Duration = Duration::from_secs(60);

/// The icon goes between one and two of these after the end of the upgrade.
const INTERVAL: Duration = Duration::from_secs(10);

/// How long a call to another program on a bus waits for its answer: the default of libdbus and
/// GDBus.
const TIMEOUT: Duration = Duration::from_secs(25);

fn main() -> ExitCode {
    // A download runs in piko's confined helper, which re-executes this binary.
    if let Some(code) = piko_net::run_helper_if_requested() {
        return code;
    }
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    let result = match arguments.as_slice() {
        [] => serve(),
        [command] if command == "check" => ask_for_a_check(),
        [worker, conf, copies] if worker == worker::COMPARE => {
            compare(Path::new(conf), &UpdateCheck::new(copies))
        }
        [worker, conf, copies] if worker == worker::DOWNLOAD => {
            let complete = worker::download(Path::new(conf), &UpdateCheck::new(copies));
            return if complete { ExitCode::SUCCESS } else { ExitCode::FAILURE };
        }
        _ => Err("usage: piko-updates [check]".to_owned()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("piko-updates: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Serves the updates of this system on the session bus.
fn serve() -> Result<(), String> {
    let check = UpdateCheck::of_user()
        .ok_or("neither XDG_CACHE_HOME nor HOME names a directory for the databases")?;
    let settings = Settings {
        conf: PathBuf::from(CONFIG_PATH),
        check,
        worker: Worker::Process,
        bus: None,
        idle: IDLE,
        interval: INTERVAL,
        timeout: TIMEOUT,
    };
    program::run(settings).map_err(|error| error.to_string())
}

/// The worker that compares: writes the available updates to the standard output.
fn compare(conf: &Path, check: &UpdateCheck) -> Result<(), String> {
    let found = Found::read(conf, check)?;
    std::io::stdout().write_all(found.encode().as_bytes()).map_err(|error| error.to_string())
}

/// Asks the program that owns the name for a check, which starts it when none runs. The answer
/// comes before the check ends.
fn ask_for_a_check() -> Result<(), String> {
    zbus::block_on(async {
        let bus = zbus::connection::Builder::session().build().await?;
        piko_dbus::updates::UpdatesProxy::new(&bus).await?.check(false).await
    })
    .map_err(|error| error.to_string())
}
