//! The calls of the piko service that create no transaction: the keys, the pending files, and the
//! restart of the services.
//!
//! Each call opens its own connection to the system bus. The service answers with the values it
//! decided; this module only carries them, and turns a bus error into a [`Failure`].

use std::collections::HashMap;

use piko_dbus::{KeyList, ManagerProxy, PendingContents, PendingEntry, WireMessage, action};
use piko_txn::merge::Pair;
use zbus_polkit::policykit1::{AuthorityProxy, CheckAuthorizationFlags, Subject};

use crate::transaction::client::{Failure, failure, unavailable};

/// The manager of the service, on a new connection to the system bus.
async fn manager() -> Result<ManagerProxy<'static>, Failure> {
    let connection = zbus::Connection::system().await.map_err(unavailable)?;
    ManagerProxy::new(&connection).await.map_err(unavailable)
}

pub(crate) async fn list_keys() -> Result<KeyList, Failure> {
    manager().await?.list_keys().await.map_err(failure)
}

/// The keys, when the service lists them with no password. `None` otherwise.
pub(crate) async fn list_keys_quietly() -> Option<KeyList> {
    if !allowed_quietly(action::LIST_KEYS).await {
        return None;
    }
    list_keys().await.ok()
}

/// The pending files, and the problems met while looking for them.
pub(crate) async fn list_pending() -> Result<(Vec<PendingEntry>, Vec<WireMessage>), Failure> {
    manager().await?.list_pending().await.map_err(failure)
}

/// What [`list_pending`] gives, when the service lists the files with no password. `None`
/// otherwise.
pub(crate) async fn list_pending_quietly() -> Option<(Vec<PendingEntry>, Vec<WireMessage>)> {
    if !allowed_quietly(action::LIST_PENDING).await {
        return None;
    }
    list_pending().await.ok()
}

/// Whether polkit grants `action` to this process with no authentication. A user outside an
/// active session would otherwise see a password dialog that nothing asked for.
async fn allowed_quietly(action: &str) -> bool {
    let Ok(connection) = zbus::Connection::system().await else { return false };
    let Ok(authority) = AuthorityProxy::new(&connection).await else { return false };
    let Ok(subject) = Subject::new_for_pid(std::process::id(), None, None) else { return false };
    authority
        .check_authorization(
            &subject,
            action,
            &HashMap::new(),
            CheckAuthorizationFlags::empty(),
            "",
        )
        .await
        .is_ok_and(|answer| answer.is_authorized)
}

/// The two files of `pacfile`, and the base of a three-way merge.
pub(crate) async fn read_pending(pacfile: String) -> Result<PendingContents, Failure> {
    manager().await?.read_pending(&pacfile).await.map_err(failure)
}

/// Resolves `pacfile` as `resolution` says: a removal or an overwrite. The answer is why it failed, or
/// an empty message.
pub(crate) async fn resolve_pending(
    pacfile: String,
    resolution: &'static str,
) -> Result<WireMessage, Failure> {
    manager().await?.resolve_pending(&pacfile, resolution, &[]).await.map_err(failure)
}

/// Writes `merged`, made from the bytes of the pair `read`, over the installed file `pacfile` belongs
/// to. The answer is why it failed, or an empty message.
pub(crate) async fn merge_pending(
    pacfile: String,
    read: Pair,
    merged: Vec<u8>,
) -> Result<WireMessage, Failure> {
    let target = read.target.unwrap_or_default();
    let pending = read.pacfile.unwrap_or_default();
    manager().await?.merge_pending(&pacfile, &target, &pending, &merged).await.map_err(failure)
}

/// Restarts those of `services` that still run old versions. The answer is why it failed, or an
/// empty message, and what `systemctl` printed.
pub(crate) async fn restart_services(
    services: Vec<String>,
) -> Result<(WireMessage, Vec<String>), Failure> {
    let names: Vec<&str> = services.iter().map(String::as_str).collect();
    manager().await?.restart_services(&names).await.map_err(failure)
}
