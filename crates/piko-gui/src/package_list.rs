//! A long list of packages, with a text filter and an install reason filter.
//!
//! The list is a `gtk::ListView`: it builds a widget for each visible row only, so a repository
//! of fifteen thousand packages scrolls as fast as a list of ten.
//!
//! Each row has a check box that marks its package in the selection of the window
//! (`crate::selection`), and Space marks the selected row. The mark is separate from the
//! selected row, which is the package the details show.
//!
//! Shift with a click on a check box, or with Space, gives the state of the last box the user
//! changed (the [`Anchor`]) to every row between the two. The range holds the rows the filters
//! keep, so a hidden package never gets a mark.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::rc::Rc;

use relm4::gtk;
use relm4::gtk::prelude::*;
use relm4::typed_view::list::{RelmListItem, TypedListView};

use crate::i18n::tr;
use crate::selection::{self, Kind};
use crate::states::States;

/// The most characters a row keeps for its name. A larger value makes the row of a long name
/// wider than a collapsed window.
const NAME_CHARS: i32 = 12;

/// Which package a row shows, so the details can be read again.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PackageKey {
    /// An installed package, by name.
    Installed(String),
    /// A repository package: the index of its repository in `System::repositories`, and its
    /// name.
    Repository(usize, String),
}

impl PackageKey {
    /// The name of the package.
    pub(crate) fn name(&self) -> &str {
        match self {
            Self::Installed(name) | Self::Repository(_, name) => name,
        }
    }
}

/// A short colored label at the end of a row. Its style is one of the `.badge` classes of the
/// style sheet: `success`, `accent`, `neutral`, `warning` or `purple`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Badge {
    pub(crate) text: String,
    pub(crate) style: &'static str,
}

/// The text of a row. Every value that a package chose is escaped already.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PackageRow {
    /// The position of the row in the order its screen chose.
    pub(crate) order: usize,
    pub(crate) key: PackageKey,
    pub(crate) name: String,
    /// The version, or the change of version.
    pub(crate) version: String,
    pub(crate) description: String,
    /// The text at the end of the row: a size, or a repository.
    pub(crate) detail: String,
    /// A short label at the end of the row, as "Installed".
    pub(crate) badge: Option<Badge>,
    /// Whether the package was installed explicitly. `None` when the screen does not say.
    pub(crate) explicit: Option<bool>,
    /// Whether the package is an orphan: installed as a dependency, and required by nothing,
    /// not even optionally.
    pub(crate) orphan: bool,
    /// Whether the package is foreign: installed, and in no configured repository.
    pub(crate) foreign: bool,
    pub(crate) installed: bool,
    /// The index in `System::repositories` of the repository the row is filed under, if any.
    pub(crate) repository: Option<usize>,
    /// Why an install that names the package would install nothing (`Installable::held`), so
    /// its check box is disabled. `None` for a package that can be installed, and for an
    /// installed one, which can always be removed.
    pub(crate) held: Option<String>,
}

impl PackageRow {
    /// Whether the package cannot be marked: it is not installed, and [`PackageRow::held`] is
    /// set.
    const fn is_held(&self) -> bool {
        !self.installed && self.held.is_some()
    }
}

impl Ord for PackageRow {
    fn cmp(&self, other: &Self) -> Ordering {
        self.order.cmp(&other.order).then_with(|| self.name.cmp(&other.name))
    }
}

impl PartialOrd for PackageRow {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// A row in the list, with the text the text filter reads. The text is put in lowercase once,
/// when the rows are set, rather than at each key the user types in the search entry.
#[derive(Debug)]
struct Listed {
    row: PackageRow,
    /// [`PackageRow::name`], in lowercase.
    name: String,
    /// [`PackageRow::description`], in lowercase.
    description: String,
}

impl Listed {
    fn new(row: PackageRow) -> Self {
        let name = row.name.to_lowercase();
        let description = row.description.to_lowercase();
        Self { row, name, description }
    }
}

impl Ord for Listed {
    fn cmp(&self, other: &Self) -> Ordering {
        self.row.cmp(&other.row)
    }
}

impl PartialOrd for Listed {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Listed {
    fn eq(&self, other: &Self) -> bool {
        self.row == other.row
    }
}

impl Eq for Listed {}

impl RelmListItem for Listed {
    type Root = gtk::Box;
    type Widgets = RowWidgets;

    fn setup(item: &gtk::ListItem) -> (gtk::Box, RowWidgets) {
        PackageRow::setup(item)
    }

    fn bind(&mut self, widgets: &mut RowWidgets, root: &mut gtk::Box) {
        self.row.bind(widgets, root);
    }
}

/// The package a row widget shows. `None` until the widget is bound to a row.
type Bound = Rc<RefCell<Option<Shown>>>;

/// The package a row widget shows, as its check box reads it.
#[derive(Clone, Debug)]
struct Shown {
    name: String,
    /// The kind of mark it gets.
    kind: Kind,
    /// Whether it cannot be marked: [`PackageRow::held`] is set.
    held: bool,
}

/// The widgets of a row, set again each time the row shows another package.
#[derive(Debug)]
pub(crate) struct RowWidgets {
    /// The check box that marks the package in the selection.
    mark: gtk::CheckButton,
    /// The package the widgets show, which the check box and the selection read.
    bound: Bound,
    name: gtk::Label,
    version: gtk::Label,
    badge: gtk::Label,
    description: gtk::Label,
    detail: gtk::Label,
}

impl RelmListItem for PackageRow {
    type Root = gtk::Box;
    type Widgets = RowWidgets;

    fn setup(_item: &gtk::ListItem) -> (gtk::Box, RowWidgets) {
        let root = gtk::Box::builder().spacing(16).css_classes(["package-row"]).build();
        // Space marks the selected row, so the check box takes no focus of its own: Tab moves
        // between the rows, not between their boxes.
        let mark = gtk::CheckButton::builder().valign(gtk::Align::Center).focusable(false).build();
        let bound = Bound::default();
        let shown = Rc::clone(&bound);
        mark.connect_toggled(move |mark| {
            let Some(Shown { name, kind, .. }) = shown.borrow().clone() else { return };
            if mark.is_active() != selection::marked(&name).is_some() {
                // A refused mark comes back as an event too, and unchecks the box.
                selection::toggle(&name, kind);
            }
        });
        let (weak_mark, weak_root) = (mark.downgrade(), root.downgrade());
        let shown = Rc::clone(&bound);
        selection::listen(move |_| {
            let (Some(mark), Some(root)) = (weak_mark.upgrade(), weak_root.upgrade()) else {
                return false;
            };
            show_mark(&mark, &root, shown.borrow().as_ref());
            true
        });
        let text = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .hexpand(true)
            .build();
        let heading = gtk::Box::builder().spacing(10).build();
        let name = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["heading"])
            .build();
        let version = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["monospace", "dim-label", "caption"])
            .build();
        let badge = gtk::Label::builder().valign(gtk::Align::Center).build();
        heading.append(&name);
        heading.append(&version);
        let description = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["dim-label"])
            .build();
        text.append(&heading);
        text.append(&description);
        // The detail has the same width in every row, so the badges before it end on one line.
        let detail = gtk::Label::builder()
            .xalign(1.0)
            .width_chars(11)
            .css_classes(["dim-label", "numeric"])
            .build();
        root.append(&mark);
        root.append(&text);
        root.append(&badge);
        root.append(&detail);
        (root, RowWidgets { mark, bound, name, version, badge, description, detail })
    }

    fn bind(&mut self, widgets: &mut RowWidgets, root: &mut gtk::Box) {
        let name = self.key.name().to_owned();
        let kind = Kind::of(self.installed);
        let held = self.held.as_ref().filter(|_| kind == Kind::Install);
        let label = match kind {
            Kind::Install => tr!("gui-selection-mark-install", name = name.as_str()),
            Kind::Remove => tr!("gui-selection-mark-remove", name = name.as_str()),
        };
        widgets.mark.update_property(&[gtk::accessible::Property::Label(&label)]);
        // A held package says why its box is disabled; a screen reader reads the tooltip as the
        // description.
        widgets.mark.set_tooltip_text(Some(held.unwrap_or(&label)));
        *widgets.bound.borrow_mut() = Some(Shown { name, kind, held: held.is_some() });
        show_mark(&widgets.mark, root, widgets.bound.borrow().as_ref());
        widgets.name.set_label(&self.name);
        widgets.name.set_width_chars(name_chars(&self.name));
        widgets.version.set_label(&self.version);
        match &self.badge {
            Some(badge) => {
                widgets.badge.set_label(&badge.text);
                widgets.badge.set_css_classes(&["badge", badge.style]);
                widgets.badge.set_visible(true);
            }
            None => widgets.badge.set_visible(false),
        }
        widgets.description.set_label(&self.description);
        widgets.detail.set_label(&self.detail);
    }
}

/// The narrowest the name of a row gets, in characters, before the version beside it has its
/// whole width. A short name asks for less than its length, so its version stays next to it.
fn name_chars(name: &str) -> i32 {
    let chars = name.chars().count().saturating_mul(4) / 5;
    i32::try_from(chars).map_or(NAME_CHARS, |chars| chars.min(NAME_CHARS))
}

/// Which install reason the list keeps.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Reason {
    /// Every row.
    #[default]
    All,
    /// The packages installed explicitly.
    Explicit,
    /// The orphans: installed as a dependency, and required by nothing, not even optionally.
    Orphan,
    /// The foreign packages: in no configured repository.
    Foreign,
}

impl Reason {
    /// Whether a row of this kind is `row`.
    pub(crate) const fn keeps(self, row: &PackageRow) -> bool {
        match self {
            Self::All => true,
            Self::Explicit => matches!(row.explicit, Some(true)),
            Self::Orphan => row.orphan,
            Self::Foreign => row.foreign,
        }
    }
}

/// Sets the check box and the style of a row from the selection: `bound` is the package the
/// row shows. The box of a held package is disabled, unless it is marked: a mark can always be
/// removed.
fn show_mark(mark: &gtk::CheckButton, root: &gtk::Box, bound: Option<&Shown>) {
    let marked = bound.and_then(|shown| selection::marked(&shown.name));
    mark.set_active(marked.is_some());
    mark.set_sensitive(marked.is_some() || bound.is_none_or(|shown| !shown.held));
    for (class, kind) in [("to-install", Kind::Install), ("to-remove", Kind::Remove)] {
        if marked == Some(kind) {
            root.add_css_class(class);
        } else {
            root.remove_css_class(class);
        }
    }
}

/// What the list keeps.
#[derive(Debug, Default)]
struct RowFilter {
    /// The text a row's name or description holds, in lower case. Empty keeps every row.
    text: String,
    /// The install reason a row has.
    reason: Reason,
    /// The repository a row is filed under. `None` keeps every row.
    repository: Option<usize>,
    /// Whether only the installed packages stay.
    installed_only: bool,
}

impl RowFilter {
    fn keeps(&self, listed: &Listed) -> bool {
        let row = &listed.row;
        self.reason.keeps(row)
            && self.repository.is_none_or(|wanted| row.repository == Some(wanted))
            && (!self.installed_only || row.installed)
            && (self.text.is_empty()
                || listed.name.contains(&self.text)
                || listed.description.contains(&self.text))
    }
}

/// A list of packages in a scrolled window.
#[derive(Debug)]
pub(crate) struct PackageList {
    list: TypedListView<Listed, gtk::SingleSelection>,
    /// What the list keeps, shared with the filter of the list.
    filter: Rc<RefCell<RowFilter>>,
    scrolled: gtk::ScrolledWindow,
}

impl PackageList {
    /// An empty list. `open` receives the package of each row the user selects, or of each row
    /// the user clicks once [`PackageList::open_on_activate`] says so.
    pub(crate) fn new(open: impl Fn(PackageKey) + 'static) -> Self {
        let mut list = TypedListView::<Listed, gtk::SingleSelection>::new();
        list.selection_model.set_autoselect(false);
        list.selection_model.set_can_unselect(true);
        let filter = Rc::new(RefCell::new(RowFilter::default()));
        let shared = Rc::clone(&filter);
        list.add_filter(move |row| shared.borrow().keeps(row));
        list.view.add_css_class("package-list");
        round_the_ends(&list);
        let open = Rc::new(open);
        let activated = Rc::clone(&open);
        let model = list.selection_model.clone();
        list.view.connect_activate(move |view, position| {
            if !view.is_single_click_activate() {
                // Enter on a row that has the focus and not the selection, as the row of
                // details just closed.
                model.set_selected(position);
            } else if let Some(key) = key_at(&model, position) {
                activated(key);
            }
        });
        let view = list.view.clone();
        list.selection_model.connect_selected_notify(move |selection| {
            let position = selection.selected();
            if !view.is_single_click_activate()
                && position != gtk::INVALID_LIST_POSITION
                && let Some(key) = key_at(selection, position)
            {
                open(key);
            }
        });
        let anchor = SharedAnchor::default();
        mark_with_clicks(&list, &anchor);
        mark_with_space(&list, anchor);
        // The rows draw the card themselves, so its border scrolls with them.
        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&list.view)
            .build();
        Self { list, filter, scrolled }
    }

    /// The scrolled window, to put in a screen.
    pub(crate) const fn widget(&self) -> &gtk::ScrolledWindow {
        &self.scrolled
    }

    /// The list view, which takes the focus to move between the rows with the keyboard.
    pub(crate) fn view(&self) -> gtk::ListView {
        self.list.view.clone()
    }

    /// Sets what opens a row: a click on it or Enter with `true`, its selection with `false`,
    /// as at first. With `true`, GTK also selects the row under the pointer, which opens
    /// nothing.
    pub(crate) fn open_on_activate(&self) -> impl Fn(bool) + 'static {
        let view = self.view();
        move |activate| view.set_single_click_activate(activate)
    }

    /// Unselects the row whose details close, and gives the focus back to the list.
    pub(crate) fn release(&self) -> impl Fn() + 'static {
        let view = self.view();
        let model = self.list.selection_model.clone();
        move || {
            view.grab_focus();
            model.set_selected(gtk::INVALID_LIST_POSITION);
        }
    }

    pub(crate) fn set_rows(&mut self, rows: Vec<PackageRow>) {
        self.list.clear();
        self.list.extend_from_iter(rows.into_iter().map(Listed::new));
    }

    /// How many rows the filters keep.
    pub(crate) fn visible(&self) -> u32 {
        self.list.view.model().map_or(0, |model| model.n_items())
    }

    /// Shows `states`, whose content holds the list, or says that the filters keep no row.
    pub(crate) fn show_in(&self, states: &States) {
        if self.visible() == 0 {
            states.empty(&tr!("gui-search-none"), None);
        } else {
            states.content();
        }
    }

    /// Keeps the rows filed under the repository at this index, or every row for `None`.
    pub(crate) fn set_repository(&self, repository: Option<usize>) {
        self.filter.borrow_mut().repository = repository;
        self.list.notify_filter_changed(0);
    }

    /// Keeps only the installed packages, or every row.
    pub(crate) fn set_installed_only(&self, installed_only: bool) {
        self.filter.borrow_mut().installed_only = installed_only;
        self.list.notify_filter_changed(0);
    }

    /// Keeps the rows whose name or description holds `text`, in any case.
    pub(crate) fn set_text(&self, text: &str) {
        self.filter.borrow_mut().text = text.trim().to_lowercase();
        self.list.notify_filter_changed(0);
    }

    pub(crate) fn set_reason(&self, reason: Reason) {
        self.filter.borrow_mut().reason = reason;
        self.list.notify_filter_changed(0);
    }
}

/// Marks the first row of `list` with the `first` style class and the last one with `last`, so
/// the rows together draw one card with rounded ends.
///
/// A list view builds a widget for the visible rows only, so the CSS `:first-child` names the
/// first row built, not the first row of the list. The position of each row decides instead. A
/// row is marked again when its position changes, and every row when the filters change the
/// number of rows.
fn round_the_ends(list: &TypedListView<Listed, gtk::SingleSelection>) {
    let Some(factory) = list.view.factory().and_downcast::<gtk::SignalListItemFactory>() else {
        return;
    };
    let items: Rc<RefCell<Vec<gtk::glib::WeakRef<gtk::ListItem>>>> = Rc::default();
    let model = list.selection_model.clone();
    let tracked = Rc::clone(&items);
    factory.connect_setup(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
        tracked.borrow_mut().push(item.downgrade());
        let model = model.clone();
        item.connect_position_notify(move |item| mark_ends(item, model.n_items()));
    });
    let model = list.selection_model.clone();
    factory.connect_bind(move |_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            mark_ends(item, model.n_items());
        }
    });
    list.selection_model.connect_items_changed(move |model, _, _, _| {
        let count = model.n_items();
        items
            .borrow_mut()
            .retain(|item| item.upgrade().inspect(|item| mark_ends(item, count)).is_some());
    });
}

/// Sets the `first` and `last` style classes of the row `item` shows, in a list of `count`
/// rows.
fn mark_ends(item: &gtk::ListItem, count: u32) {
    let Some(child) = item.child() else { return };
    let position = item.position();
    let bound = position != gtk::INVALID_LIST_POSITION;
    for (class, set) in [
        ("first", bound && position == 0),
        ("last", bound && position.checked_add(1) == Some(count)),
    ] {
        if set {
            child.add_css_class(class);
        } else {
            child.remove_css_class(class);
        }
    }
}

/// The row whose check box the user changed last, where a range starts. It is a package and not
/// a position, because a filter moves the rows.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Anchor {
    key: PackageKey,
    /// Whether the change marked the package. The anchor counts only while this is still true
    /// of the selection: a mark that was refused, or that another widget changed, starts no
    /// range.
    marked: bool,
}

type SharedAnchor = Rc<RefCell<Option<Anchor>>>;

/// What a range does to the selection.
#[derive(Debug, Eq, PartialEq)]
enum Range {
    Mark(Vec<String>, Kind),
    Unmark(Vec<String>),
}

/// The range from `anchor` to the row at `position` of `model`, both included. `marked` gives
/// the mark of a package.
///
/// A range that marks leaves out the held packages and those that get the other kind of mark,
/// so it is never refused for mixing the two. `None` when there is no range: the anchor is
/// hidden or out of date, it is the row itself, or the range has no mark to remove.
fn range_to(
    model: &impl IsA<gtk::gio::ListModel>,
    anchor: &Anchor,
    position: u32,
    marked: impl Fn(&str) -> Option<Kind>,
) -> Option<Range> {
    let kind = marked(anchor.key.name());
    if kind.is_some() != anchor.marked {
        return None;
    }
    let start = (0..model.n_items())
        .find(|&index| with_row(model, index, |row| row.key == anchor.key) == Some(true))?;
    if start == position {
        return None;
    }
    // A search lists a package once for each repository that has it.
    let names: BTreeSet<String> = (start.min(position)..=start.max(position))
        .filter_map(|index| {
            with_row(model, index, |row| {
                let name = row.key.name();
                let taken = match kind {
                    Some(kind) => Kind::of(row.installed) == kind && !row.is_held(),
                    None => marked(name).is_some(),
                };
                taken.then(|| name.to_owned())
            })
            .flatten()
        })
        .collect();
    let names: Vec<String> = names.into_iter().collect();
    match kind {
        Some(kind) => Some(Range::Mark(names, kind)),
        None if names.is_empty() => None,
        None => Some(Range::Unmark(names)),
    }
}

/// Marks the package at `position`, or removes its mark, and makes it the anchor. A held
/// package gets no mark.
fn toggle_at(model: &gtk::SingleSelection, anchor: &SharedAnchor, position: u32) {
    let Some(row) = row_at(model, position) else { return };
    let name = row.key.name();
    if row.is_held() && selection::marked(name).is_none() {
        return;
    }
    selection::toggle(name, Kind::of(row.installed));
    let marked = selection::marked(name).is_some();
    *anchor.borrow_mut() = Some(Anchor { key: row.key, marked });
}

/// Applies the range from the anchor to `position`. With no range, changes the row alone.
fn extend_to(model: &gtk::SingleSelection, anchor: &SharedAnchor, position: u32) {
    let range = anchor
        .borrow()
        .as_ref()
        .and_then(|anchor| range_to(model, anchor, position, selection::marked));
    match range {
        Some(Range::Mark(names, kind)) => selection::mark_all(&names, kind),
        Some(Range::Unmark(names)) => selection::unmark_all(&names),
        None => toggle_at(model, anchor, position),
    }
}

/// Makes a click on a check box of `list` set the anchor, and Shift with a click apply a range.
fn mark_with_clicks(list: &TypedListView<Listed, gtk::SingleSelection>, anchor: &SharedAnchor) {
    let Some(factory) = list.view.factory().and_downcast::<gtk::SignalListItemFactory>() else {
        return;
    };
    let model = list.selection_model.clone();
    let anchor = Rc::clone(anchor);
    factory.connect_setup(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
        let Some(row) = item.child() else { return };
        let Some(mark) = row.first_child().and_downcast::<gtk::CheckButton>() else { return };
        let click = gtk::GestureClick::new();
        // On the row, not on the check box: the box toggles itself from a gesture of this same
        // phase, and a claim keeps a click from the children of a widget, not from the other
        // gestures of the widget.
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let (item, model, anchor) = (item.downgrade(), model.clone(), Rc::clone(&anchor));
        let mark = mark.downgrade();
        click.connect_pressed(move |click, _, x, y| {
            let picked = click.widget().and_then(|row| row.pick(x, y, gtk::PickFlags::DEFAULT));
            let on_mark = picked.zip(mark.upgrade()).is_some_and(|(picked, mark)| {
                picked == *mark.upcast_ref::<gtk::Widget>() || picked.is_ancestor(&mark)
            });
            if !on_mark {
                return;
            }
            let Some(position) = item.upgrade().map(|item| item.position()) else { return };
            if click.current_event_state().contains(gtk::gdk::ModifierType::SHIFT_MASK) {
                click.set_state(gtk::EventSequenceState::Claimed);
                extend_to(&model, &anchor, position);
            } else if let Some(key) = key_at(&model, position) {
                // The check box changes the mark after this handler.
                let marked = selection::marked(key.name()).is_none();
                *anchor.borrow_mut() = Some(Anchor { key, marked });
            }
        });
        row.add_controller(click);
    });
}

/// Makes Space mark the package of the selected row of `list`, or remove its mark, and Shift
/// with Space apply a range.
fn mark_with_space(list: &TypedListView<Listed, gtk::SingleSelection>, anchor: SharedAnchor) {
    let keys = gtk::EventControllerKey::new();
    // Before the row: a list item takes Space to select itself.
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let model = list.selection_model.clone();
    keys.connect_key_pressed(move |_, key, _, modifiers| {
        let shift = modifiers == gtk::gdk::ModifierType::SHIFT_MASK;
        let position = model.selected();
        if key != gtk::gdk::Key::space
            || !(shift || modifiers.is_empty())
            || position == gtk::INVALID_LIST_POSITION
        {
            return gtk::glib::Propagation::Proceed;
        }
        if shift {
            extend_to(&model, &anchor, position);
        } else {
            toggle_at(&model, &anchor, position);
        }
        gtk::glib::Propagation::Stop
    });
    list.view.add_controller(keys);
}

fn row_at(model: &impl IsA<gtk::gio::ListModel>, position: u32) -> Option<PackageRow> {
    with_row(model, position, Clone::clone)
}

/// What `read` finds in the row at `position`. `None` past the end of the list.
fn with_row<T>(
    model: &impl IsA<gtk::gio::ListModel>,
    position: u32,
    read: impl FnOnce(&PackageRow) -> T,
) -> Option<T> {
    let item = model.item(position)?.downcast::<gtk::glib::BoxedAnyObject>().ok()?;
    item.try_borrow::<Listed>().ok().map(|listed| read(&listed.row))
}

fn key_at(model: &impl IsA<gtk::gio::ListModel>, position: u32) -> Option<PackageKey> {
    row_at(model, position).map(|row| row.key)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str, description: &str, explicit: Option<bool>) -> Listed {
        Listed::new(PackageRow {
            order: 0,
            key: PackageKey::Installed(name.to_owned()),
            name: name.to_owned(),
            version: "1-1".to_owned(),
            description: description.to_owned(),
            detail: String::new(),
            badge: None,
            explicit,
            orphan: false,
            foreign: false,
            installed: explicit.is_some(),
            repository: None,
            held: None,
        })
    }

    #[test]
    fn the_text_filter_reads_the_name_and_the_description_in_any_case() {
        let filter = RowFilter { text: "gtk".to_owned(), ..RowFilter::default() };
        assert!(filter.keeps(&row("gtk4", "", None)));
        assert!(filter.keeps(&row("libadwaita", "Building blocks for GTK apps", None)));
        assert!(!filter.keeps(&row("bash", "The shell", None)));
    }

    #[test]
    fn the_reason_filter_leaves_out_a_package_that_is_not_installed() {
        let explicit = RowFilter { reason: Reason::Explicit, ..RowFilter::default() };
        assert!(explicit.keeps(&row("a", "", Some(true))));
        assert!(!explicit.keeps(&row("a", "", None)));
        assert!(!explicit.keeps(&row("a", "", Some(false))));
    }

    #[test]
    fn the_repository_and_installed_filters_combine() {
        let mut in_core = row("bash", "", None);
        in_core.row.repository = Some(0);
        let mut installed = row("zsh", "", Some(true));
        installed.row.repository = Some(1);
        let core = RowFilter { repository: Some(0), ..RowFilter::default() };
        assert!(core.keeps(&in_core));
        assert!(!core.keeps(&installed));
        let only = RowFilter { installed_only: true, ..RowFilter::default() };
        assert!(!only.keeps(&in_core));
        assert!(only.keeps(&installed));
    }

    #[test]
    fn rows_keep_the_order_their_screen_chose() {
        let mut first = row("zsh", "", None);
        first.row.order = 0;
        let mut second = row("bash", "", None);
        second.row.order = 1;
        assert!(first < second);
    }

    /// A list of rows: the name of each, whether it is installed, and whether it is held.
    fn rows(rows: &[(&str, bool, bool)]) -> gtk::gio::ListStore {
        let store = gtk::gio::ListStore::new::<gtk::glib::BoxedAnyObject>();
        for (name, installed, held) in rows {
            let mut listed = row(name, "", installed.then_some(true));
            listed.row.held = held.then(|| "IgnorePkg".to_owned());
            store.append(&gtk::glib::BoxedAnyObject::new(listed));
        }
        store
    }

    fn anchor(name: &str, marked: bool) -> Anchor {
        Anchor { key: PackageKey::Installed(name.to_owned()), marked }
    }

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn a_range_marks_the_rows_from_the_anchor_in_both_directions() {
        let list = rows(&["a", "b", "c", "d"].map(|name| (name, false, false)));
        let marked = |name: &str| (name == "b").then_some(Kind::Install);
        let to = |position| range_to(&list, &anchor("b", true), position, marked);
        assert_eq!(to(3), Some(Range::Mark(names(&["b", "c", "d"]), Kind::Install)));
        assert_eq!(to(0), Some(Range::Mark(names(&["a", "b"]), Kind::Install)));
        assert_eq!(to(1), None);
    }

    #[test]
    fn a_range_leaves_out_the_other_kind_and_the_held_packages() {
        let list = rows(&[
            ("a", false, false),
            ("installed", true, false),
            ("held", false, true),
            ("z", false, false),
        ]);
        let install = |name: &str| (name == "a").then_some(Kind::Install);
        assert_eq!(
            range_to(&list, &anchor("a", true), 3, install),
            Some(Range::Mark(names(&["a", "z"]), Kind::Install))
        );
        let remove = |name: &str| (name == "installed").then_some(Kind::Remove);
        assert_eq!(
            range_to(&list, &anchor("installed", true), 3, remove),
            Some(Range::Mark(names(&["installed"]), Kind::Remove))
        );
    }

    #[test]
    fn a_range_from_an_unmarked_anchor_removes_the_marks() {
        let list = rows(&["a", "b", "c", "d"].map(|name| (name, false, false)));
        let marked = |name: &str| matches!(name, "b" | "d").then_some(Kind::Install);
        let from = anchor("a", false);
        assert_eq!(range_to(&list, &from, 2, marked), Some(Range::Unmark(names(&["b"]))));
        // Nothing to remove: the click changes its own row.
        assert_eq!(range_to(&list, &from, 2, |_| None), None);
    }

    #[test]
    fn an_anchor_that_is_hidden_or_out_of_date_starts_no_range() {
        let list = rows(&["a", "b"].map(|name| (name, false, false)));
        let all = |_: &str| Some(Kind::Install);
        assert_eq!(range_to(&list, &anchor("hidden", true), 1, all), None);
        assert_eq!(range_to(&list, &anchor("a", true), 1, |_| None), None);
        assert_eq!(range_to(&list, &anchor("a", false), 1, all), None);
    }
}
