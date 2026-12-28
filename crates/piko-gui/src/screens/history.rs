//! The history screen: the transactions `pacman.log` and the history store of piko record,
//! newest first, grouped by day, beside the details of the selected one.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use piko_db::printable;
use piko_txn::history::{self, Action, Outcome, Query, Record};
use piko_txn::session;
use relm4::adw::prelude::*;
use relm4::{Component, ComponentParts, ComponentSender, adw, gtk};

use crate::accessible;
use crate::i18n::{self, tr};
use crate::side_pane::PinnedPane;
use crate::states::States;
use crate::system::{Loaded, Reads, System};
use crate::transaction::{self, client::Request};
use crate::widgets::{boxed_list, clear};

/// How many transactions the screen shows, newest first.
const SHOWN: usize = 200;

/// The toggle that keeps every transaction.
const ALL: &str = "all";

/// How many rows the screen adds each time the main loop is idle.
const ROWS_PER_IDLE: usize = 20;

/// The width of the list of transactions, in pixels. The user moves the handle between the
/// list and the details to change it.
const LIST_WIDTH: i32 = 420;

/// The filters above the list: the name of each toggle, and its filter.
const FILTERS: [(&str, Filter); 5] = [
    (ALL, Filter::All),
    ("install", Filter::Kind(Kind::Install)),
    ("update", Filter::Kind(Kind::Update)),
    ("removal", Filter::Kind(Kind::Removal)),
    ("incident", Filter::Incident),
];

/// What a transaction mostly did.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Kind {
    /// It installed more packages than it upgraded.
    Install,
    /// It upgraded or downgraded at least as many packages as it installed.
    Update,
    /// It only removed packages.
    Removal,
    /// It changed no package.
    Other,
}

/// Which transactions the list shows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Filter {
    /// Every one.
    All,
    /// The ones of this kind.
    Kind(Kind),
    /// The ones that did not complete.
    Incident,
}

impl Filter {
    fn keeps(self, entry: &Entry) -> bool {
        match self {
            Self::All => true,
            Self::Kind(kind) => entry.kind == kind,
            Self::Incident => entry.incident,
        }
    }
}

/// How many packages a transaction installed, upgraded, downgraded and removed.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Counts {
    /// Installed or reinstalled.
    installed: usize,
    upgraded: usize,
    downgraded: usize,
    removed: usize,
}

impl Counts {
    fn of(actions: &[Action]) -> Self {
        let count =
            |wanted: fn(&Action) -> bool| actions.iter().filter(|each| wanted(each)).count();
        Self {
            installed: count(|action| {
                matches!(action, Action::Installed { .. } | Action::Reinstalled { .. })
            }),
            upgraded: count(|action| matches!(action, Action::Upgraded { .. })),
            downgraded: count(|action| matches!(action, Action::Downgraded { .. })),
            removed: count(|action| matches!(action, Action::Removed { .. })),
        }
    }

    /// The packages that changed version.
    const fn updated(self) -> usize {
        self.upgraded.saturating_add(self.downgraded)
    }

    /// What the transaction mostly did. An upgrade that pulls in a new dependency is an
    /// update, and an install that upgrades one dependency is an install.
    const fn kind(self) -> Kind {
        if self.updated() > 0 && self.updated() >= self.installed {
            Kind::Update
        } else if self.installed > 0 {
            Kind::Install
        } else if self.removed > 0 {
            Kind::Removal
        } else {
            Kind::Other
        }
    }
}

#[derive(Debug)]
pub(crate) struct History {
    /// The transactions, newest first.
    entries: Rc<Vec<Entry>>,
    /// Whether there are older ones, which the screen does not show.
    older: bool,
    filter: Filter,
    /// The text a package name must hold, in lowercase. Empty keeps every transaction.
    text: String,
    /// The index in `entries` of the transaction whose details show.
    selected: Option<usize>,
    reading: bool,
    reads: Reads,
    /// The transaction to select once the history is read.
    reveal: Option<Key>,
    /// The number of the last build of the list. A build of an older one stops.
    generation: Rc<Cell<u64>>,
}

#[derive(Debug)]
pub(crate) enum HistoryInput {
    /// The system is read, or could not be.
    Loaded(Loaded),
    /// Show the transactions this filter keeps.
    Filter(Filter),
    /// Show the transactions that changed a package whose name holds this text.
    Search(String),
    /// Show the details of the transaction at this index.
    Select(usize),
    /// Show the details over the list, when the pane is too narrow for both.
    Open,
    /// Select this transaction: another screen asks for it. The filters are cleared.
    Reveal(Key),
}

/// What tells a transaction from the others, when the history is read again: an index moves as
/// soon as another tool runs a transaction.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Key {
    /// When it started, in seconds since the epoch.
    started: Option<i64>,
    /// What it did, in a few words.
    title: String,
}

/// The transactions, as a worker thread reads them.
#[derive(Debug)]
pub(crate) enum Read {
    /// The transactions, newest first, and whether there are older ones than those.
    Entries(Vec<Entry>, bool),
    /// The history could not be read.
    Failed(String),
}

/// The text of one transaction, written on the worker thread. The main thread only builds the
/// widgets.
#[derive(Debug)]
pub(crate) struct Entry {
    /// When it started, in seconds since the epoch.
    started: Option<i64>,
    /// The day it ran, as the heading of its group.
    day: String,
    /// The hour and the minute it started.
    time: String,
    /// What it did, in a few words.
    pub(crate) title: String,
    /// How many packages it installed, upgraded and removed.
    meta: String,
    pub(crate) kind: Kind,
    /// Whether it did not complete.
    incident: bool,
    /// How it ended, when it did not complete: the text and the style class of its badge.
    pub(crate) state: Option<(String, &'static str)>,
    /// The names of the packages it changed, in lowercase, for the search.
    names: Vec<String>,
    /// When it ran in full, and with which tool.
    pub(crate) when: String,
    /// Why it did not complete: a heading, a sentence and a style class.
    problem: Option<(String, String, &'static str)>,
    /// Each change: the name, the versions, the change and its style class.
    changes: Vec<(String, String, String, &'static str)>,
    /// The command line that asked for it.
    command: Option<String>,
    hooks: Vec<String>,
    /// The `.pacnew` and `.pacsave` files it left.
    left: Vec<String>,
    /// What the details say about undoing it.
    undo: Undo,
}

/// Whether the user can undo a transaction now.
///
/// An undo takes the newest transaction that is not undone, and never skips one
/// (`piko_txn::session::next_undo`), so one transaction alone has the button.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
enum Undo {
    /// Nothing to say: it is an undo, it is undone, or it changed no version.
    #[default]
    None,
    /// The next undo takes it.
    Next {
        /// The label of the button.
        button: String,
        /// The sentence under the button.
        note: Option<String>,
    },
    /// The next undo would take it, and cannot, for this reason.
    Refused(String),
    /// The newer transactions must be undone first.
    Later,
}

impl Entry {
    pub(crate) fn key(&self) -> Key {
        Key { started: self.started, title: self.title.clone() }
    }

    /// Why the transaction stopped before its end, as a heading, when it failed or was
    /// interrupted. A transaction the user cancelled stopped as asked.
    pub(crate) fn failure(&self) -> Option<&str> {
        self.problem
            .as_ref()
            .filter(|(_, _, style)| *style == "error")
            .map(|(title, _, _)| title.as_str())
    }
}

/// The index in the entries of each row of a list.
type Indices = Rc<RefCell<Vec<usize>>>;

/// The group of one day in the list: its day, its list, and the entry of each row.
#[derive(Debug)]
struct DayList {
    /// The heading of the day.
    day: String,
    list: gtk::ListBox,
    indices: Indices,
}

#[derive(Debug)]
pub(crate) struct HistoryWidgets {
    states: States,
    /// The list of the transactions beside the details of one.
    pane: PinnedPane,
    /// The field that filters by package name.
    entry: gtk::SearchEntry,
    /// The filter by kind.
    toggles: adw::ToggleGroup,
    /// The groups of transactions, one per day.
    days: gtk::Box,
    details: gtk::Box,
}

impl Component for History {
    type Input = HistoryInput;
    type Output = ();
    type Init = ();
    type Root = gtk::Box;
    type Widgets = HistoryWidgets;
    type CommandOutput = (u64, Read);

    fn init_root() -> Self::Root {
        gtk::Box::new(gtk::Orientation::Vertical, 0)
    }

    fn init(
        _init: Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let toggles =
            adw::ToggleGroup::builder().halign(gtk::Align::Center).can_shrink(true).build();
        for (name, filter) in FILTERS {
            toggles.add(adw::Toggle::builder().name(name).label(filter_label(filter)).build());
        }
        toggles.set_active_name(Some(ALL));
        let input = sender.input_sender().clone();
        toggles.connect_active_name_notify(move |toggles| {
            let active = toggles.active_name();
            let filter = FILTERS.iter().find(|(name, _)| active.as_deref() == Some(*name));
            input.emit(HistoryInput::Filter(filter.map_or(Filter::All, |(_, filter)| *filter)));
        });
        let entry = gtk::SearchEntry::builder()
            .placeholder_text(tr!("gui-history-search"))
            .width_request(260)
            .build();
        let input = sender.input_sender().clone();
        entry.connect_search_changed(move |entry| {
            input.emit(HistoryInput::Search(entry.text().to_string()));
        });
        // The filters go under the field when the window is too narrow for both.
        let bar = adw::WrapBox::builder()
            .halign(gtk::Align::Center)
            .child_spacing(12)
            .line_spacing(8)
            .margin_top(4)
            .margin_bottom(14)
            .margin_start(16)
            .margin_end(16)
            .build();
        bar.append(&entry);
        bar.append(&toggles);

        let days = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(18)
            .margin_top(20)
            .margin_bottom(32)
            .margin_start(24)
            .margin_end(24)
            .build();
        let list = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&days)
            .build();
        let details = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(20)
            .margin_top(20)
            .margin_bottom(32)
            .margin_start(24)
            .margin_end(24)
            .build();
        let aside = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&details)
            .width_request(320)
            .build();
        let top = gtk::Box::new(gtk::Orientation::Vertical, 0);
        top.append(&bar);
        top.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        let pane = PinnedPane::new(&list, &aside, LIST_WIDTH).with_top(&top);
        let states = States::new(pane.widget(), "document-open-recent-symbolic");
        root.append(states.widget());
        let model = Self {
            entries: Rc::new(Vec::new()),
            older: false,
            filter: Filter::All,
            text: String::new(),
            selected: None,
            reading: false,
            reads: Reads::default(),
            reveal: None,
            generation: Rc::new(Cell::new(0)),
        };
        ComponentParts {
            model,
            widgets: HistoryWidgets { states, pane, entry, toggles, days, details },
        }
    }

    fn update_with_view(
        &mut self,
        widgets: &mut Self::Widgets,
        input: Self::Input,
        sender: ComponentSender<Self>,
        _root: &Self::Root,
    ) {
        match input {
            HistoryInput::Loaded(Ok(system)) => {
                widgets.states.loading();
                self.reading = true;
                let read = self.reads.start();
                sender.spawn_oneshot_command(move || (read, self::read(&system)));
            }
            HistoryInput::Loaded(Err(reason)) => {
                self.reads.forget();
                self.reading = false;
                widgets.states.unreadable(&reason);
            }
            HistoryInput::Filter(filter) => {
                self.filter = filter;
                self.refilter(widgets, &sender);
            }
            HistoryInput::Search(text) => {
                self.text = text.trim().to_lowercase();
                self.refilter(widgets, &sender);
            }
            HistoryInput::Select(index) => {
                if self.selected != Some(index) {
                    self.selected = Some(index);
                    self.show_details(widgets);
                }
            }
            HistoryInput::Open => widgets.pane.open(),
            HistoryInput::Reveal(key) => {
                self.filter = Filter::All;
                self.text.clear();
                // Each widget reports its change later, and the list is the same by then.
                widgets.toggles.set_active_name(Some(ALL));
                widgets.entry.set_text("");
                if let Some(index) = self.entries.iter().position(|entry| entry.key() == key) {
                    self.selected = Some(index);
                    self.show_details(widgets);
                    self.fill(widgets, &sender);
                    widgets.pane.open();
                }
                // The read under way replaces the list, and selects the transaction again.
                self.reveal = self.reading.then_some(key);
            }
        }
    }

    fn update_cmd_with_view(
        &mut self,
        widgets: &mut Self::Widgets,
        (number, read): Self::CommandOutput,
        sender: ComponentSender<Self>,
        _root: &Self::Root,
    ) {
        if !self.reads.is_last(number) {
            return;
        }
        self.reading = false;
        let reveal = self.reveal.take();
        let entries = match read {
            Read::Entries(entries, older) => {
                self.older = older;
                entries
            }
            Read::Failed(reason) => {
                widgets.states.error(&tr!("gui-history-failed"), &reason);
                return;
            }
        };
        if entries.is_empty() {
            widgets.states.empty(&tr!("gui-history-none"), None);
            return;
        }
        self.entries = Rc::new(entries);
        let revealed =
            reveal.and_then(|key| self.entries.iter().position(|entry| entry.key() == key));
        if revealed.is_some() {
            widgets.pane.open();
        }
        self.selected =
            revealed.or_else(|| self.entries.iter().position(|entry| self.shows(entry)));
        self.show_details(widgets);
        self.fill(widgets, &sender);
        widgets.states.content();
    }
}

impl History {
    /// Whether the list shows `entry`: the filter keeps it, and one of its packages has a name
    /// that holds the text of the search.
    fn shows(&self, entry: &Entry) -> bool {
        self.filter.keeps(entry)
            && (self.text.is_empty() || entry.names.iter().any(|name| name.contains(&self.text)))
    }

    /// Builds the list again after a change of the filter or of the search. The details stay on
    /// the selected transaction when the list still shows it, and move to the first one it
    /// shows otherwise.
    fn refilter(&mut self, widgets: &HistoryWidgets, sender: &ComponentSender<Self>) {
        let kept = self.selected.and_then(|index| self.entries.get(index));
        if !kept.is_some_and(|entry| self.shows(entry)) {
            self.selected = self.entries.iter().position(|entry| self.shows(entry));
            self.show_details(widgets);
        }
        self.fill(widgets, sender);
    }

    /// Builds the groups of the transactions the filter keeps. The rows are added a few at a
    /// time, when the main loop is idle, so the window keeps drawing while they are built.
    fn fill(&self, widgets: &HistoryWidgets, sender: &ComponentSender<Self>) {
        let generation = self.generation.get().wrapping_add(1);
        self.generation.set(generation);
        let days = widgets.days.clone();
        clear(&days);
        let shown: Vec<usize> = (0..self.entries.len())
            .filter(|index| self.entries.get(*index).is_some_and(|entry| self.shows(entry)))
            .collect();
        // A search that finds nothing here can find an older transaction.
        let older = self.older.then(|| tr!("gui-history-older", count = SHOWN));
        if shown.is_empty() {
            days.append(
                &adw::StatusPage::builder()
                    .icon_name("document-open-recent-symbolic")
                    .title(tr!("gui-history-none-kept"))
                    .description(older.unwrap_or_default())
                    .css_classes(["compact"])
                    .vexpand(true)
                    .build(),
            );
            return;
        }
        let entries = Rc::clone(&self.entries);
        let current = Rc::clone(&self.generation);
        let selected = self.selected;
        let input = sender.input_sender().clone();
        let mut shown = shown.into_iter();
        let mut group: Option<DayList> = None;
        let lists: Rc<RefCell<Vec<gtk::ListBox>>> = Rc::default();
        gtk::glib::idle_add_local(move || {
            if current.get() != generation {
                return gtk::glib::ControlFlow::Break;
            }
            for index in shown.by_ref().take(ROWS_PER_IDLE) {
                let Some(entry) = entries.get(index) else { continue };
                let same_day = group.as_ref().is_some_and(|group| group.day == entry.day);
                if !same_day {
                    let (heading, list, indices) = day_group(&entry.day, &lists, &input);
                    days.append(&heading);
                    days.append(&list);
                    group = Some(DayList { day: entry.day.clone(), list, indices });
                }
                let Some(DayList { list, indices, .. }) = &group else { continue };
                let row = row(entry);
                list.append(&row);
                indices.borrow_mut().push(index);
                if selected == Some(index) {
                    list.select_row(Some(&row));
                }
            }
            if shown.as_slice().is_empty() {
                if let Some(older) = &older {
                    days.append(&label(older, &["dim-label", "caption"]));
                }
                gtk::glib::ControlFlow::Break
            } else {
                gtk::glib::ControlFlow::Continue
            }
        });
    }

    fn show_details(&self, widgets: &HistoryWidgets) {
        let details = &widgets.details;
        clear(details);
        let Some(entry) = self.selected.and_then(|index| self.entries.get(index)) else { return };
        let heading =
            gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(4).build();
        heading.append(&label(&entry.title, &["title-2"]));
        heading.append(&label(&entry.when, &["dim-label"]));
        details.append(&heading);

        if let Some((title, text, style)) = &entry.problem {
            let card = gtk::Box::builder().spacing(12).css_classes(["status-card"]).build();
            // The class of the card tints its background; the text keeps its color.
            card.add_css_class(&format!("status-{style}"));
            let icon = accessible::icon("dialog-error-symbolic");
            icon.set_valign(gtk::Align::Start);
            icon.add_css_class(style);
            card.append(&icon);
            let text_box =
                gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(4).build();
            text_box.append(&label(title, &["heading", style]));
            text_box.append(&label(text, &[]));
            card.append(&text_box);
            details.append(&card);
        }

        match &entry.undo {
            Undo::None => {}
            Undo::Next { button, note } => {
                let button = gtk::Button::builder()
                    .label(button)
                    .halign(gtk::Align::Start)
                    .css_classes(["pill"])
                    .build();
                button.connect_clicked(|_| transaction::ask(Request::Undo));
                let action =
                    gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).build();
                action.append(&button);
                if let Some(note) = note {
                    action.append(&label(note, &["dim-label"]));
                }
                details.append(&action);
            }
            Undo::Refused(reason) => details.append(&label(
                &tr!("gui-history-undo-refused", reason = reason.as_str()),
                &["dim-label"],
            )),
            Undo::Later => {
                details.append(&label(&tr!("gui-history-undo-later"), &["dim-label"]));
            }
        }

        if !entry.changes.is_empty() {
            let list = boxed_list();
            for (name, versions, change, style) in &entry.changes {
                let line = gtk::Box::builder()
                    .spacing(12)
                    .margin_top(10)
                    .margin_bottom(10)
                    .margin_start(14)
                    .margin_end(14)
                    .build();
                // The versions go under the name: side by side, they leave the name no room in
                // a narrow pane.
                let text = gtk::Box::builder()
                    .orientation(gtk::Orientation::Vertical)
                    .spacing(2)
                    .hexpand(true)
                    .build();
                text.append(&label(name, &["heading"]));
                text.append(&label(versions, &["monospace", "dim-label", "caption"]));
                line.append(&text);
                let change = label(change, &["heading", style]);
                change.set_xalign(1.0);
                change.set_width_chars(12);
                line.append(&change);
                list.append(&line);
            }
            details.append(&section(&tr!("gui-history-changes"), &list));
        }

        if let Some(command) = &entry.command {
            let code = label(command, &["monospace", "card", "tile"]);
            code.set_selectable(true);
            details.append(&section(&tr!("gui-history-command"), &code));
        }

        for (title, items) in
            [(tr!("gui-history-hooks"), &entry.hooks), (tr!("gui-history-left"), &entry.left)]
        {
            if items.is_empty() {
                continue;
            }
            let list = boxed_list();
            for item in items {
                list.append(&adw::ActionRow::builder().use_markup(false).title(item).build());
            }
            details.append(&section(&title, &list));
        }
    }
}

/// The heading of the group of `day`, and its list. A row selected in the list unselects the
/// rows of the other lists, and shows its transaction.
fn day_group(
    day: &str,
    lists: &Rc<RefCell<Vec<gtk::ListBox>>>,
    input: &relm4::Sender<HistoryInput>,
) -> (gtk::Label, gtk::ListBox, Indices) {
    let heading = label(day, &["heading", "dim-label"]);
    heading.set_margin_start(4);
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::Single)
        .css_classes(["boxed-list"])
        .build();
    let indices: Indices = Rc::default();
    let others = Rc::clone(lists);
    let rows = Rc::clone(&indices);
    let input = input.clone();
    let opened = input.clone();
    list.connect_row_selected(move |list, row| {
        let Some(row) = row else { return };
        for other in others.borrow().iter().filter(|other| *other != list) {
            other.unselect_all();
        }
        let position = usize::try_from(row.index()).ok();
        if let Some(index) = position.and_then(|position| rows.borrow().get(position).copied()) {
            input.emit(HistoryInput::Select(index));
        }
    });
    // An arrow key only selects a row: the details open over the list with a click or Enter.
    list.connect_row_activated(move |_, _| opened.emit(HistoryInput::Open));
    lists.borrow_mut().push(list.clone());
    (heading, list, indices)
}

/// The row of one transaction: its time, its title and counts, and how it ended.
fn row(entry: &Entry) -> gtk::ListBoxRow {
    let content = gtk::Box::builder()
        .spacing(12)
        .margin_top(10)
        .margin_bottom(10)
        .margin_start(16)
        .margin_end(16)
        .build();
    let time = label(&entry.time, &["monospace", "dim-label", "caption"]);
    time.set_width_chars(5);
    content.append(&time);
    let text = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .hexpand(true)
        .valign(gtk::Align::Center)
        .build();
    let title = label(&entry.title, &["heading"]);
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    text.append(&title);
    text.append(&label(&entry.meta, &["dim-label", "caption"]));
    content.append(&text);
    if let Some((state, style)) = &entry.state {
        content.append(
            &gtk::Label::builder()
                .label(state.as_str())
                .valign(gtk::Align::Center)
                .css_classes(["badge", style])
                .build(),
        );
    }
    gtk::ListBoxRow::builder().child(&content).build()
}

/// A label of `text`, aligned at the start, that wraps.
fn label(text: &str, classes: &[&str]) -> gtk::Label {
    gtk::Label::builder().label(text).xalign(0.0).wrap(true).css_classes(classes).build()
}

/// `content` under the heading `title`.
fn section(title: &str, content: &impl IsA<gtk::Widget>) -> gtk::Box {
    let section = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(8).build();
    let heading = label(title, &["title-4"]);
    heading.set_margin_start(4);
    section.append(&heading);
    section.append(content);
    section
}

fn filter_label(filter: Filter) -> String {
    match filter {
        Filter::All => tr!("gui-history-filter-all"),
        Filter::Kind(Kind::Install) => tr!("gui-history-filter-install"),
        Filter::Kind(Kind::Update) => tr!("gui-history-filter-update"),
        Filter::Kind(Kind::Removal) => tr!("gui-history-filter-removal"),
        Filter::Kind(Kind::Other) => tr!("gui-history-filter-all"),
        Filter::Incident => tr!("gui-history-filter-incident"),
    }
}

/// The last [`SHOWN`] transactions of `system`, newest first, as the screen shows them.
fn read(system: &System) -> Read {
    match records(system) {
        Ok(records) => {
            let mut entries = newest_entries(&records, SHOWN);
            let next = session::next_undo(&records, &system.local);
            for (entry, state) in entries.iter_mut().zip(undo_states(&records, next.as_ref())) {
                entry.undo = state;
            }
            Read::Entries(entries, records.len() > SHOWN)
        }
        Err(reason) => Read::Failed(reason),
    }
}

/// What the details say about undoing each of `records`, newest first. `next` is the transaction the
/// next undo takes.
fn undo_states<'a>(
    records: &'a [Record],
    next: Option<&'a session::NextUndo<'a>>,
) -> impl Iterator<Item = Undo> + 'a {
    let undone = history::undone(records);
    let mut found = false;
    records.iter().rev().map(move |record| {
        let Some(next) = next else { return Undo::None };
        if std::ptr::eq(record, next.transaction) {
            found = true;
            return match &next.refused {
                None => offer(&next.steps, next.resumed),
                Some(failure) => Undo::Refused(i18n::localized(failure)),
            };
        }
        // Past a transaction that cannot be undone, no other one can. One that piko did not run or
        // does not describe never can.
        let could = found
            && next.refused.is_none()
            && record.detailed
            && record.undoes.is_none()
            && !record.actions.is_empty()
            && !record.id.as_deref().is_some_and(|id| undone.contains(id));
        if could { Undo::Later } else { Undo::None }
    })
}

/// The button that undoes a transaction, and the sentence under it. `steps` is what the undo does,
/// and `resumed` whether an undo of the transaction stopped part way.
///
/// The button names the change to the packages, because a user can take a bare "undo" for a restore
/// of the system. A resumed undo has fewer steps than the changes the details list, so its button
/// gives no number and says that it resumes.
fn offer(steps: &[Action], resumed: bool) -> Undo {
    let counts = Counts::of(steps);
    let button = match counts {
        _ if resumed => tr!("gui-history-undo-resume"),
        Counts { installed: 0, upgraded: count @ 1.., downgraded: 0, removed: 0 } => {
            tr!("gui-history-undo-upgrade", count = count)
        }
        Counts { installed: 0, upgraded: 0, downgraded: count @ 1.., removed: 0 } => {
            tr!("gui-history-undo-downgrade", count = count)
        }
        Counts { installed: 0, upgraded: 0, downgraded: 0, removed: count @ 1.. } => {
            tr!("gui-history-undo-remove", count = count)
        }
        Counts { installed: count @ 1.., upgraded: 0, downgraded: 0, removed: 0 } => {
            tr!("gui-history-undo-reinstall", count = count)
        }
        _ => tr!("gui-history-undo"),
    };
    // An undo that only removes packages brings no version back.
    let brings_back = counts.installed > 0 || counts.updated() > 0;
    Undo::Next { button, note: brings_back.then(|| tr!("gui-history-undo-note")) }
}

/// The last `count` transactions of `system`, newest first, or why they cannot be read.
pub(crate) fn recent(system: &System, count: usize) -> Result<Vec<Entry>, String> {
    Ok(newest_entries(&records(system)?, count))
}

/// The text of the last `count` of `records`, newest first. One that was undone says so.
fn newest_entries(records: &[Record], count: usize) -> Vec<Entry> {
    let today = gtk::glib::DateTime::now_local().ok();
    let undone = history::undone(records);
    let text = |record: &Record| {
        let mut entry = entry(record, today.as_ref());
        if record.id.as_deref().is_some_and(|id| undone.contains(id)) {
            entry.state = Some((tr!("gui-history-undone"), "purple"));
        }
        entry
    };
    records.iter().rev().take(count).map(text).collect()
}

/// Every transaction of `system`, oldest first. The older ones decide what the next undo takes.
///
/// A change of install reasons made with `piko mark` is no transaction, and no undo takes it.
fn records(system: &System) -> Result<Vec<Record>, String> {
    let store = history::store::path(&system.dbpath);
    let mut records = history::read(Some(&system.log_file), Some(&store), &Query::default())
        .map_err(|problem| i18n::localized(&problem))?;
    records.retain(|record| record.marked.is_empty());
    Ok(records)
}

/// The text of one transaction. `today` names the days of today and yesterday.
pub(crate) fn entry(record: &Record, today: Option<&gtk::glib::DateTime>) -> Entry {
    let started = record.started.and_then(|epoch| gtk::glib::DateTime::from_unix_local(epoch).ok());
    let format = |format: &str| {
        started.as_ref().and_then(|time| time.format(format).ok()).map(|text| text.to_string())
    };
    let day =
        started.as_ref().map_or_else(|| tr!("gui-history-unknown-day"), |time| day(time, today));
    let time = format("%H:%M").unwrap_or_else(|| "--:--".to_owned());
    let date = format("%-d %B %Y");
    let (tool, command) = origin(record);
    let when = match date {
        Some(date) => tr!("gui-history-when", date = date, time = time.clone(), tool = tool),
        None => tr!("gui-history-when-unknown", tool = tool),
    };
    let counts = Counts::of(&record.actions);
    let (state, problem) = outcome(&record.outcome);
    Entry {
        started: record.started,
        day,
        time,
        title: if record.undoes.is_some() {
            tr!("gui-history-title-undo")
        } else {
            title(&record.actions, counts)
        },
        meta: meta(counts),
        kind: counts.kind(),
        incident: record.outcome != Outcome::Completed,
        state,
        names: record.actions.iter().map(|action| action.name().to_lowercase()).collect(),
        when,
        problem,
        changes: record.actions.iter().map(change).collect(),
        command,
        hooks: record.hooks.iter().map(|hook| printable(hook)).collect(),
        left: record
            .pacnew
            .iter()
            .chain(&record.pacsave)
            .map(|path| printable(&path.display().to_string()))
            .collect(),
        undo: Undo::None,
    }
}

/// The tool that ran `record`, as the user knows it, and the command line to show.
///
/// The service and the `piko` command write the history under one caller, so the command line
/// tells them apart. The service's own line names its process and repeats the changes: it is
/// not shown.
fn origin(record: &Record) -> (String, Option<String>) {
    let command = record.command.as_deref();
    let service = command.is_some_and(piko_dbus::is_service_command);
    let tool = if record.tool.eq_ignore_ascii_case("piko") {
        match command {
            Some(_) if service => tr!("gui-history-tool-application"),
            Some(_) => tr!("gui-history-tool-terminal"),
            None => "piko".to_owned(),
        }
    } else if record.tool.eq_ignore_ascii_case("pacman") {
        "pacman".to_owned()
    } else {
        printable(&record.tool)
    };
    (tool, command.filter(|_| !service).map(printable))
}

/// The heading of the day of `time`: today, yesterday, or its date with its weekday.
fn day(time: &gtk::glib::DateTime, today: Option<&gtk::glib::DateTime>) -> String {
    let date = |time: &gtk::glib::DateTime| time.ymd();
    if let Some(today) = today {
        if date(time) == date(today) {
            return tr!("gui-history-today");
        }
        if today.add_days(-1).is_ok_and(|yesterday| date(&yesterday) == date(time)) {
            return tr!("gui-history-yesterday");
        }
    }
    let text = time.format("%A %-d %B %Y").map(|text| text.to_string()).unwrap_or_default();
    // The weekday starts the heading, and a language such as French writes it in lowercase.
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
}

/// The badge of `outcome`, and the heading and the sentence of what went wrong.
#[expect(clippy::type_complexity, reason = "two values the caller puts in one entry")]
fn outcome(
    outcome: &Outcome,
) -> (Option<(String, &'static str)>, Option<(String, String, &'static str)>) {
    match outcome {
        Outcome::Completed => (None, None),
        Outcome::Failed { reason } => (
            Some((tr!("gui-history-failed-badge"), "error")),
            Some((tr!("gui-history-failed-title"), printable(reason), "error")),
        ),
        Outcome::Cancelled => (
            Some((tr!("gui-history-cancelled"), "warning")),
            Some((
                tr!("gui-history-cancelled-title"),
                tr!("gui-history-cancelled-detail"),
                "warning",
            )),
        ),
        Outcome::Interrupted => (
            Some((tr!("gui-history-interrupted"), "error")),
            Some((
                tr!("gui-history-interrupted-title"),
                tr!("gui-history-interrupted-detail"),
                "error",
            )),
        ),
    }
}

/// What a transaction did, in a few words: the package it installed or removed, or how many it
/// upgraded.
fn title(actions: &[Action], counts: Counts) -> String {
    let others = |count: usize| count.saturating_sub(1);
    match counts.kind() {
        Kind::Install => {
            // libalpm installs the dependencies of a package before the package, so the last
            // package installed is most often the one the user asked for.
            let name = actions
                .iter()
                .rev()
                .find(|action| {
                    matches!(action, Action::Installed { .. } | Action::Reinstalled { .. })
                })
                .map(|action| printable(action.name()))
                .unwrap_or_default();
            tr!("gui-history-title-install", name = name, others = others(counts.installed))
        }
        Kind::Update => tr!("gui-history-title-update", count = counts.updated()),
        Kind::Removal => {
            let name = actions
                .iter()
                .find(|action| matches!(action, Action::Removed { .. }))
                .map(|action| printable(action.name()))
                .unwrap_or_default();
            tr!("gui-history-title-removal", name = name, others = others(counts.removed))
        }
        Kind::Other => tr!("gui-history-title-other"),
    }
}

/// The counts that are not zero, as a line.
fn meta(counts: Counts) -> String {
    let parts = [
        (counts.installed > 0).then(|| tr!("gui-history-installed", count = counts.installed)),
        (counts.upgraded > 0).then(|| tr!("gui-history-upgraded", count = counts.upgraded)),
        (counts.downgraded > 0).then(|| tr!("gui-history-downgraded", count = counts.downgraded)),
        (counts.removed > 0).then(|| tr!("gui-history-removed", count = counts.removed)),
    ];
    let parts: Vec<String> = parts.into_iter().flatten().collect();
    if parts.is_empty() { tr!("gui-history-no-change") } else { parts.join(" · ") }
}

/// One change: the name, the versions, the change and its style class.
fn change(action: &Action) -> (String, String, String, &'static str) {
    let name = printable(action.name());
    let version = printable(action.version());
    let (versions, text, style) = match action {
        Action::Installed { .. } => (version, tr!("gui-change-installed"), "success"),
        Action::Reinstalled { .. } => (version, tr!("gui-change-reinstalled"), "accent"),
        Action::Upgraded { from, .. } => {
            (format!("{} → {version}", printable(from)), tr!("gui-change-upgraded"), "accent")
        }
        Action::Downgraded { from, .. } => {
            (format!("{} → {version}", printable(from)), tr!("gui-change-downgraded"), "warning")
        }
        Action::Removed { .. } => (version, tr!("gui-change-removed"), "error"),
    };
    (name, versions, text, style)
}

#[cfg(test)]
#[expect(
    clippy::panic,
    clippy::unwrap_used,
    reason = "a failing assertion in a test should abort it loudly"
)]
mod tests {
    use super::*;

    fn installed(name: &str) -> Action {
        Action::Installed { name: name.to_owned(), version: "1-1".to_owned() }
    }

    fn upgraded(name: &str) -> Action {
        Action::Upgraded { name: name.to_owned(), from: "1-1".to_owned(), to: "2-1".to_owned() }
    }

    #[test]
    fn a_downgrade_is_not_counted_as_an_upgrade() {
        let downgraded = Action::Downgraded {
            name: "vim".to_owned(),
            from: "2-1".to_owned(),
            to: "1-1".to_owned(),
        };
        let counts = Counts::of(&[downgraded, upgraded("zsh"), upgraded("bash")]);
        assert_eq!((counts.upgraded, counts.downgraded), (2, 1));
        assert_eq!(counts.kind(), Kind::Update);
        assert_eq!(meta(counts).replace(['\u{2068}', '\u{2069}'], ""), "2 upgraded · 1 downgraded");
    }

    fn removed(name: &str) -> Action {
        Action::Removed { name: name.to_owned(), version: "1-1".to_owned() }
    }

    #[test]
    fn a_transaction_is_of_the_kind_it_mostly_did() {
        let kind = |actions: &[Action]| Counts::of(actions).kind();
        assert_eq!(kind(&[installed("a"), installed("b"), upgraded("c")]), Kind::Install);
        assert_eq!(kind(&[upgraded("a"), upgraded("b"), installed("c")]), Kind::Update);
        assert_eq!(kind(&[upgraded("a"), installed("b")]), Kind::Update);
        assert_eq!(kind(&[installed("a"), removed("b")]), Kind::Install);
        assert_eq!(kind(&[removed("a"), removed("b")]), Kind::Removal);
        assert_eq!(kind(&[]), Kind::Other);
    }

    #[test]
    fn an_install_is_named_after_the_last_package_it_installed() {
        let actions = [installed("babl"), installed("gegl"), upgraded("glib2"), installed("gimp")];
        let text = title(&actions, Counts::of(&actions));
        assert!(text.contains("gimp"), "{text}");
        assert!(!text.contains("babl"), "{text}");
    }

    #[test]
    fn the_incident_filter_keeps_what_did_not_complete() {
        let completed = entry(
            &Record {
                id: None,
                tool: "piko".to_owned(),
                started: Some(1_764_000_000),
                finished: None,
                command: None,
                undoes: None,
                actions: vec![installed("a")],
                former: Vec::new(),
                marked: Vec::new(),
                destroyed: None,
                hooks: Vec::new(),
                pacnew: Vec::new(),
                set_before: None,
                pacnew_replaced: None,
                pacsave: Vec::new(),
                outcome: Outcome::Completed,
                detailed: true,
            },
            None,
        );
        let interrupted = Entry { incident: true, ..entry_like(&completed) };
        assert!(!Filter::Incident.keeps(&completed));
        assert!(Filter::Incident.keeps(&interrupted));
        assert!(Filter::Kind(Kind::Install).keeps(&completed));
        assert!(!Filter::Kind(Kind::Update).keeps(&completed));
        assert!(Filter::All.keeps(&completed));
        assert_eq!(completed.time.len(), 5);
    }

    #[test]
    fn the_search_keeps_a_transaction_that_changed_a_matching_package() {
        let record = Record {
            id: None,
            tool: "pacman".to_owned(),
            started: None,
            finished: None,
            command: None,
            undoes: None,
            actions: vec![upgraded("Linux-Firmware"), installed("mesa")],
            former: Vec::new(),
            marked: Vec::new(),
            destroyed: None,
            hooks: Vec::new(),
            pacnew: Vec::new(),
            set_before: None,
            pacnew_replaced: None,
            pacsave: Vec::new(),
            outcome: Outcome::Completed,
            detailed: false,
        };
        let entry = entry(&record, None);
        assert_eq!(entry.state, None);
        let history = |filter: Filter, text: &str| History {
            entries: Rc::new(Vec::new()),
            older: false,
            filter,
            text: text.to_owned(),
            selected: None,
            reading: false,
            reads: Reads::default(),
            reveal: None,
            generation: Rc::default(),
        };
        assert!(history(Filter::All, "").shows(&entry));
        assert!(history(Filter::All, "linux").shows(&entry));
        assert!(!history(Filter::All, "gimp").shows(&entry));
        assert!(!history(Filter::Kind(Kind::Removal), "linux").shows(&entry));
    }

    fn record(tool: &str, command: Option<&str>) -> Record {
        Record {
            id: None,
            tool: tool.to_owned(),
            started: None,
            finished: None,
            command: command.map(str::to_owned),
            undoes: None,
            actions: vec![removed("gedit")],
            former: Vec::new(),
            marked: Vec::new(),
            destroyed: None,
            hooks: Vec::new(),
            pacnew: Vec::new(),
            set_before: None,
            pacnew_replaced: None,
            pacsave: Vec::new(),
            outcome: Outcome::Completed,
            detailed: true,
        }
    }

    #[test]
    fn a_transaction_says_where_it_came_from_and_hides_the_service_command() {
        let (tool, command) = origin(&record("PIKO", Some("piko-daemon remove gedit")));
        assert_eq!(tool, tr!("gui-history-tool-application"));
        assert_eq!(command, None);

        let (tool, command) = origin(&record("PIKO", Some("piko remove gedit")));
        assert_eq!(tool, tr!("gui-history-tool-terminal"));
        assert_eq!(command.as_deref(), Some("piko remove gedit"));

        let (tool, command) = origin(&record("PIKO", None));
        assert_eq!((tool.as_str(), command), ("piko", None));

        let (tool, command) = origin(&record("PACMAN", Some("pacman -R gedit")));
        assert_eq!(tool, "pacman");
        assert_eq!(command.as_deref(), Some("pacman -R gedit"));

        let (tool, _) = origin(&record("PAMAC", None));
        assert_eq!(tool, "PAMAC");
    }

    /// The button is on the transaction the next undo takes, and nowhere else: a transaction is
    /// never skipped.
    #[test]
    fn only_the_next_transaction_offers_its_undo() {
        let fixture = piko_db::fixture::DbFixture::new();
        let local = piko_db::local::LocalDatabase::open(fixture.path()).unwrap();
        let piko = |id: &str, name: &str| Record {
            id: Some(id.to_owned()),
            finished: Some(0),
            actions: vec![removed(name)],
            ..record("PIKO", None)
        };
        let undo = Record {
            undoes: Some("c".to_owned()),
            actions: vec![installed("zsh"), removed("zsh")],
            ..piko("d", "zsh")
        };
        let mut records = vec![
            Record { detailed: false, ..record("PACMAN", None) },
            piko("a", "gedit"),
            piko("b", "vim"),
            piko("c", "zsh"),
            undo,
        ];
        let states = |records: &[Record]| {
            let next = session::next_undo(records, &local);
            undo_states(records, next.as_ref()).collect::<Vec<_>>()
        };
        let next = offer(&[installed("vim")], false);
        assert_eq!(states(&records), [Undo::None, Undo::None, next, Undo::Later, Undo::None]);
        let badges: Vec<bool> =
            newest_entries(&records, SHOWN).iter().map(|entry| entry.state.is_some()).collect();
        assert_eq!(badges, [false, true, false, false, false]);

        // A transaction of pacman stops every undo, and the details say why.
        records.push(Record { detailed: false, ..record("PACMAN", None) });
        let states = states(&records);
        assert!(matches!(states.first(), Some(Undo::Refused(_))), "{states:?}");
        assert!(states.iter().skip(1).all(|state| *state == Undo::None), "{states:?}");
    }

    /// A bare "undo" reads as a restore of the system, so the button says what happens to the
    /// packages.
    #[test]
    fn the_button_of_an_undo_names_what_happens_to_the_packages() {
        let plain = |text: String| text.replace(['\u{2068}', '\u{2069}'], "");
        let offered = |steps: &[Action], resumed| match offer(steps, resumed) {
            Undo::Next { button, note } => (plain(button), note.is_some()),
            other => panic!("{other:?}"),
        };
        let downgraded = |name: &str| Action::Downgraded {
            name: name.to_owned(),
            from: "2-1".to_owned(),
            to: "1-1".to_owned(),
        };
        let general = ("Undo these package changes…".to_owned(), true);

        let two = [downgraded("a"), downgraded("b")];
        assert_eq!(offered(&two, false), ("Downgrade these 2 packages…".to_owned(), true));
        assert_eq!(offered(&two[..1], false), ("Downgrade this package…".to_owned(), true));
        assert_eq!(offered(&[installed("a")], false).0, "Reinstall this package…");
        assert_eq!(offered(&[downgraded("a"), removed("b")], false), general);
        let again = ("Upgrade this package again…".to_owned(), true);
        assert_eq!(offered(&[upgraded("a")], false), again, "it undoes a downgrade");
        let resume = "Resume the interrupted operation…".to_owned();
        assert_eq!(offered(&two, true), (resume.clone(), true));
        assert_eq!(offered(&[removed("a")], true), (resume, false));

        // No version comes back, so the button has no sentence that says so.
        let removal = offered(&[removed("a"), removed("b")], false);
        assert_eq!(removal, ("Remove these 2 packages…".to_owned(), false));
    }

    fn entry_like(entry: &Entry) -> Entry {
        Entry {
            started: entry.started,
            day: entry.day.clone(),
            time: entry.time.clone(),
            title: entry.title.clone(),
            meta: entry.meta.clone(),
            kind: entry.kind,
            incident: entry.incident,
            state: entry.state.clone(),
            names: entry.names.clone(),
            when: entry.when.clone(),
            problem: None,
            changes: Vec::new(),
            command: None,
            hooks: Vec::new(),
            left: Vec::new(),
            undo: Undo::None,
        }
    }

    #[test]
    #[ignore = "reads the system of this machine"]
    fn the_history_is_read_newest_first() {
        let system = System::load().unwrap();
        let Read::Entries(entries, older) = read(&system) else {
            panic!("the history cannot be read")
        };
        assert!(!older || entries.len() == SHOWN);
        assert!(!entries.is_empty());
        assert!(entries.len() <= SHOWN);
        let offered = |entry: &&Entry| matches!(entry.undo, Undo::Next { .. } | Undo::Refused(_));
        assert!(entries.iter().filter(offered).count() <= 1);
        let starts: Vec<i64> = entries.iter().filter_map(|entry| entry.started).collect();
        assert!(starts.windows(2).all(|pair| pair.first() >= pair.last()));
    }
}
