//! The graphical frontend of piko, built with Relm4 over GTK 4 and libadwaita.
//!
//! This process runs as an ordinary user. It reads the package databases itself, and asks
//! `piko-daemon` over D-Bus for each change to the system. It decides nothing about packages:
//! it shows the values the library crates and the service already decided.
//!
//! # What this version does
//!
//! It opens the main window: a sidebar with the home screen, the core screens (updates, search,
//! installed packages, groups) and the system screens (repositories, history, `.pacnew` files,
//! keys). The home screen says whether the system is up to date and what waits for the user.
//! The others show the available updates, a search of the installed and repository packages,
//! the installed packages, the packages of each repository, the transaction history, and the
//! details of a package. It runs each transaction through the service, compares and resolves
//! the `.pacnew` files, and lists the keys of the keyring. The user marks packages in the lists
//! and the details, and one transaction installs or removes them together. The window follows
//! the color scheme of the desktop, and its text follows the language of the session. Keyboard
//! shortcuts start the search, the refresh, the file dialog, the transaction of the selection
//! and each screen.
//! The preferences turn the automatic check of `piko-updates` on or off.
//! Closing the window while a transaction runs asks first, and only hides it: the transaction
//! ends in the background, and a notification says how it ended. A notification also says it
//! when the window is not the active one.

mod accessible;
mod background;
mod details;
mod i18n;
mod package_list;
mod preferences;
mod screen;
mod screens;
mod selection;
mod service;
mod shortcuts;
mod side_pane;
mod sidebar;
mod states;
mod system;
mod transaction;
mod update_check;
mod window;

/// The application ID: the name the desktop knows this program by, and the name it owns on
/// the session bus. The service owns `org.manjaro.Piko1` on the system bus, so the two never
/// meet. The desktop file and the icon in `data/` have this name, so the desktop finds the
/// file of the window.
pub(crate) const APPLICATION_ID: &str = "org.manjaro.Piko";

/// Where the icons the frontend carries are, in its resources.
const ICONS: &str = "/org/manjaro/Piko/icons";

/// The few styles libadwaita has no class for. Each color is a libadwaita named color, so the
/// dark scheme needs no rule of its own.
const STYLE: &str = "
.chip { min-height: 32px; padding: 0 14px; border-radius: 16px; font-weight: 500; }
.chip:checked { background-color: var(--accent-bg-color); color: var(--accent-fg-color); }
.badge { padding: 3px 10px; border-radius: 11px; font-size: 0.85em; font-weight: 600; }
.badge.success { color: var(--success-color); background-color: alpha(var(--success-bg-color), 0.15); }
.badge.accent { color: var(--accent-color); background-color: alpha(var(--accent-bg-color), 0.15); }
.badge.warning { color: var(--warning-color); background-color: alpha(var(--warning-bg-color), 0.15); }
.badge.neutral { color: alpha(currentColor, 0.7); background-color: alpha(currentColor, 0.08); }
.badge.error { color: var(--error-color); background-color: alpha(var(--error-bg-color), 0.15); }
.badge.purple { color: var(--purple-3); background-color: alpha(var(--purple-3), 0.15); }
.count-badge { min-width: 22px; min-height: 22px; padding: 0 7px; border-radius: 11px; color: var(--accent-fg-color); background-color: var(--accent-bg-color); font-size: 0.85em; font-weight: 600; }
.count-badge.warning { color: var(--warning-fg-color); background-color: var(--warning-bg-color); }
statuspage.success-icon .icon { color: var(--success-color); opacity: 1; }
.tile { padding: 14px 16px; }
.status-card { padding: 14px 16px; border-radius: 12px; }
.status-card.status-error { background-color: alpha(var(--error-bg-color), 0.15); }
.status-card.status-warning { background-color: alpha(var(--warning-bg-color), 0.15); }
listview.package-list { background: none; }
listview.file-list > row { padding: 0; min-height: 0; }
listview.package-list > row, listview.package-list > row:hover, listview.package-list > row:selected { padding: 0; background: none; outline: none; }
.package-row { padding: 8px 12px; margin: 0 16px; color: var(--card-fg-color); background-color: var(--card-bg-color); border: 0 solid var(--card-shade-color); border-width: 0 1px 1px 1px; }
.package-row.first { margin-top: 12px; border-top-width: 1px; border-top-left-radius: 12px; border-top-right-radius: 12px; }
.package-row.last { margin-bottom: 24px; border-bottom-left-radius: 12px; border-bottom-right-radius: 12px; }
.package-row.to-install { background-image: linear-gradient(alpha(var(--success-bg-color), 0.12), alpha(var(--success-bg-color), 0.12)); }
.package-row.to-remove { background-image: linear-gradient(alpha(var(--error-bg-color), 0.12), alpha(var(--error-bg-color), 0.12)); }
listview.package-list > row:hover > .package-row { background-image: linear-gradient(alpha(currentColor, 0.03), alpha(currentColor, 0.03)); }
listview.package-list > row:selected > .package-row { background-image: linear-gradient(alpha(var(--accent-bg-color), 0.2), alpha(var(--accent-bg-color), 0.2)); }
listview.package-list > row:focus-visible > .package-row { outline: 2px solid alpha(var(--accent-color), 0.5); outline-offset: -2px; }
";

fn main() {
    // The icons the frontend carries, which the window adds to the icon theme.
    if let Err(error) = relm4::gtk::gio::resources_register_include!("piko-gui.gresource") {
        eprintln!("piko-gui: the icons of the frontend cannot be read: {error}");
    }
    let app = relm4::RelmApp::new(APPLICATION_ID);
    relm4::set_global_css(STYLE);
    app.run::<window::Window>(());
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    /// The desktop file starts this program, and names the icon and the window by the
    /// application ID. Each variant of the icon has that name too.
    #[test]
    fn the_desktop_file_names_the_application() {
        let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("data");
        let entry = include_str!("../data/org.manjaro.Piko.desktop");
        assert!(data.join(format!("{APPLICATION_ID}.desktop")).is_file());
        for variant in ["", "-symbolic", "-updates-symbolic"] {
            assert!(data.join(format!("icons/{APPLICATION_ID}{variant}.svg")).is_file());
        }
        assert!(entry.contains(&format!("\nIcon={APPLICATION_ID}\n")));
        assert!(entry.contains(&format!("\nExec={}\n", env!("CARGO_BIN_NAME"))));
        assert!(entry.contains("\nDBusActivatable=true\n"));
        let service = include_str!("../data/org.manjaro.Piko.service");
        assert!(service.contains(&format!("\nName={APPLICATION_ID}\n")));
        let program =
            format!("\nExec=/usr/bin/{} --gapplication-service\n", env!("CARGO_BIN_NAME"));
        assert!(service.contains(&program));
    }
}
