//! The calls of the piko service that create no transaction: the keys, and the pending files.
//!
//! Each call opens its own connection to the system bus. The service answers with the values it
//! decided; this module only carries them, and turns a bus error into a [`Failure`].

use piko_dbus::{KeyList, ManagerProxy, PendingContents, PendingEntry, WireMessage};

use crate::transaction::client::{Failure, failure};

/// The manager of the service, on a new connection to the system bus.
async fn manager() -> Result<ManagerProxy<'static>, Failure> {
    let connection = zbus::Connection::system().await.map_err(unavailable)?;
    ManagerProxy::new(&connection).await.map_err(unavailable)
}

/// The failure of a connection to the system bus.
fn unavailable(error: zbus::Error) -> Failure {
    Failure::Unavailable(error.to_string())
}

/// The keys of the signature keyring.
pub(crate) async fn list_keys() -> Result<KeyList, Failure> {
    manager().await?.list_keys().await.map_err(failure)
}

/// The pending files, and the problems met while looking for them.
pub(crate) async fn list_pending() -> Result<(Vec<PendingEntry>, Vec<WireMessage>), Failure> {
    manager().await?.list_pending().await.map_err(failure)
}

/// The two files of `pacfile`, and the base of a three-way merge.
pub(crate) async fn read_pending(pacfile: String) -> Result<PendingContents, Failure> {
    manager().await?.read_pending(&pacfile).await.map_err(failure)
}

/// Resolves `pacfile` as `resolution` says, with `merged` for a merge. The answer is why it
/// failed, or an empty message.
pub(crate) async fn resolve_pending(
    pacfile: String,
    resolution: &'static str,
    merged: Vec<u8>,
) -> Result<WireMessage, Failure> {
    manager().await?.resolve_pending(&pacfile, resolution, &merged).await.map_err(failure)
}
