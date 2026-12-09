//! The keyboard shortcuts of the main window, and the actions they start.
//!
//! Each shortcut starts a `gio` action of the window or of the application. A menu item that
//! starts the same action shows its shortcut beside it.

use relm4::gtk;
use relm4::gtk::prelude::*;

use crate::screen::Screen;

/// The action that shows the search screen and puts the focus in its field.
pub(crate) const SEARCH: &str = "search";
/// The action that refreshes the repositories.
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
/// The action that stops the application, which GNOME applications bind to Ctrl+Q.
pub(crate) const QUIT: &str = "quit";

/// The detailed action name of each shortcut, and its accelerators, in the syntax of
/// `gtk::accelerator_parse`. An action name with `::` carries a string parameter.
pub(crate) fn all() -> Vec<(String, Vec<&'static str>)> {
    let mut shortcuts = vec![
        (format!("win.{SEARCH}"), vec!["<Control>f"]),
        (format!("win.{REFRESH}"), vec!["<Control>r", "F5"]),
        (format!("win.{INSTALL_FILES}"), vec!["<Control>o"]),
        (format!("win.{APPLY_SELECTION}"), vec!["<Control>Return"]),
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
