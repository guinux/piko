//! When the icon shows, and when the program may exit. Nothing here does any I/O.

use crate::found::Found;

/// What the program knows, from which it decides whether to show the icon.
#[derive(Debug, Default)]
pub(crate) struct State {
    /// The last comparison.
    pub(crate) found: Found,
    /// A check runs.
    pub(crate) checking: bool,
    /// Only clients that show the result themselves asked for the check that runs.
    quiet: bool,
    /// A check that shows its result ended in this process. Reading a property starts the program
    /// too, and must not make an icon appear.
    checked: bool,
    /// The user hid the icon until the next check.
    hidden: bool,
    /// A panel takes icons: `org.kde.StatusNotifierWatcher` has an owner.
    pub(crate) watcher: bool,
}

impl State {
    pub(crate) fn new(found: Found, watcher: bool) -> Self {
        Self { found, watcher, ..Self::default() }
    }

    /// A check is asked for. Returns whether to start one: the check that runs already answers this
    /// request too, and shows its result when one of the requests is not `quiet`.
    pub(crate) fn ask(&mut self, quiet: bool) -> bool {
        self.quiet = quiet && (self.quiet || !self.checking);
        !self.checking
    }

    /// A check ended, and the next comparison gives its result. Returns whether to tell the user.
    pub(crate) fn check_ended(&mut self) -> bool {
        self.checking = false;
        if self.quiet {
            // An icon that shows stays. With nothing to show so far, what this check finds must not
            // make one appear.
            self.checked = self.checked && !self.found.updates.is_empty();
        } else {
            self.checked = true;
            self.hidden = false;
        }
        !self.quiet
    }

    pub(crate) fn hide(&mut self) {
        self.hidden = true;
    }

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

    /// Runs a check that `requests` ask for, each quiet or not, and returns whether it tells the
    /// user.
    fn check(state: &mut State, requests: &[bool]) -> bool {
        for quiet in requests {
            state.checking |= state.ask(*quiet);
        }
        state.check_ended()
    }

    #[test]
    fn a_quiet_check_makes_no_icon_appear_and_removes_none() {
        let mut state = with_updates();
        assert!(!check(&mut state, &[true]));
        assert!(!state.shows_icon());

        // The last check that shows its result found nothing.
        let found = std::mem::take(&mut state.found);
        assert!(check(&mut state, &[false]));
        assert!(!check(&mut state, &[true]));
        state.found = found;
        assert!(!state.shows_icon());

        assert!(check(&mut state, &[false]));
        assert!(!check(&mut state, &[true]));
        assert!(state.shows_icon());
        state.hide();
        assert!(!check(&mut state, &[true]));
        assert!(!state.shows_icon());
    }

    #[test]
    fn a_check_asked_for_twice_is_quiet_only_when_both_requests_are() {
        for (requests, tells) in
            [([true, true], false), ([true, false], true), ([false, true], true)]
        {
            let mut state = with_updates();
            assert_eq!(check(&mut state, &requests), tells, "{requests:?}");
            assert_eq!(state.shows_icon(), tells, "{requests:?}");
        }
    }
}
