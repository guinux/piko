//! The piko service: package management over D-Bus, authorized by polkit.
//!
//! This process runs as root, started by D-Bus activation through systemd. It owns
//! `org.manjaro.Piko1` on the system bus and serves the interface `piko-dbus` describes. A
//! frontend runs as an ordinary user and calls it. polkit decides, per action, whether that
//! caller may change the system.
//!
//! One transaction runs at a time, each with its own object. The service exits after a minute
//! with no transaction and no call.
//!
//! # Security
//!
//! - **The caller is identified by its unique bus name, never by its process ID.** polkit's
//!   `system-bus-name` subject is resolved by the bus itself. A process ID can be reused by
//!   another process between the call and the check.
//! - **The arguments are checked before polkit is asked.** A request the service refuses anyway
//!   must not make a user type a password first.
//! - **A polkit that cannot be asked is a refusal.** The check fails closed.
//! - **A caller names packages, never paths.** The service reads its own `pacman.conf`, and no
//!   option can point it at another root or database. A package file comes as a descriptor the
//!   caller opened, and is copied before it is read.
//! - **A transaction belongs to its caller.** Only the unique bus name that created it may call
//!   its object, and its signals go to that name alone.

mod authority;
mod background;
#[cfg(test)]
mod bus_tests;
mod emitter;
mod inhibit;
mod keys;
mod manager;
mod pending;
mod restart;
mod service;
#[cfg(test)]
mod tests;
mod transaction;
mod worker;

use std::pin::Pin;
use std::process::ExitCode;
use std::sync::Arc;

use authority::Authority;
use manager::Manager;
use service::{Config, Service};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use zbus::export::futures_core::Stream;
use zbus::fdo::NameOwnerChangedStream;

fn main() -> ExitCode {
    // A scriptlet and a hook run through piko's exec helper, which re-executes this binary.
    if let Some(code) = exec_helper() {
        return code;
    }
    // A download runs in piko's confined helper, which re-executes this binary too.
    if let Some(code) = piko_net::run_helper_if_requested() {
        return code;
    }
    if !rustix::process::geteuid().is_root() {
        eprintln!(
            "piko-daemon: this service changes the system, so it runs as root. \
             D-Bus activation starts it."
        );
        return ExitCode::FAILURE;
    }
    let service = Service::new(Config::system());
    let served = zbus::block_on(serve(Arc::clone(&service)));
    // However serving ended, the transaction that runs stops between two steps before the
    // process exits. Returning from `main` would end its thread wherever it is, in the middle of
    // a package.
    service.shut_down();
    service.wait_until_idle();
    match served {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("piko-daemon: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Becomes piko's exec helper if this process was started as one.
fn exec_helper() -> Option<ExitCode> {
    let mut arguments = std::env::args_os();
    let _program = arguments.next();
    if !piko_txn::exec::is_helper_argument(&arguments.next()?) {
        return None;
    }
    let Err(message) = piko_txn::exec::helper_main(&arguments.collect::<Vec<_>>());
    eprintln!("piko-daemon: {message}");
    Some(ExitCode::FAILURE)
}

/// Serves the service on the system bus, until it has been idle long enough to exit, a
/// terminate request has stopped it, or the bus has closed.
async fn serve(service: Arc<Service>) -> zbus::Result<()> {
    let connection = zbus::connection::Builder::system().build().await?;
    let authority = Arc::new(Authority::polkit(&connection).await?);
    let departures = start(&service, &connection, Arc::clone(&authority)).await?;

    let terminate = Arc::clone(&service);
    let mut signals = signal_hook::iterator::Signals::new([SIGTERM, SIGINT, SIGHUP])?;
    std::thread::Builder::new().name("piko-signals".to_owned()).spawn(move || {
        // Every signal only asks for a stop. The transaction that runs stops between two steps,
        // and the service exits once it has ended. systemd sends the signal to this process
        // alone, so a scriptlet that runs finishes first.
        for _ in signals.forever() {
            terminate.shut_down();
        }
    })?;

    let idle = Arc::clone(&service);
    let exit = connection.clone();
    std::thread::Builder::new().name("piko-idle".to_owned()).spawn(move || {
        idle.wait_until_idle();
        // The name is released first, so the next call starts a new instance rather than
        // reaching one that exits.
        let _ = zbus::block_on(exit.release_name(piko_dbus::BUS_NAME));
        std::process::exit(0);
    })?;

    watch_departures(&service, &authority, departures).await;
    // The bus has closed: no caller can reach the service, or be told anything more.
    Ok(())
}

/// Serves the manager object on `connection`, and owns the bus name.
///
/// The object is served before the name is owned. A caller that D-Bus activation started this
/// process for then finds the object as soon as the name exists. The departures are subscribed
/// to before the name is owned too, so no caller can leave unseen. Give them to
/// [`watch_departures`].
async fn start(
    service: &Arc<Service>,
    connection: &zbus::Connection,
    authority: Arc<Authority>,
) -> zbus::Result<NameOwnerChangedStream> {
    connection
        .object_server()
        .at(piko_dbus::MANAGER_PATH, Manager::new(authority, Arc::clone(service)))
        .await?;
    let bus = zbus::fdo::DBusProxy::new(connection).await?;
    // An empty new owner: the name is gone. A unique name is its own owner, so this is a
    // connection that closed.
    let departures = bus.receive_name_owner_changed_with_args(&[(2, "")]).await?;
    // Before the name is owned, so no caller of this process can have copies there. Another
    // process that owns the name can.
    if !bus.name_has_owner(piko_dbus::BUS_NAME.try_into()?).await?
        && let Err(error) = worker::remove_copies(&service.config.staging)
    {
        eprintln!("piko-daemon: the package files of a killed service are still there: {error}");
    }
    connection.request_name(piko_dbus::BUS_NAME).await?;
    Ok(departures)
}

/// Cancels the transaction of each caller that leaves the bus, and withdraws the polkit checks
/// about that caller, for as long as the bus runs.
///
/// Nobody is left to read the answer of such a check, so the authentication dialog it opened is
/// closed rather than left on the user's screen.
async fn watch_departures(
    service: &Service,
    authority: &Authority,
    mut departures: NameOwnerChangedStream,
) {
    while let Some(signal) =
        std::future::poll_fn(|context| Pin::new(&mut departures).poll_next(context)).await
    {
        if let Ok(args) = signal.args() {
            let name = args.name().as_str();
            service.owner_left(name);
            authority.cancel_caller(name).await;
        }
    }
}
