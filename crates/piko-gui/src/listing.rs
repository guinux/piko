//! When a screen asks the service for the list it shows.
//!
//! polkit can ask for a password before the service lists the keys or the pending files. So a
//! screen asks for its list when it shows, and a list that failed is asked for again the next time
//! it shows. A change of the system makes the list old: a screen that shows then asks quietly,
//! which gives nothing when a password is needed, and any other one waits until it shows.

/// The lists a screen asked for, by number, and whether the one it has is old.
#[derive(Debug)]
pub(crate) struct Listing {
    /// The number of the last request. An answer to an older one is dropped.
    last: u64,
    /// Whether the screen has no list, or one from before a change of the system.
    stale: bool,
    /// Whether the last request can show a password dialog, and waits for its answer. A quiet
    /// one never takes its place: the dialog would show twice.
    asking: bool,
}

impl Default for Listing {
    fn default() -> Self {
        Self { last: 0, stale: true, asking: false }
    }
}

impl Listing {
    /// The number of a list to ask for now.
    pub(crate) const fn ask(&mut self) -> u64 {
        self.last = self.last.wrapping_add(1);
        self.stale = false;
        self.asking = true;
        self.last
    }

    /// The screen shows: the number of the list to ask for, when the one it has is old.
    pub(crate) fn shown(&mut self) -> Option<u64> {
        (self.stale && !self.asking).then(|| self.ask())
    }

    /// The system changed: the number of a quiet request. `None` while a list is asked for:
    /// [`answered`](Self::answered) gives the number once it comes.
    pub(crate) fn changed(&mut self) -> Option<u64> {
        self.stale = true;
        if self.asking {
            return None;
        }
        self.last = self.last.wrapping_add(1);
        Some(self.last)
    }

    pub(crate) const fn is_last(&self, number: u64) -> bool {
        self.last == number
    }

    /// Takes in the answer to the last request: whether it is a list. The number of a quiet
    /// request, when the system changed while the list was asked for.
    pub(crate) fn answered(&mut self, listed: bool) -> Option<u64> {
        let changed = std::mem::take(&mut self.asking) && self.stale;
        self.stale = !listed;
        if changed && listed { self.changed() } else { None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_that_failed_is_asked_for_again_when_the_screen_shows() {
        let mut listing = Listing::default();
        assert_eq!(listing.shown(), Some(1));
        // The user leaves the screen and comes back while the password dialog shows.
        assert_eq!(listing.shown(), None);
        assert_eq!(listing.answered(false), None);
        assert_eq!(listing.shown(), Some(2));
        assert_eq!(listing.answered(true), None);
        assert_eq!(listing.shown(), None);
    }

    #[test]
    fn a_change_of_the_system_never_drops_the_list_the_user_waits_for() {
        let mut listing = Listing::default();
        let asked = listing.ask();
        assert_eq!(listing.changed(), None);
        assert!(listing.is_last(asked));
        // The list came from before the change: a quiet one follows.
        let quiet = listing.answered(true);
        assert_eq!(quiet, Some(2));
        assert_eq!(listing.answered(true), None);
        assert_eq!(listing.shown(), None);
    }

    /// A quiet request that needs a password has no answer, and the next show asks for the list.
    #[test]
    fn a_change_of_the_system_makes_the_list_old_until_a_quiet_one_comes() {
        let mut listing = Listing::default();
        listing.ask();
        listing.answered(true);
        assert_eq!(listing.changed(), Some(2));
        assert_eq!(listing.shown(), Some(3));
        assert!(!listing.is_last(2));
    }
}
