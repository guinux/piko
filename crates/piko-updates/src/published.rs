//! The object that publishes the available updates on the session bus.

use std::sync::mpsc::Sender;

use piko_dbus::updates::UpdateEntry;
use zbus::interface;
use zbus::object_server::{InterfaceRef, SignalEmitter};

use crate::found::Found;
use crate::program::Event;

/// The `org.manjaro.Piko.Updates1` object.
pub(crate) struct Published {
    found: Found,
    checking: bool,
    events: Sender<Event>,
}

impl Published {
    /// An object that publishes `found`, and sends each call to `events`.
    pub(crate) fn new(found: Found, events: Sender<Event>) -> Self {
        Self { found, checking: false, events }
    }
}

#[interface(name = "org.manjaro.Piko.Updates1")]
impl Published {
    /// Starts a check, and answers at once.
    fn check(&self, metered: bool) {
        // The receiver is gone only when the program exits.
        let _ = self.events.send(Event::Check { metered, quiet: false });
    }

    /// Starts a check whose result the client shows, and answers at once.
    fn check_quietly(&self, metered: bool) {
        let _ = self.events.send(Event::Check { metered, quiet: true });
    }

    /// How many updates are available.
    #[zbus(property)]
    fn count(&self) -> u32 {
        self.found.count()
    }

    /// The available updates, in name order.
    #[zbus(property)]
    fn updates(&self) -> Vec<UpdateEntry> {
        self.found.updates.clone()
    }

    /// When the repositories were last checked, or 0.
    #[zbus(property)]
    fn checked_at(&self) -> i64 {
        self.found.checked_at
    }

    /// Whether a check runs.
    #[zbus(property)]
    fn checking(&self) -> bool {
        self.checking
    }

    /// A check ended.
    #[zbus(signal)]
    async fn checked(emitter: &SignalEmitter<'_>, complete: bool) -> zbus::Result<()>;
}

/// Publishes `found` and `checking`, with a signal for each property that changed.
pub(crate) async fn publish(
    object: &InterfaceRef<Published>,
    found: &Found,
    checking: bool,
) -> zbus::Result<()> {
    let emitter = object.signal_emitter();
    let (updates, checked_at, check) = {
        let mut published = object.get_mut().await;
        let changed = (
            published.found.updates != found.updates,
            published.found.checked_at != found.checked_at,
            published.checking != checking,
        );
        published.found = found.clone();
        published.checking = checking;
        changed
    };
    let published = object.get().await;
    if updates {
        published.updates_changed(emitter).await?;
        published.count_changed(emitter).await?;
    }
    if checked_at {
        published.checked_at_changed(emitter).await?;
    }
    if check {
        published.checking_changed(emitter).await?;
    }
    Ok(())
}

/// Says that a check ended. `complete` is whether every repository was checked.
pub(crate) async fn announce(object: &InterfaceRef<Published>, complete: bool) -> zbus::Result<()> {
    Published::checked(object.signal_emitter(), complete).await
}

#[cfg(test)]
mod tests {
    use zbus::object_server::Interface;

    use super::*;

    /// The object serves the interface `piko_dbus::updates` names: the `interface` attribute
    /// needs a literal.
    #[test]
    fn the_object_serves_the_interface_piko_dbus_names() {
        assert_eq!(Published::name().as_str(), piko_dbus::updates::INTERFACE);
    }
}
