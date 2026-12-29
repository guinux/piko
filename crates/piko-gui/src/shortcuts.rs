//! The keyboard shortcuts of the main window, and the actions they start.
//!
//! Each shortcut starts a `gio` action of the window or of the application. A menu item that
//! starts the same action shows its shortcut beside it, and the shortcuts dialog lists each one.

use relm4::adw;
use relm4::adw::prelude::*;
use relm4::gtk;

use crate::i18n::tr;
use crate::screen::Screen;

/// The action that shows the search screen and puts the focus in its field.
pub(crate) const SEARCH: &str = "search";
/// The action that checks for updates, with no password. It is disabled while a check runs.
pub(crate) const CHECK: &str = "check";
/// The action of the menu that refreshes the databases of the system and downloads every one, as
/// `pacman -Syy` does. No accelerator starts it: it asks for a password.
pub(crate) const REFRESH: &str = "refresh";
/// The action that installs or removes the packages of the selection.
pub(crate) const APPLY_SELECTION: &str = "apply-selection";
/// The action that asks for package files to install.
pub(crate) const INSTALL_FILES: &str = "install-files";
/// The action that shows the screen its parameter names (`Screen::name`).
pub(crate) const SCREEN: &str = "screen";
/// The action that shows the members of the group its parameter names. A link of the details
/// starts it; no accelerator does.
pub(crate) const SHOW_GROUP: &str = "show-group";
/// The action of the application that shows the window and the available updates. The icon of
/// `piko-updates` starts it over the session bus, so its name is part of the interface the two
/// share. No accelerator starts it.
pub(crate) const SHOW_UPDATES: &str = piko_dbus::updates::SHOW_UPDATES;
/// The action that stops the application, which GNOME applications bind to Ctrl+Q.
pub(crate) const QUIT: &str = "quit";
/// The action that shows the shortcuts dialog, which GNOME applications bind to Ctrl+?.
pub(crate) const SHORTCUTS: &str = "shortcuts";
/// The action that shows the preferences, which GNOME applications bind to Ctrl+,.
pub(crate) const PREFERENCES: &str = "preferences";
/// The action that shows the about dialog. No accelerator starts it.
pub(crate) const ABOUT: &str = "about";

/// The detailed action name of each shortcut, and its accelerators, in the syntax of
/// `gtk::accelerator_parse`. An action name with `::` carries a string parameter.
pub(crate) fn all() -> Vec<(String, Vec<&'static str>)> {
    let mut shortcuts = vec![
        (format!("win.{SEARCH}"), vec!["<Control>f"]),
        (format!("win.{CHECK}"), vec!["<Control>r", "F5"]),
        (format!("win.{INSTALL_FILES}"), vec!["<Control>o"]),
        (format!("win.{APPLY_SELECTION}"), vec!["<Control>Return"]),
        (format!("win.{PREFERENCES}"), vec!["<Control>comma"]),
        (format!("win.{SHORTCUTS}"), vec!["<Control>question"]),
        (format!("app.{QUIT}"), vec!["<Control>q"]),
        // GTK gives each window the `window.close` action.
        ("window.close".to_owned(), vec!["<Control>w"]),
    ];
    // Alt and the position of a screen in the sidebar shows it, as Alt and a number selects a
    // tab in a GNOME application.
    for (screen, key) in Screen::ALL.iter().zip(1_u8..=9) {
        shortcuts.push((format!("win.{SCREEN}::{}", screen.name()), vec![screen_key(key)]));
    }
    shortcuts
}

/// The accelerator of the screen at position `key` in the sidebar, from 1.
const fn screen_key(key: u8) -> &'static str {
    match key {
        1 => "<Alt>1",
        2 => "<Alt>2",
        3 => "<Alt>3",
        4 => "<Alt>4",
        5 => "<Alt>5",
        6 => "<Alt>6",
        7 => "<Alt>7",
        8 => "<Alt>8",
        _ => "<Alt>9",
    }
}

/// The keys of a shortcut in the shortcuts dialog.
#[derive(Debug)]
enum Keys {
    /// The accelerators that [`all`] gives this detailed action name.
    Action(String),
    /// The keys a widget reads itself, with no action, in the syntax of
    /// `gtk::accelerator_parse`: Space in a package list, Alt+Left in the details,
    /// Escape beside or in them.
    Widget(&'static str),
}

/// The sections of the shortcuts dialog: the title of each, and the title and the keys of each
/// of its shortcuts.
fn described() -> Vec<(String, Vec<(String, Keys)>)> {
    let action = |name: &str| Keys::Action(format!("win.{name}"));
    let general = vec![
        (tr!("gui-shortcut-search"), action(SEARCH)),
        (tr!("gui-check"), action(CHECK)),
        (tr!("gui-shortcut-install-files"), action(INSTALL_FILES)),
        (tr!("gui-preferences"), action(PREFERENCES)),
        (tr!("gui-shortcuts"), action(SHORTCUTS)),
        (tr!("gui-shortcut-close"), Keys::Action("window.close".to_owned())),
        (tr!("gui-shortcut-quit"), Keys::Action(format!("app.{QUIT}"))),
    ];
    let packages = vec![
        (tr!("gui-shortcut-mark"), Keys::Widget("space")),
        (tr!("gui-shortcut-mark-range"), Keys::Widget("<Shift>space")),
        (tr!("gui-shortcut-apply"), action(APPLY_SELECTION)),
        (tr!("gui-shortcut-back"), Keys::Widget("<Alt>Left")),
        (tr!("gui-details-close"), Keys::Widget("Escape")),
    ];
    let screens = Screen::ALL
        .iter()
        .map(|screen| (screen.title(), action(&format!("{SCREEN}::{}", screen.name()))))
        .collect();
    vec![
        (tr!("gui-shortcuts-general"), general),
        (tr!("gui-shortcuts-packages"), packages),
        (tr!("gui-shortcuts-screens"), screens),
    ]
}

/// The shortcuts dialog: each shortcut of [`all`], with the keys it gives the action, and the
/// keys the widgets read themselves.
pub(crate) fn dialog() -> adw::ShortcutsDialog {
    let shortcuts = all();
    let dialog = adw::ShortcutsDialog::new();
    for (title, items) in described() {
        let section = adw::ShortcutsSection::new(Some(&title));
        for (title, keys) in items {
            let accelerator = match keys {
                Keys::Action(action) => shortcuts
                    .iter()
                    .find(|(name, _)| *name == action)
                    .map(|(_, accels)| accels.join(" "))
                    .unwrap_or_default(),
                Keys::Widget(keys) => keys.to_owned(),
            };
            section.add(adw::ShortcutsItem::new(&title, &accelerator));
        }
        dialog.add(section);
    }
    dialog
}

/// Gives each shortcut of [`all`] to `application`.
pub(crate) fn install(application: &impl IsA<gtk::Application>) {
    for (action, accels) in all() {
        application.set_accels_for_action(&action, &accels);
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a test fails on the first wrong value")]
mod tests {
    use super::*;

    #[test]
    fn each_accelerator_starts_one_action() {
        let shortcuts = all();
        let mut accels: Vec<&str> =
            shortcuts.iter().flat_map(|(_, accels)| accels).copied().collect();
        let count = accels.len();
        accels.sort_unstable();
        accels.dedup();
        assert_eq!(accels.len(), count);
    }

    #[test]
    fn the_dialog_lists_each_shortcut_once() {
        let mut listed: Vec<String> = described()
            .into_iter()
            .flat_map(|(_, items)| items)
            .filter_map(|(_, keys)| match keys {
                Keys::Action(action) => Some(action),
                Keys::Widget(_) => None,
            })
            .collect();
        let mut installed: Vec<String> = all().into_iter().map(|(action, _)| action).collect();
        listed.sort_unstable();
        installed.sort_unstable();
        assert_eq!(listed, installed);
    }

    #[test]
    fn each_screen_has_a_shortcut_that_names_it() {
        let shortcuts = all();
        for (index, screen) in Screen::ALL.iter().enumerate() {
            let action = format!("win.{SCREEN}::{}", screen.name());
            let (_, accels) = shortcuts.iter().find(|(name, _)| *name == action).unwrap();
            assert_eq!(accels, &[format!("<Alt>{}", index.checked_add(1).unwrap())]);
            assert_eq!(Screen::named(screen.name()), Some(*screen));
        }
    }
}
