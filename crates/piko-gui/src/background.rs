//! A transaction that outlives its window, and the notification of its end.
//!
//! The service cancels the transaction of a client that leaves the bus. So while a transaction
//! runs to its end with no more answer from the user, closing the window asks first, and only
//! hides it: the process stays on the bus, and the transaction ends in the background. A button
//! of the transaction dialog hides the window with no question. A notification then says how
//! the transaction ended, and the window closes. When no notification server is on the session
//! bus, a failure shows the window again instead: nothing else would tell the user.
//!
//! The end of a transaction is also notified when the window shows but is not the active window.
//! The notification goes once the window is active again.

use std::cell::Cell;
use std::rc::Rc;

use relm4::adw::prelude::*;
use relm4::{adw, gtk};

use crate::i18n::tr;
use crate::transaction::pages::Ending;

/// The identifier of the notification of a transaction: the end of a transaction replaces the
/// notification of the one before.
const NOTIFICATION: &str = "transaction";

/// The bus names that show the notifications of an application outside a sandbox: GLib sends
/// to the first one that has an owner.
const NOTIFICATION_SERVERS: [&str; 2] = ["org.gtk.Notifications", "org.freedesktop.Notifications"];

/// How long the session bus has to list its names, in milliseconds.
const LIST_TIMEOUT: i32 = 2000;

/// The response of the dialog that keeps the window.
const KEEP: &str = "keep";

/// The response of the dialog that hides the window.
const HIDE: &str = "hide";

/// Whether a transaction runs to its end with no more answer from the user. The window and its
/// close handler share it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Unattended(Rc<Cell<bool>>);

impl Unattended {
    /// Records that a transaction now runs on its own.
    pub(crate) fn start(&self) {
        self.0.set(true);
    }

    /// Whether a transaction runs on its own.
    fn get(&self) -> bool {
        self.0.get()
    }
}

/// What the window does when a transaction ends.
#[derive(Debug, Eq, PartialEq)]
enum After {
    /// Nothing: the user sees the end page.
    Nothing,
    /// Notify the end: the window shows, but the user looks at another one.
    Notify,
    /// Notify the end, then close the window: the user closed it while the transaction ran.
    NotifyAndClose,
}

/// What the window does when a transaction ends, from whether it shows and is active.
const fn after_end(visible: bool, active: bool) -> After {
    if !visible {
        After::NotifyAndClose
    } else if active {
        After::Nothing
    } else {
        After::Notify
    }
}

/// Asks before `window` closes while `unattended` holds, and withdraws the notification of a
/// transaction once the window is active.
///
/// While a dialog shows, the dialog host of the window takes the close request of the window
/// before this handler: it closes the dialog instead, and keeps the window. The transaction
/// dialog then asks with [`confirm`] itself.
pub(crate) fn install(window: &adw::ApplicationWindow, unattended: &Unattended) {
    let running = unattended.clone();
    window.connect_close_request(move |window| {
        if running.get() {
            confirm(window, &running);
            gtk::glib::Propagation::Stop
        } else {
            gtk::glib::Propagation::Proceed
        }
    });
    window.connect_is_active_notify(|window| {
        if window.is_active() {
            relm4::main_application().withdraw_notification(NOTIFICATION);
        }
    });
}

/// Takes in the end of a transaction: notifies it when the user does not look at the window,
/// and closes a window the user closed while the transaction ran.
pub(crate) fn ended(
    window: &adw::ApplicationWindow,
    unattended: &Unattended,
    ending: Option<&Ending>,
) {
    unattended.0.set(false);
    let after = after_end(window.is_visible(), window.is_active());
    if after != After::Nothing
        && let Some(ending) = ending
    {
        notify(ending);
    }
    if after != After::NotifyAndClose {
        return;
    }
    if ending.is_some_and(|ending| !ending.succeeded) {
        // The window shows the end page again when no server shows the notification.
        let hidden = window.clone();
        when_notifications_show(move |shown| {
            if shown {
                hidden.destroy();
            } else {
                hidden.present();
            }
        });
    } else {
        // The last window goes, so the application stops once it sent the notification. It
        // stops through its main loop, which sends what waits on the bus first.
        window.destroy();
    }
}

/// Calls `then` with whether a server on the session bus shows the notifications of piko. An
/// answer that does not come in time counts as no server.
fn when_notifications_show(then: impl FnOnce(bool) + 'static) {
    let Some(bus) = relm4::main_application().dbus_connection() else {
        then(false);
        return;
    };
    bus.call(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "ListNames",
        None,
        None,
        gtk::gio::DBusCallFlags::NONE,
        LIST_TIMEOUT,
        None::<&gtk::gio::Cancellable>,
        move |answer| {
            let names = answer.ok().and_then(|names| names.get::<(Vec<String>,)>());
            then(names.is_some_and(|(names,)| has_server(&names)));
        },
    );
}

/// Whether `names`, the names of the session bus, hold a notification server.
fn has_server(names: &[String]) -> bool {
    names.iter().any(|name| NOTIFICATION_SERVERS.contains(&name.as_str()))
}

/// The dialog that asks whether to close `window` while a transaction runs on its own.
pub(crate) fn confirm(window: &adw::ApplicationWindow, unattended: &Unattended) {
    let dialog = adw::AlertDialog::builder()
        .heading(tr!("gui-background-title"))
        .body(tr!("gui-background-body"))
        .default_response(KEEP)
        .close_response(KEEP)
        .build();
    dialog.add_responses(&[
        (KEEP, &tr!("gui-background-keep")),
        (HIDE, &tr!("gui-background-close")),
    ]);
    dialog.set_response_appearance(HIDE, adw::ResponseAppearance::Suggested);
    let shown = window.clone();
    let running = unattended.clone();
    dialog.connect_response(None, move |_, response| {
        if response == HIDE {
            hide(&shown, &running);
        }
    });
    dialog.present(Some(window));
}

/// Hides `window` while `unattended` holds: the transaction ends in the background.
pub(crate) fn hide(window: &adw::ApplicationWindow, unattended: &Unattended) {
    // The transaction can end before the user answers. A hidden window would then wait for an
    // end that already came, so the window goes at once. A close request would only close the
    // dialog of the end.
    if unattended.get() {
        window.set_visible(false);
    } else {
        window.destroy();
    }
}

/// Sends the notification of `ending`. Activating it shows the window, or starts piko again
/// once the window closed.
fn notify(ending: &Ending) {
    let notification = gtk::gio::Notification::new(&ending.heading);
    if !ending.body.is_empty() {
        notification.set_body(Some(&ending.body));
    }
    relm4::main_application().send_notification(Some(NOTIFICATION), &notification);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_end_is_notified_only_when_the_user_does_not_look_at_the_window() {
        assert_eq!(after_end(true, true), After::Nothing);
        assert_eq!(after_end(true, false), After::Notify);
        assert_eq!(after_end(false, false), After::NotifyAndClose);
        assert_eq!(after_end(false, true), After::NotifyAndClose);
    }

    #[test]
    fn either_notification_server_counts() {
        let names = |list: &[&str]| list.iter().map(ToString::to_string).collect::<Vec<_>>();
        assert!(has_server(&names(&[":1.4", "org.freedesktop.Notifications"])));
        assert!(has_server(&names(&["org.gtk.Notifications"])));
        assert!(!has_server(&names(&[":1.4", "org.freedesktop.DBus"])));
    }
}
