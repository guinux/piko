//! The screens of the main window, and where the sidebar shows each one.

use crate::i18n::tr;

/// A screen of the main window.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Screen {
    /// The state of the system, and what waits for the user.
    Home,
    /// The available updates, and the upgrade of the system.
    Updates,
    /// The search in the repositories, and the details of a package.
    Search,
    /// The installed packages.
    Installed,
    /// The package groups of the repositories, and the members of each.
    Groups,
    /// The configured repositories, and the packages of each one.
    Repositories,
    /// The transaction history.
    History,
    /// The `.pacnew` and `.pacsave` files that transactions left behind.
    Merge,
    /// The keys of the package signature keyring.
    Keys,
}

/// A group of screens in the sidebar.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Section {
    /// The home screen, and the screens of package management. This section has no heading.
    Packages,
    /// The screens that show the configuration and the state of the system.
    System,
}

impl Screen {
    /// Every screen, in the order of the sidebar.
    pub(crate) const ALL: [Self; 9] = [
        Self::Home,
        Self::Updates,
        Self::Search,
        Self::Installed,
        Self::Groups,
        Self::Repositories,
        Self::History,
        Self::Merge,
        Self::Keys,
    ];

    /// The screen at `index` in [`Screen::ALL`], as a `gtk::ListBoxRow` gives its position.
    pub(crate) fn at(index: i32) -> Option<Self> {
        usize::try_from(index).ok().and_then(|index| Self::ALL.get(index)).copied()
    }

    /// The name of the screen's page in the window's stack.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Home => "home",
            Self::Updates => "updates",
            Self::Search => "search",
            Self::Installed => "installed",
            Self::Groups => "groups",
            Self::Repositories => "repositories",
            Self::History => "history",
            Self::Merge => "merge",
            Self::Keys => "keys",
        }
    }

    /// The screen whose page name is `name`.
    pub(crate) fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|screen| screen.name() == name)
    }

    /// The title of the screen, in the language of the session.
    pub(crate) fn title(self) -> String {
        match self {
            Self::Home => tr!("gui-screen-home"),
            Self::Updates => tr!("gui-screen-updates"),
            Self::Search => tr!("gui-screen-search"),
            Self::Installed => tr!("gui-screen-installed"),
            Self::Groups => tr!("gui-screen-groups"),
            Self::Repositories => tr!("gui-screen-repositories"),
            Self::History => tr!("gui-screen-history"),
            Self::Merge => tr!("gui-screen-merge"),
            Self::Keys => tr!("gui-screen-keys"),
        }
    }

    /// The name of the screen's symbolic icon, in the Adwaita icon theme.
    pub(crate) const fn icon(self) -> &'static str {
        match self {
            Self::Home => "go-home-symbolic",
            Self::Updates => "software-update-available-symbolic",
            Self::Search => "system-search-symbolic",
            Self::Installed => "package-x-generic-symbolic",
            Self::Groups => "view-grid-symbolic",
            Self::Repositories => "network-server-symbolic",
            Self::History => "document-open-recent-symbolic",
            Self::Merge => "document-edit-symbolic",
            Self::Keys => "channel-secure-symbolic",
        }
    }

    /// The section of the sidebar that holds the screen.
    pub(crate) const fn section(self) -> Section {
        match self {
            Self::Home | Self::Updates | Self::Search | Self::Installed | Self::Groups => {
                Section::Packages
            }
            Self::Repositories | Self::History | Self::Merge | Self::Keys => Section::System,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_index_names_the_screen_at_that_position() {
        assert_eq!(Screen::at(0), Some(Screen::Home));
        assert_eq!(Screen::at(1), Some(Screen::Updates));
        assert_eq!(Screen::at(4), Some(Screen::Groups));
        assert_eq!(Screen::at(8), Some(Screen::Keys));
        assert_eq!(Screen::at(9), None);
        assert_eq!(Screen::at(-1), None);
    }

    #[test]
    fn the_sections_follow_each_other_without_a_gap() {
        let sections: Vec<Section> = Screen::ALL.iter().map(|screen| screen.section()).collect();
        let changes = sections.windows(2).filter(|pair| pair.first() != pair.last()).count();
        assert_eq!(changes, 1);
        assert_eq!(sections.first(), Some(&Section::Packages));
    }

    #[test]
    fn each_screen_has_its_own_page_name() {
        let mut names: Vec<&str> = Screen::ALL.iter().map(|screen| screen.name()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), Screen::ALL.len());
    }
}
