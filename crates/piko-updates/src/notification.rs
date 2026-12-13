//! The notification of GNOME Shell, which takes no panel icon without an extension.
//!
//! It goes through `org.gtk.Notifications`, not `org.freedesktop.Notifications`. GNOME Shell keeps
//! such a notification when its sender exits, and after a restart of the session. A click starts
//! the graphical frontend with one of its actions, with no help from the sender. Only GNOME Shell
//! owns that name: the other desktops get theirs from [`crate::popup`].

use std::collections::HashMap;

use piko_dbus::updates::NOTIFICATION;
use zbus::Variant;

use crate::desktop::{FRONTEND, SHOW_UPDATES};
use crate::i18n::tr;

/// The name GNOME Shell owns to take the notifications of applications.
pub(crate) const SHELL: &str = "org.gtk.Notifications";
/// The path of its object.
pub(crate) const SHELL_PATH: &str = "/org/gtk/Notifications";

/// Says that `count` updates are available, in place of the last notification, which has
/// the same identifier. The shell shows
/// it over the windows, then keeps it in its list.
///
/// Returns `false` when no GNOME Shell runs.
///
/// # Errors
///
/// When the shell refuses it: it wants the desktop file of the frontend installed.
pub(crate) async fn show(connection: &zbus::Connection, count: u32) -> zbus::Result<bool> {
    if !has_shell(connection).await? {
        return Ok(false);
    }
    let content: HashMap<&str, Variant<'_>> = HashMap::from([
        ("title", Variant::from(tr!("updates-count", count = count))),
        ("priority", Variant::from("normal")),
        ("default-action", Variant::from(format!("app.{SHOW_UPDATES}"))),
    ]);
    connection
        .call_method(
            Some(SHELL),
            SHELL_PATH,
            Some(SHELL),
            "AddNotification",
            &(FRONTEND, NOTIFICATION, content),
        )
        .await?;
    Ok(true)
}

/// Removes the notification, also one that an earlier process sent.
///
/// # Errors
///
/// When the shell does not answer.
pub(crate) async fn withdraw(connection: &zbus::Connection) -> zbus::Result<()> {
    if has_shell(connection).await? {
        connection
            .call_method(
                Some(SHELL),
                SHELL_PATH,
                Some(SHELL),
                "RemoveNotification",
                &(FRONTEND, NOTIFICATION),
            )
            .await?;
    }
    Ok(())
}

/// Whether GNOME Shell runs.
async fn has_shell(connection: &zbus::Connection) -> zbus::Result<bool> {
    let bus = zbus::fdo::DBusProxy::new(connection).await?;
    Ok(bus.name_has_owner(SHELL.try_into()?).await?)
}
