//! The packages the user marked, which one transaction installs or removes together.
//!
//! Every screen shares one selection: a row of a package list marks its package, and so do the
//! buttons of the details. The selection holds packages to install or packages to remove, never
//! both. The service runs an install and a removal as two kinds of transaction, so a mark of the
//! other kind is refused, and the window offers to replace the selection with it.
//!
//! The selection lives on the main thread, as the widgets that show it do. A change is sent at
//! once to each listener, which sets its widgets from [`marked`].

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, VecDeque};

use crate::transaction::client::Request;

/// What a transaction does to a marked package.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Kind {
    /// Install it from the repositories.
    Install,
    /// Remove it.
    Remove,
}

impl Kind {
    /// The kind of mark a package gets: a removal when it is installed, an install otherwise.
    pub(crate) const fn of(installed: bool) -> Self {
        if installed { Self::Remove } else { Self::Install }
    }
}

/// What a change to the selection did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Event {
    /// The marked packages changed.
    Changed,
    /// A mark was refused: the selection holds marks of the other kind.
    Refused {
        /// The packages the mark was for.
        names: Vec<String>,
        /// The kind of the refused mark.
        kind: Kind,
    },
    /// A mark was refused: the selection holds as many packages as one call to the service
    /// names.
    Full,
}

/// The marked packages, all of one kind.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Selection {
    /// The kind of every mark. It means nothing while `names` is empty.
    kind: Option<Kind>,
    /// The names of the marked packages, in name order.
    names: BTreeSet<String>,
}

impl Selection {
    /// The kind of the mark of `name`, if it is marked.
    pub(crate) fn marked(&self, name: &str) -> Option<Kind> {
        if self.names.contains(name) { self.kind } else { None }
    }

    /// The kind of every mark, or `None` when nothing is marked.
    pub(crate) fn kind(&self) -> Option<Kind> {
        if self.names.is_empty() { None } else { self.kind }
    }

    /// The names of the marked packages, in name order.
    pub(crate) fn names(&self) -> impl Iterator<Item = &str> {
        self.names.iter().map(String::as_str)
    }

    pub(crate) fn len(&self) -> usize {
        self.names.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// Marks `name` with `kind`, or removes its mark if it has one.
    fn toggle(&mut self, name: &str, kind: Kind) -> Event {
        if self.names.remove(name) {
            return Event::Changed;
        }
        self.mark_all(&[name.to_owned()], kind).unwrap_or(Event::Changed)
    }

    /// Marks each of `names` with `kind`, all of them or none. A name that is marked already
    /// keeps its mark. `None` when every name is marked already, and nothing changes.
    fn mark_all(&mut self, names: &[String], kind: Kind) -> Option<Event> {
        let new: Vec<&String> = names.iter().filter(|name| !self.names.contains(*name)).collect();
        if new.is_empty() {
            return None;
        }
        if self.kind().is_some_and(|current| current != kind) {
            return Some(Event::Refused { names: names.to_vec(), kind });
        }
        if self.names.len().saturating_add(new.len()) > piko_dbus::MAX_TARGETS {
            return Some(Event::Full);
        }
        self.kind = Some(kind);
        self.names.extend(new.into_iter().cloned());
        Some(Event::Changed)
    }

    /// Marks `names` with `kind`, and nothing else.
    fn replace(&mut self, names: &[String], kind: Kind) {
        self.names.clear();
        self.kind = Some(kind);
        self.names.extend(names.iter().take(piko_dbus::MAX_TARGETS).cloned());
    }

    /// Removes the mark of `name`. Whether it had one.
    fn unmark(&mut self, name: &str) -> bool {
        self.names.remove(name)
    }

    /// Removes the mark of each of `names`. Whether one of them had a mark.
    fn unmark_all(&mut self, names: &[String]) -> bool {
        let count = self.names.len();
        for name in names {
            self.names.remove(name);
        }
        self.names.len() != count
    }

    /// Removes the marks that have nothing left to do: a package to install that `installed`
    /// holds and `before` did not, and a package to remove that `installed` does not hold. A
    /// package to install that was installed before is marked to be reinstalled. Whether a mark
    /// was removed.
    fn prune(&mut self, before: impl Fn(&str) -> bool, installed: impl Fn(&str) -> bool) -> bool {
        let count = self.names.len();
        match self.kind {
            Some(Kind::Install) => self.names.retain(|name| before(name) || !installed(name)),
            Some(Kind::Remove) => self.names.retain(|name| installed(name)),
            None => {}
        }
        self.names.len() != count
    }

    /// The transaction that applies the selection, or `None` when nothing is marked.
    pub(crate) fn request(&self) -> Option<Request> {
        let names: Vec<String> = self.names.iter().cloned().collect();
        match self.kind()? {
            Kind::Install => Some(Request::Install(names)),
            Kind::Remove => Some(Request::Remove(names)),
        }
    }
}

/// A function told of each change. It returns whether it still listens: one that returns
/// `false` is dropped.
type Listener = Box<dyn Fn(&Event) -> bool>;

thread_local! {
    static SELECTION: RefCell<Selection> = RefCell::default();
    static LISTENERS: RefCell<Vec<Listener>> = RefCell::default();
    /// The changes that wait for the listeners, oldest first.
    static PENDING: RefCell<VecDeque<Event>> = RefCell::default();
    /// Whether [`send`] tells the listeners of a change now.
    static SENDING: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn marked(name: &str) -> Option<Kind> {
    SELECTION.with_borrow(|selection| selection.marked(name))
}

/// A copy of the selection.
pub(crate) fn current() -> Selection {
    SELECTION.with_borrow(Clone::clone)
}

/// Calls `listener` at each change, until it returns `false`.
pub(crate) fn listen(listener: impl Fn(&Event) -> bool + 'static) {
    LISTENERS.with_borrow_mut(|listeners| listeners.push(Box::new(listener)));
}

pub(crate) fn toggle(name: &str, kind: Kind) {
    let event = SELECTION.with_borrow_mut(|selection| selection.toggle(name, kind));
    send(&event);
}

/// Marks each of `names` with `kind`, all of them or none: the marks of a group or of a range.
pub(crate) fn mark_all(names: &[String], kind: Kind) {
    if let Some(event) = SELECTION.with_borrow_mut(|selection| selection.mark_all(names, kind)) {
        send(&event);
    }
}

/// Marks `names` with `kind`, and removes every other mark.
pub(crate) fn replace(names: &[String], kind: Kind) {
    SELECTION.with_borrow_mut(|selection| selection.replace(names, kind));
    send(&Event::Changed);
}

pub(crate) fn unmark(name: &str) {
    if SELECTION.with_borrow_mut(|selection| selection.unmark(name)) {
        send(&Event::Changed);
    }
}

/// Removes the mark of each of `names`, as one change.
pub(crate) fn unmark_all(names: &[String]) {
    if SELECTION.with_borrow_mut(|selection| selection.unmark_all(names)) {
        send(&Event::Changed);
    }
}

pub(crate) fn clear() {
    let had = SELECTION.with_borrow_mut(|selection| !std::mem::take(selection).is_empty());
    if had {
        send(&Event::Changed);
    }
}

/// Removes the marks that have nothing left to do, once the system is read again. `before` says
/// whether a package was installed at the read before, and `installed` whether it is now.
pub(crate) fn prune(before: impl Fn(&str) -> bool, installed: impl Fn(&str) -> bool) {
    if SELECTION.with_borrow_mut(|selection| selection.prune(before, installed)) {
        send(&Event::Changed);
    }
}

/// Tells each listener of `event`.
///
/// No borrow is held while a listener runs: a listener reads the selection, and the widgets it
/// sets can change it again. A change made while the listeners hear another one waits until each
/// of them has heard that one, and then goes to each of them in turn.
fn send(event: &Event) {
    PENDING.with_borrow_mut(|pending| pending.push_back(event.clone()));
    if SENDING.replace(true) {
        return;
    }
    while let Some(event) = PENDING.with_borrow_mut(VecDeque::pop_front) {
        let mut listeners = LISTENERS.take();
        listeners.retain(|listener| listener(&event));
        LISTENERS.with_borrow_mut(|added| {
            // A listener may have added another one while it ran.
            listeners.append(added);
            *added = listeners;
        });
    }
    SENDING.set(false);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(selection: &Selection) -> Vec<&str> {
        selection.names().collect()
    }

    #[test]
    fn a_second_toggle_removes_the_mark() {
        let mut selection = Selection::default();
        assert_eq!(selection.toggle("bash", Kind::Install), Event::Changed);
        assert_eq!(selection.marked("bash"), Some(Kind::Install));
        assert_eq!(selection.toggle("bash", Kind::Install), Event::Changed);
        assert_eq!(selection.marked("bash"), None);
        assert_eq!(selection.kind(), None);
    }

    #[test]
    fn a_selection_never_mixes_installs_and_removals() {
        let mut selection = Selection::default();
        selection.toggle("zsh", Kind::Install);
        assert_eq!(
            selection.toggle("vim", Kind::Remove),
            Event::Refused { names: vec!["vim".to_owned()], kind: Kind::Remove }
        );
        assert_eq!(names(&selection), ["zsh"]);
        assert_eq!(selection.request(), Some(Request::Install(vec!["zsh".to_owned()])));

        // Once the last mark is gone, the other kind is accepted.
        selection.toggle("zsh", Kind::Install);
        assert_eq!(selection.toggle("vim", Kind::Remove), Event::Changed);
        assert_eq!(selection.request(), Some(Request::Remove(vec!["vim".to_owned()])));
    }

    #[test]
    fn replacing_keeps_only_the_new_mark() {
        let mut selection = Selection::default();
        selection.toggle("zsh", Kind::Install);
        selection.toggle("fish", Kind::Install);
        selection.replace(&["vim".to_owned()], Kind::Remove);
        assert_eq!(names(&selection), ["vim"]);
        assert_eq!(selection.kind(), Some(Kind::Remove));
    }

    #[test]
    fn the_selection_names_at_most_what_one_call_to_the_service_takes() {
        let mut selection = Selection::default();
        for index in 0..piko_dbus::MAX_TARGETS {
            assert_eq!(selection.toggle(&format!("p{index}"), Kind::Install), Event::Changed);
        }
        assert_eq!(selection.toggle("one-more", Kind::Install), Event::Full);
        assert_eq!(selection.len(), piko_dbus::MAX_TARGETS);
        // A mark can still be removed.
        assert_eq!(selection.toggle("p0", Kind::Install), Event::Changed);
    }

    /// The marks of a group are added together or not at all, and a second click adds
    /// nothing.
    #[test]
    fn a_group_is_marked_whole_or_not_at_all() {
        let group = ["bash", "zsh"].map(str::to_owned);
        let mut selection = Selection::default();
        selection.toggle("zsh", Kind::Install);
        assert_eq!(selection.mark_all(&group, Kind::Install), Some(Event::Changed));
        assert_eq!(names(&selection), ["bash", "zsh"]);
        assert_eq!(selection.mark_all(&group, Kind::Install), None);

        assert_eq!(
            selection.mark_all(&["vim".to_owned()], Kind::Remove),
            Some(Event::Refused { names: vec!["vim".to_owned()], kind: Kind::Remove })
        );
        let many: Vec<String> =
            (0..piko_dbus::MAX_TARGETS).map(|index| format!("p{index}")).collect();
        assert_eq!(selection.mark_all(&many, Kind::Install), Some(Event::Full));
        assert_eq!(names(&selection), ["bash", "zsh"]);
    }

    #[test]
    fn unmarking_a_range_keeps_the_other_marks() {
        let mut selection = Selection::default();
        for name in ["bash", "fish", "zsh"] {
            selection.toggle(name, Kind::Install);
        }
        let range = ["bash", "nano", "zsh"].map(str::to_owned);
        assert!(selection.unmark_all(&range));
        assert_eq!(names(&selection), ["fish"]);
        assert!(!selection.unmark_all(&range));
    }

    #[test]
    fn a_transaction_that_did_its_work_leaves_no_mark() {
        let mut install = Selection::default();
        install.toggle("zsh", Kind::Install);
        install.toggle("fish", Kind::Install);
        // zsh is installed now, and fish is not: the transaction stopped before it.
        assert!(install.prune(|_| false, |name| name == "zsh"));
        assert_eq!(names(&install), ["fish"]);

        let mut remove = Selection::default();
        remove.toggle("vim", Kind::Remove);
        remove.toggle("nano", Kind::Remove);
        assert!(remove.prune(|_| true, |name| name == "nano"));
        assert_eq!(names(&remove), ["nano"]);
        assert!(!remove.prune(|_| true, |name| name == "nano"));
    }

    /// The system is read again whenever another tool changes it. The databases do not tell a
    /// reinstall that is done from one that is not.
    #[test]
    fn a_package_marked_to_be_reinstalled_stays_marked_when_the_system_is_read_again() {
        let mut selection = Selection::default();
        selection.toggle("nano", Kind::Install);
        assert!(!selection.prune(|_| true, |_| true));
        assert_eq!(names(&selection), ["nano"]);
    }

    #[test]
    fn the_request_names_the_packages_in_name_order() {
        let mut selection = Selection::default();
        for name in ["zsh", "bash", "fish"] {
            selection.toggle(name, Kind::Install);
        }
        let expected = ["bash", "fish", "zsh"].map(str::to_owned).to_vec();
        assert_eq!(selection.request(), Some(Request::Install(expected)));
        assert_eq!(Selection::default().request(), None);
    }

    #[test]
    fn each_listener_hears_a_change_until_it_stops_listening() {
        use std::rc::Rc;

        let heard = Rc::new(RefCell::new(Vec::new()));
        let kept = Rc::clone(&heard);
        listen(move |event| {
            kept.borrow_mut().push(event.clone());
            // A listener reads the selection while it runs.
            marked("bash").is_some()
        });
        toggle("bash", Kind::Install);
        toggle("vim", Kind::Remove);
        clear();
        // The listener stopped once nothing was marked.
        toggle("bash", Kind::Install);
        assert_eq!(
            *heard.borrow(),
            [
                Event::Changed,
                Event::Refused { names: vec!["vim".to_owned()], kind: Kind::Remove },
                Event::Changed,
            ]
        );
        clear();
    }

    /// A change a listener makes while it hears another one reaches every listener too, after
    /// the change it heard.
    #[test]
    fn a_change_made_by_a_listener_reaches_every_listener() {
        use std::rc::Rc;

        listen(|event| {
            if *event == Event::Changed && marked("bash").is_some() {
                toggle("zsh", Kind::Install);
            }
            false
        });
        let heard = Rc::new(RefCell::new(Vec::new()));
        let kept = Rc::clone(&heard);
        listen(move |_| {
            kept.borrow_mut().push(current().names().map(str::to_owned).collect::<Vec<_>>());
            true
        });
        toggle("bash", Kind::Install);
        let both = vec!["bash".to_owned(), "zsh".to_owned()];
        assert_eq!(*heard.borrow(), [both.clone(), both]);
        clear();
    }
}
