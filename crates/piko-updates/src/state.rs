//! When the icon shows, and when the program may exit. Nothing here does any I/O.

use crate::found::Found;

/// What the program knows, from which it decides whether to show the icon.
#[derive(Debug, Default)]
pub(crate) struct State {
    /// The last comparison.
    pub(crate) found: Found,
    /// A check runs.
    pub(crate) checking: bool,
    /// A check ended in this process. Reading a property starts the program too, and must not
    /// make an icon appear.
    checked: bool,
    /// The user hid the icon until the next check.
    hidden: bool,
    /// A panel takes icons: `org.kde.StatusNotifierWatcher` has an owner.
    pub(crate) watcher: bool,
}

impl State {
    /// What the program knows when it starts.
    pub(crate) fn new(found: Found, watcher: bool) -> Self {
        Self { found, watcher, ..Self::default() }
    }

    /// A check ended, and the next comparison shows its result.
    pub(crate) fn check_ended(&mut self) {
        self.checking = false;
        self.checked = true;
        self.hidden = false;
    }

    /// The user hid the icon.
    pub(crate) fn hide(&mut self) {
        self.hidden = true;
    }

    /// Whether the icon shows.
    pub(crate) fn shows_icon(&self) -> bool {
        self.checked && !self.hidden && self.watcher && !self.found.updates.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_updates() -> State {
        let update = ("vim".to_owned(), "1.0-1".to_owned(), "2.0-1".to_owned());
        State::new(Found { updates: vec![update], checked_at: 1 }, true)
    }

    #[test]
    fn a_client_that_reads_a_property_makes_no_icon_appear() {
        let mut state = with_updates();
        assert!(!state.shows_icon());
        state.check_ended();
        assert!(state.shows_icon());
    }

    #[test]
    fn an_up_to_date_system_and_a_session_with_no_panel_have_no_icon() {
        let mut state = with_updates();
        state.check_ended();
        state.watcher = false;
        assert!(!state.shows_icon());
        state.watcher = true;
        state.found = Found::default();
        assert!(!state.shows_icon());
    }

    #[test]
    fn a_hidden_icon_comes_back_at_the_next_check() {
        let mut state = with_updates();
        state.check_ended();
        state.hide();
        assert!(!state.shows_icon());
        state.checking = true;
        assert!(!state.shows_icon());
        state.check_ended();
        assert!(state.shows_icon());
    }
}
