//! The lock that keeps the machine on while a commit changes the system.
//!
//! A shutdown cancels the transaction between two steps, so no package is left half written. But a
//! cancelled commit runs no `PostTransaction` hook, so it can leave a new kernel with no initramfs.
//! logind refuses a shutdown and a suspend while a program holds a `block` lock, to root too. An
//! administrator who authenticates can ignore the lock, and `systemctl reboot --force` does not ask
//! logind.
//!
//! The lock is a precaution, never a condition: with no logind, or with one that does not answer,
//! the commit runs without it.

use std::sync::mpsc;
use std::time::Duration;

/// How long logind has to answer. The commit waits for it.
const PATIENCE: Duration = Duration::from_secs(5);

/// A lock of logind. Dropping it closes the descriptor, which releases the lock.
#[derive(Debug)]
#[must_use = "dropping the lock releases it at once"]
pub(crate) struct AwakeLock(#[expect(dead_code, reason = "held for its drop")] zbus::OwnedFd);

/// Asks logind, over `connection`, to refuse a shutdown and a suspend until the lock is dropped.
///
/// # Errors
///
/// Why there is no lock, for the journal of the service.
pub(crate) fn keep_awake(connection: &zbus::Connection) -> Result<AwakeLock, String> {
    let (answer, receiver) = mpsc::channel();
    let connection = connection.clone();
    // A thread of its own, because a call of zbus has no time limit. An answer that comes too late
    // is dropped with the channel, and its lock with it.
    std::thread::Builder::new()
        .name("piko-inhibit".to_owned())
        .spawn(move || {
            let _ = answer.send(zbus::block_on(inhibit(&connection)));
        })
        .map_err(|error| error.to_string())?;
    match receiver.recv_timeout(PATIENCE) {
        Ok(lock) => lock.map(AwakeLock).map_err(|error| error.to_string()),
        Err(_) => Err("logind did not answer".to_owned()),
    }
}

async fn inhibit(connection: &zbus::Connection) -> zbus::Result<zbus::OwnedFd> {
    let reply = connection
        .call_method(
            Some("org.freedesktop.login1"),
            "/org/freedesktop/login1",
            Some("org.freedesktop.login1.Manager"),
            "Inhibit",
            &("shutdown:sleep", "piko", "Packages are being installed or removed", "block"),
        )
        .await?;
    reply.body().deserialize()
}
