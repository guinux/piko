//! The home screen: whether the system is up to date, what waits for the user, the last
//! transactions, and how many packages are installed.
//!
//! The screen starts no transaction on packages. Each part leads to the screen that shows it in
//! full, and takes its values from the functions that screen uses, so the two always agree.

use std::sync::Arc;

use relm4::adw::prelude::*;
use relm4::{Component, ComponentParts, ComponentSender, adw, gtk};

use crate::accessible;
use crate::i18n::{self, tr};
use crate::package_list::Reason;
use crate::screen::Screen;
use crate::screens::history::{self, Entry, Key, Kind};
use crate::screens::installed::{self, Kinds};
use crate::screens::updates::{self, Totals};
use crate::shortcuts;
use crate::states::States;
use crate::system::{Loaded, Reads, System};
use crate::widgets::boxed_list;

/// How many transactions the screen shows, newest first.
const RECENT: usize = 3;

/// How many problems of the read of the system the screen names before it counts the rest.
const PROBLEMS_SHOWN: usize = 5;

/// The widest the content grows, in pixels. A wider window centers it.
const CONTENT_WIDTH: i32 = 880;

#[derive(Debug)]
pub(crate) struct Home {
    /// The system, once it is read.
    system: Option<Arc<System>>,
    reads: Reads,
    /// What the screen shows of it, once it is found.
    found: Option<Found>,
    /// How many pending files the service lists; 0 while it lists none, or needs a password.
    pending: usize,
    /// The search field, which the window gives the focus when it opens.
    entry: gtk::SearchEntry,
}

impl Home {
    pub(crate) const fn field(&self) -> &gtk::SearchEntry {
        &self.entry
    }
}

#[derive(Debug)]
pub(crate) enum HomeInput {
    /// The system is read, or could not be.
    Loaded(Loaded),
    /// The service listed this many pending files.
    Pending(usize),
    /// The screen is shown: say again how old the repository databases are, as the clock reads
    /// now.
    Shown,
    /// The search screen has the text of the search field, and the focus.
    Searched,
}

/// What the home screen asks the window for, or tells it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum HomeOutput {
    Show(Screen),
    /// Show the installed packages of this kind.
    ShowKind(Reason),
    /// Show this transaction in the history.
    ShowTransaction(Key),
    /// Show the search screen, whose field has the text typed here.
    Search,
    /// How many updates are available.
    Updates(usize),
}

/// What a worker thread finds.
#[derive(Debug)]
pub(crate) struct Found {
    /// What the available updates add up to, or why they cannot be found.
    updates: Result<Totals, String>,
    /// How many packages of each kind are installed.
    kinds: Kinds,
    /// The last transactions, newest first, or why they cannot be read.
    recent: Result<Vec<Entry>, String>,
    /// The repositories whose database cannot be opened.
    unreadable: Vec<String>,
    /// What the read of the system went past, rendered.
    problems: Vec<String>,
}

/// One thing that waits for the user.
#[derive(Debug, Eq, PartialEq)]
struct Attention {
    /// What it is.
    title: String,
    /// What the user needs to know about it.
    detail: String,
    icon: &'static str,
    /// Whether something is wrong, rather than only to tidy.
    warning: bool,
    /// The place that shows it in full, or `None` when the row shows it all.
    target: Option<HomeOutput>,
}

#[derive(Debug)]
pub(crate) struct HomeWidgets {
    states: States,
    /// Whether the system is up to date.
    status: Status,
    /// What waits for the user: hidden when nothing does.
    attention: gtk::Box,
    /// The rows of `attention`.
    attention_list: gtk::ListBox,
    /// The last transactions: hidden when none is recorded.
    recent: gtk::Box,
    /// The rows of `recent`.
    recent_list: gtk::ListBox,
    /// The number of installed packages of each kind, and what it counts.
    tiles: Vec<(Reason, gtk::Label, gtk::Label)>,
}

/// The card that says whether the system is up to date.
#[derive(Debug)]
struct Status {
    card: gtk::Box,
    icon: gtk::Image,
    /// How many updates are available.
    title: gtk::Label,
    /// What the upgrade downloads, or why the updates cannot be found.
    summary: gtk::Label,
    /// When the repositories were last refreshed.
    dated: gtk::Label,
    /// The button that shows the updates.
    see: gtk::Button,
    /// The button that refreshes the repositories, when there is no update to see.
    refresh: gtk::Button,
}

impl Component for Home {
    type Input = HomeInput;
    type Output = HomeOutput;
    /// The field of the search screen, which gets what the user types here.
    type Init = gtk::SearchEntry;
    type Root = gtk::Box;
    type Widgets = HomeWidgets;
    type CommandOutput = (u64, Found);

    fn init_root() -> Self::Root {
        gtk::Box::new(gtk::Orientation::Vertical, 0)
    }

    fn init(
        query: Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let entry =
            gtk::SearchEntry::builder().placeholder_text(tr!("gui-search-placeholder")).build();
        // `changed`, not `search-changed`: the search screen shows at the first letter. Its field
        // gets the text here, not through a message: a letter typed before the window moves the
        // focus would otherwise come after the ones typed later.
        let searching = sender.clone();
        entry.connect_changed(move |entry| {
            let text = entry.text();
            // The window clears the field once it shows the search screen.
            if !text.is_empty() {
                query.set_text(&text);
                tell(&searching, HomeOutput::Search);
            }
        });

        let status = Status::new(&sender);

        let attention_list = boxed_list();
        let attention = section(&heading(&tr!("gui-home-attention")), &attention_list);

        let recent_heading = gtk::Box::builder().spacing(12).build();
        recent_heading.append(&heading(&tr!("gui-home-recent")));
        let all = gtk::Button::builder()
            .label(tr!("gui-home-history"))
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        connect(&all, &sender, HomeOutput::Show(Screen::History));
        recent_heading.append(&all);
        let recent_list = boxed_list();
        let recent = section(&recent_heading, &recent_list);

        let row = gtk::Box::builder().spacing(12).homogeneous(true).build();
        let mut tiles = Vec::new();
        for reason in [Reason::All, Reason::Explicit, Reason::Foreign] {
            let (button, count, text) = tile();
            connect(&button, &sender, HomeOutput::ShowKind(reason));
            row.append(&button);
            tiles.push((reason, count, text));
        }

        let column = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(28)
            .margin_top(12)
            .margin_bottom(40)
            .margin_start(24)
            .margin_end(24)
            .build();
        column.append(&status.card);
        column.append(&attention);
        column.append(&recent);
        column.append(&section(&heading(&tr!("gui-home-installed")), &row));
        let clamp = adw::Clamp::builder().maximum_size(CONTENT_WIDTH).child(&column).build();
        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&clamp)
            .build();
        let states = States::new(&scrolled, Screen::Home.icon());
        // The field stays above the states: the user can type while the system is read, and the
        // search screen runs the query once it is.
        entry.set_margin_top(12);
        entry.set_margin_bottom(12);
        entry.set_margin_start(24);
        entry.set_margin_end(24);
        let field = adw::Clamp::builder().maximum_size(CONTENT_WIDTH).child(&entry).build();
        root.append(&field);
        root.append(states.widget());
        ComponentParts {
            model: Self { system: None, reads: Reads::default(), found: None, pending: 0, entry },
            widgets: HomeWidgets {
                states,
                status,
                attention,
                attention_list,
                recent,
                recent_list,
                tiles,
            },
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
            HomeInput::Loaded(Ok(system)) => {
                widgets.states.loading();
                self.found = None;
                self.system = Some(Arc::clone(&system));
                let read = self.reads.start();
                sender.spawn_oneshot_command(move || (read, find(&system)));
            }
            HomeInput::Loaded(Err(reason)) => {
                self.reads.forget();
                widgets.states.unreadable(&reason);
            }
            HomeInput::Pending(count) => {
                self.pending = count;
                self.show(widgets, &sender);
            }
            HomeInput::Shown => self.show(widgets, &sender),
            HomeInput::Searched => self.entry.set_text(""),
        }
    }

    fn update_cmd_with_view(
        &mut self,
        widgets: &mut Self::Widgets,
        (read, found): Self::CommandOutput,
        sender: ComponentSender<Self>,
        _root: &Self::Root,
    ) {
        if !self.reads.is_last(read) {
            return;
        }
        if let Ok(totals) = &found.updates {
            tell(&sender, HomeOutput::Updates(totals.count));
        }
        fill_recent(widgets, &found.recent, &sender);
        for (reason, count, text) in &widgets.tiles {
            let (number, what) = tile_text(*reason, &found.kinds);
            count.set_label(&number);
            text.set_label(&what);
        }
        self.found = Some(found);
        self.show(widgets, &sender);
        widgets.states.content();
    }
}

impl Home {
    /// Shows the parts that the clock or the pending files change: the status of the system,
    /// and what waits for the user.
    fn show(&self, widgets: &HomeWidgets, sender: &ComponentSender<Self>) {
        let (Some(system), Some(found)) = (&self.system, &self.found) else { return };
        let recency = updates::recency(system);
        widgets.status.show(&found.updates, &system.unchecked(), &recency.dated);
        let rows = attention(found, &recency.warning, self.pending);
        widgets.attention.set_visible(!rows.is_empty());
        widgets.attention_list.remove_all();
        for each in rows {
            let icon = accessible::icon(each.icon);
            if each.warning {
                icon.add_css_class("warning");
            }
            let row = link_row(&each.title, &each.detail, &icon);
            match each.target {
                Some(target) => {
                    row.add_suffix(&accessible::icon("go-next-symbolic"));
                    let sender = sender.clone();
                    row.connect_activated(move |_| tell(&sender, target.clone()));
                }
                None => row.set_activatable(false),
            }
            widgets.attention_list.append(&row);
        }
    }
}

impl Status {
    /// The card, empty until the updates are found.
    fn new(sender: &ComponentSender<Home>) -> Self {
        let icon = accessible::icon(Screen::Updates.icon());
        icon.set_pixel_size(32);
        let line = |classes: &[&str]| {
            gtk::Label::builder().xalign(0.0).wrap(true).css_classes(classes).build()
        };
        let title = line(&["title-2"]);
        let summary = line(&["dim-label"]);
        let dated = line(&["dim-label", "caption"]);
        let text = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(4)
            .hexpand(true)
            .valign(gtk::Align::Center)
            .build();
        text.append(&title);
        text.append(&summary);
        text.append(&dated);
        let state = gtk::Box::builder().spacing(16).hexpand(true).build();
        state.append(&icon);
        state.append(&text);
        // The updates screen shows what the upgrade changes, and starts it. An upgrade that only
        // updates packages applies with no review, so it never starts where its list does not
        // show.
        let see = gtk::Button::builder()
            .label(tr!("gui-home-see-updates"))
            .valign(gtk::Align::Center)
            .css_classes(["pill", "suggested-action"])
            .build();
        connect(&see, sender, HomeOutput::Show(Screen::Updates));
        let refresh = gtk::Button::builder()
            .label(tr!("gui-refresh"))
            .action_name(format!("win.{}", shortcuts::REFRESH))
            .valign(gtk::Align::Center)
            .css_classes(["pill"])
            .build();
        // The button goes under the text when the window is too narrow for both.
        let content =
            adw::WrapBox::builder().child_spacing(16).line_spacing(12).hexpand(true).build();
        content.append(&state);
        content.append(&see);
        content.append(&refresh);
        let card = gtk::Box::builder().css_classes(["card", "tile"]).build();
        card.append(&content);
        Self { card, icon, title, summary, dated, see, refresh }
    }

    /// Says whether the system is up to date, and `dated`, when its repositories were last
    /// refreshed. `unchecked` names the repositories whose updates cannot be known.
    fn show(&self, updates: &Result<Totals, String>, unchecked: &[String], dated: &str) {
        let (icon, style, title, summary) = match updates {
            Ok(totals) if totals.count == 0 => {
                let (title, unknown) = updates::no_update(unchecked);
                if unknown.is_empty() {
                    ("object-select-symbolic", "success", title, unknown)
                } else {
                    ("dialog-warning-symbolic", "warning", title, unknown)
                }
            }
            Ok(totals) => (
                Screen::Updates.icon(),
                "accent",
                tr!("gui-updates-count", count = totals.count),
                totals.summary(),
            ),
            Err(reason) => {
                ("dialog-error-symbolic", "error", tr!("gui-updates-failed"), reason.clone())
            }
        };
        self.icon.set_icon_name(Some(icon));
        self.icon.set_css_classes(&[style]);
        self.title.set_label(&title);
        self.summary.set_label(&summary);
        self.summary.set_visible(!summary.is_empty());
        self.dated.set_label(dated);
        self.dated.set_visible(!dated.is_empty());
        let available = updates.as_ref().is_ok_and(|totals| totals.count > 0);
        self.see.set_visible(available);
        self.refresh.set_visible(!available);
    }
}

/// Gives `output` to the window.
fn tell(sender: &ComponentSender<Home>, output: HomeOutput) {
    // The window has gone when nothing receives the output, and nothing remains to show.
    let _ = sender.output(output);
}

/// A click on `button` gives `output` to the window.
fn connect(button: &gtk::Button, sender: &ComponentSender<Home>, output: HomeOutput) {
    let sender = sender.clone();
    button.connect_clicked(move |_| tell(&sender, output.clone()));
}

/// What waits for the user, the problems first. `warning` is what is wrong with the repository
/// databases, or nothing, and `pending` counts the pending files.
fn attention(found: &Found, warning: &str, pending: usize) -> Vec<Attention> {
    let mut rows = Vec::new();
    // Only the last transaction counts: one that completed since has settled an older failure.
    let last = found.recent.as_ref().ok().and_then(|recent| recent.first());
    if let Some((entry, problem)) = last.and_then(|entry| Some((entry, entry.failure()?))) {
        rows.push(Attention {
            title: tr!("gui-home-transaction"),
            detail: format!("{} · {}", entry.title, problem),
            icon: "dialog-warning-symbolic",
            warning: true,
            target: Some(HomeOutput::ShowTransaction(entry.key())),
        });
    }
    if !found.unreadable.is_empty() {
        rows.push(Attention {
            title: tr!("gui-home-unreadable", count = found.unreadable.len()),
            detail: found.unreadable.join(", "),
            icon: "dialog-warning-symbolic",
            warning: true,
            target: Some(HomeOutput::Show(Screen::Repositories)),
        });
    }
    if !found.problems.is_empty() {
        // The first ones, and how many more: a database at its bound of diagnostics holds more
        // than a row can show.
        let mut detail: Vec<String> = found.problems.iter().take(PROBLEMS_SHOWN).cloned().collect();
        let more = found.problems.len().saturating_sub(PROBLEMS_SHOWN);
        if more > 0 {
            detail.push(tr!("gui-home-problems-more", count = more));
        }
        rows.push(Attention {
            title: tr!("gui-home-problems", count = found.problems.len()),
            detail: detail.join("\n"),
            icon: "dialog-warning-symbolic",
            warning: true,
            target: None,
        });
    }
    if !warning.is_empty() {
        rows.push(Attention {
            title: tr!("gui-home-databases"),
            detail: warning.to_owned(),
            icon: "dialog-warning-symbolic",
            warning: true,
            target: Some(HomeOutput::Show(Screen::Updates)),
        });
    }
    if let Some(reason) = &found.kinds.orphans_unknown {
        rows.push(Attention {
            title: tr!("gui-home-orphans-unknown"),
            detail: reason.clone(),
            icon: "dialog-warning-symbolic",
            warning: true,
            target: Some(HomeOutput::Show(Screen::Installed)),
        });
    }
    if pending > 0 {
        rows.push(Attention {
            title: tr!("gui-home-pending", count = pending),
            detail: tr!("gui-home-pending-detail"),
            icon: Screen::Merge.icon(),
            warning: true,
            target: Some(HomeOutput::Show(Screen::Merge)),
        });
    }
    if found.kinds.orphans > 0 {
        rows.push(Attention {
            title: tr!("gui-home-orphans", count = found.kinds.orphans),
            detail: tr!("gui-home-orphans-detail", size = i18n::size(found.kinds.orphans_size)),
            icon: Screen::Installed.icon(),
            warning: false,
            target: Some(HomeOutput::ShowKind(Reason::Orphan)),
        });
    }
    rows
}

/// Fills the last transactions with `recent`, or says why they cannot be read.
fn fill_recent(
    widgets: &HomeWidgets,
    recent: &Result<Vec<Entry>, String>,
    sender: &ComponentSender<Home>,
) {
    let list = &widgets.recent_list;
    list.remove_all();
    let entries = match recent {
        Ok(entries) => entries,
        Err(reason) => {
            let icon = accessible::icon("dialog-error-symbolic");
            let row = link_row(&tr!("gui-history-failed"), reason, &icon);
            row.set_activatable(false);
            list.append(&row);
            widgets.recent.set_visible(true);
            return;
        }
    };
    widgets.recent.set_visible(!entries.is_empty());
    for entry in entries {
        let row = link_row(&entry.title, &entry.when, &accessible::icon(kind_icon(entry.kind)));
        if let Some((state, style)) = &entry.state {
            row.add_suffix(
                &gtk::Label::builder()
                    .label(state.as_str())
                    .valign(gtk::Align::Center)
                    .css_classes(["badge", style])
                    .build(),
            );
        }
        row.add_suffix(&accessible::icon("go-next-symbolic"));
        let sender = sender.clone();
        let key = entry.key();
        row.connect_activated(move |_| tell(&sender, HomeOutput::ShowTransaction(key.clone())));
        list.append(&row);
    }
}

const fn kind_icon(kind: Kind) -> &'static str {
    match kind {
        Kind::Install => "list-add-symbolic",
        Kind::Update => Screen::Updates.icon(),
        Kind::Removal => "user-trash-symbolic",
        Kind::Other => Screen::History.icon(),
    }
}

/// The number of a tile, and what it counts.
fn tile_text(reason: Reason, kinds: &Kinds) -> (String, String) {
    let (count, text) = match reason {
        Reason::All => (kinds.all, tr!("gui-home-all", count = kinds.all)),
        Reason::Explicit => (kinds.explicit, tr!("gui-home-explicit", count = kinds.explicit)),
        Reason::Foreign => (kinds.foreign, tr!("gui-home-foreign", count = kinds.foreign)),
        Reason::Orphan => (kinds.orphans, tr!("gui-home-orphans", count = kinds.orphans)),
    };
    (count.to_string(), text)
}

/// A row that leads to another screen: `icon`, then `title` over `detail`.
fn link_row(title: &str, detail: &str, icon: &gtk::Image) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .use_markup(false)
        .title(title)
        .subtitle(detail)
        .activatable(true)
        .build();
    row.add_prefix(icon);
    row
}

fn heading(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .hexpand(true)
        .margin_start(4)
        .css_classes(["heading"])
        .build()
}

fn section(heading: &impl IsA<gtk::Widget>, content: &impl IsA<gtk::Widget>) -> gtk::Box {
    let section = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(8).build();
    section.append(heading);
    section.append(content);
    section
}

/// A button that shows a number over what it counts, and the labels of both.
fn tile() -> (gtk::Button, gtk::Label, gtk::Label) {
    let count = gtk::Label::builder().xalign(0.0).css_classes(["title-2", "numeric"]).build();
    let text = gtk::Label::builder()
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .css_classes(["dim-label", "caption"])
        .build();
    let content = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(2).build();
    content.append(&count);
    content.append(&text);
    let button = gtk::Button::builder().child(&content).css_classes(["card", "tile"]).build();
    (button, count, text)
}

fn find(system: &System) -> Found {
    Found {
        updates: updates::totals(system),
        kinds: installed::kinds(system),
        recent: history::recent(system, RECENT),
        unreadable: system
            .repositories
            .iter()
            .filter(|repository| repository.database.is_err())
            .map(|repository| repository.name.clone())
            .collect(),
        problems: system.problems.clone(),
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use piko_txn::history::{Action, Outcome, Record};

    use super::*;

    /// A system with nothing to do, whose transactions ended as `outcomes`, newest first.
    fn found(outcomes: &[Outcome]) -> Found {
        let record = |outcome: &Outcome| Record {
            id: None,
            tool: "piko".to_owned(),
            started: Some(1_764_000_000),
            finished: None,
            command: None,
            undoes: None,
            actions: vec![Action::Removed { name: "vim".to_owned(), version: "1-1".to_owned() }],
            former: Vec::new(),
            marked: Vec::new(),
            destroyed: None,
            hooks: Vec::new(),
            pacnew: Vec::new(),
            set_before: None,
            pacnew_replaced: None,
            pacsave: Vec::new(),
            outcome: outcome.clone(),
            detailed: true,
        };
        Found {
            updates: Ok(Totals::default()),
            kinds: Kinds::default(),
            recent: Ok(outcomes.iter().map(|each| history::entry(&record(each), None)).collect()),
            unreadable: Vec::new(),
            problems: Vec::new(),
        }
    }

    fn targets(rows: Vec<Attention>) -> Vec<Option<HomeOutput>> {
        rows.into_iter().map(|row| row.target).collect()
    }

    #[test]
    fn nothing_waits_for_the_user_on_a_healthy_system() {
        assert_eq!(attention(&found(&[]), "", 0), []);
        assert_eq!(attention(&found(&[Outcome::Completed]), "", 0), []);
    }

    #[test]
    fn each_thing_that_waits_leads_to_its_screen_and_the_problems_come_first() {
        let mut found = found(&[Outcome::Interrupted]);
        found.unreadable = vec!["extra".to_owned()];
        found.problems = vec!["local: database entry \"x\" is a symlink, ignoring it".to_owned()];
        found.kinds.orphans = 2;
        let key = found.recent.as_ref().unwrap().first().unwrap().key();
        assert_eq!(
            targets(attention(&found, "core is too old", 1)),
            [
                Some(HomeOutput::ShowTransaction(key)),
                Some(HomeOutput::Show(Screen::Repositories)),
                None,
                Some(HomeOutput::Show(Screen::Updates)),
                Some(HomeOutput::Show(Screen::Merge)),
                Some(HomeOutput::ShowKind(Reason::Orphan)),
            ]
        );
    }

    /// The problems of the read are listed in their row, the first ones, then how many more.
    #[test]
    fn the_problems_of_the_read_are_listed_up_to_a_bound() {
        let mut found = found(&[]);
        found.problems = (0..PROBLEMS_SHOWN + 2).map(|each| format!("problem {each}")).collect();
        let rows = attention(&found, "", 0);
        assert_eq!(rows.len(), 1, "{rows:?}");
        let row = rows.first().unwrap();
        let lines: Vec<&str> = row.detail.lines().collect();
        assert_eq!(lines.len(), PROBLEMS_SHOWN + 1, "{lines:?}");
        assert_eq!(lines.first(), Some(&"problem 0"));
        assert!(row.warning);
    }

    #[test]
    fn only_a_failure_of_the_last_transaction_waits_for_the_user() {
        let failed = Outcome::Failed { reason: "no space".to_owned() };
        let newest = [failed, Outcome::Completed];
        assert_eq!(attention(&found(&newest), "", 0).len(), 1);
        let [failed, completed] = newest;
        assert_eq!(attention(&found(&[completed, failed]), "", 0), []);
        assert_eq!(attention(&found(&[Outcome::Cancelled]), "", 0), []);
    }

    #[test]
    #[ignore = "reads the system of this machine"]
    fn the_home_screen_counts_what_the_other_screens_list() {
        let system = System::load().unwrap();
        let found = find(&system);
        assert_eq!(found.kinds.all, system.local.iter().count());
        assert!(found.kinds.explicit <= found.kinds.all);
        assert!(found.recent.unwrap().len() <= RECENT);
        let ignoring = system.local.check_updates_ignoring(system.newest(), &system.ignores);
        assert_eq!(found.updates.unwrap().count, ignoring.unwrap().available.len());
    }
}
