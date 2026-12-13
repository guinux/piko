//! The preferences dialog: whether piko checks for updates on its own.

use std::cell::Cell;
use std::rc::Rc;

use relm4::adw::prelude::*;
use relm4::{adw, gtk};

use crate::i18n::tr;
use crate::update_check::{self, State};

/// The preferences dialog. The switch works once systemd has given its state.
pub(crate) fn dialog() -> adw::PreferencesDialog {
    let check = adw::SwitchRow::builder()
        .title(tr!("gui-preferences-check"))
        .subtitle(tr!("gui-preferences-check-details"))
        .use_markup(false)
        .sensitive(false)
        .build();
    let group = adw::PreferencesGroup::builder().title(tr!("gui-preferences-updates")).build();
    group.add(&check);
    let page = adw::PreferencesPage::new();
    page.add(&group);
    let dialog = adw::PreferencesDialog::new();
    dialog.add(&page);

    // The state the switch shows for systemd. A switch that differs from it was turned by the
    // user.
    let known = Rc::new(Cell::new(false));
    let parent = dialog.downgrade();
    let shown = Rc::clone(&known);
    check.connect_active_notify(move |check| {
        let on = check.is_active();
        if on == shown.get() {
            return;
        }
        check.set_sensitive(false);
        let (check, known, parent) = (check.clone(), Rc::clone(&shown), parent.clone());
        gtk::glib::spawn_future_local(async move {
            let problem = change(on).await;
            show(&check, &known).await;
            if let (Some(problem), Some(dialog)) = (problem, parent.upgrade()) {
                dialog.add_toast(adw::Toast::builder().title(problem).use_markup(false).build());
            }
        });
    });
    gtk::glib::spawn_future_local(async move { show(&check, &known).await });
    dialog
}

/// Turns the check on or off. Returns what to tell the user when it did not work.
async fn change(on: bool) -> Option<String> {
    if let Err(reason) = update_check::set(on).await {
        return Some(tr!("gui-preferences-check-failed", reason = reason));
    }
    if on {
        return None;
    }
    // GNOME Shell keeps the notification of `piko-updates` when the program stops.
    relm4::main_application().withdraw_notification(piko_dbus::updates::NOTIFICATION);
    // An administrator can enable the timer for every user, and a user cannot undo that.
    (update_check::state().await == Ok(State::On)).then(|| tr!("gui-preferences-check-global"))
}

/// Makes `check` show the state systemd gives, and records it in `known`.
async fn show(check: &adw::SwitchRow, known: &Cell<bool>) {
    let state = update_check::state().await;
    let on = state == Ok(State::On);
    known.set(on);
    check.set_active(on);
    check.set_sensitive(matches!(state, Ok(State::On | State::Off)));
    check.set_subtitle(&match state {
        Ok(State::On | State::Off) => tr!("gui-preferences-check-details"),
        Ok(State::Missing) => tr!("gui-preferences-check-missing"),
        Err(reason) => tr!("gui-preferences-check-unknown", reason = reason),
    });
}
