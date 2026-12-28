//! The updates screen: what a system upgrade would change, grouped by repository, and what
//! `IgnorePkg` and `IgnoreGroup` hold back.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::SystemTime;

use piko_db::printable;
use piko_db::repo::freshness::{self, DEFAULT_MAX_AGE, Publication, Staleness};
use piko_db::resolve::IgnoreReason;
use relm4::adw::prelude::*;
use relm4::{Component, ComponentParts, ComponentSender, adw, gtk};

use crate::i18n::{self, tr};
use crate::package_list::PackageKey;
use crate::shortcuts;
use crate::side_pane::SidePane;
use crate::states::States;
use crate::system::{Loaded, Reads, System};
use crate::transaction::{self, client::Request};
use crate::widgets::clear;

/// How many updates a repository group shows before its "show more" row.
const VISIBLE_ROWS: usize = 5;

/// The widest the content grows, in pixels. A wider window centers it.
const CONTENT_WIDTH: i32 = 880;

/// The width of the updates when the details first show beside them, in pixels: a row has two
/// versions after the name.
const LIST_WIDTH: i32 = 440;

#[derive(Debug)]
pub(crate) struct Updates {
    /// The system, once it is read.
    system: Option<Arc<System>>,
    reads: Reads,
    /// The updates held back, for the dialog that lists them.
    held: Vec<Held>,
    /// How many updates are available, once they are found.
    count: Option<usize>,
    /// The updates the screen lists: the new version of each package, by name.
    listed: BTreeMap<String, String>,
    /// The updates beside the details of the selected one.
    pane: SidePane,
    /// The list of each repository, so a row selected in one unselects the others.
    lists: Vec<gtk::ListBox>,
}

#[derive(Debug)]
pub(crate) enum UpdatesInput {
    /// The system is read, or could not be.
    Loaded(Loaded),
    /// The row of this package is selected, in the list at this index.
    Select(usize, PackageKey),
    /// The row of this package is clicked, or Enter pressed on it.
    Activate(PackageKey),
    /// The user closed the details.
    Closed,
    /// The user asks for the upgrade.
    Upgrade,
    /// List the updates held back, with the rule that holds each one.
    ShowHeld,
    /// The screen is shown: say again how old the repository databases are, as the clock reads
    /// now.
    Shown,
}

/// One available update.
#[derive(Debug)]
pub(crate) struct Update {
    name: String,
    /// The description of the new version, escaped.
    description: String,
    /// The installed version.
    from: String,
    /// The version the repository has.
    to: String,
    /// The size of the package to download.
    download: u64,
}

/// The updates one repository provides.
#[derive(Debug)]
pub(crate) struct Group {
    repository: String,
    /// Its updates, in name order.
    updates: Vec<Update>,
}

/// An update `IgnorePkg` or `IgnoreGroup` holds back.
#[derive(Debug)]
pub(crate) struct Held {
    name: String,
    /// The installed version.
    from: String,
    /// The version the repository has.
    to: String,
    reason: IgnoreReason,
}

/// What a worker thread finds.
#[derive(Debug)]
pub(crate) enum Found {
    /// The available updates, by repository in priority order.
    Updates {
        groups: Vec<Group>,
        held: Vec<Held>,
        /// The installed size of the installed versions, then of the new versions.
        installed: (u64, u64),
    },
    /// The updates could not be found.
    Failed(String),
}

/// What the available updates add up to.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Totals {
    pub(crate) count: usize,
    /// The size of the packages to download.
    download: u64,
    installed: (u64, u64),
}

impl Totals {
    fn of(groups: &[Group], installed: (u64, u64)) -> Self {
        let updates = || groups.iter().flat_map(|group| &group.updates);
        Self {
            count: updates().count(),
            download: updates().map(|update| update.download).fold(0_u64, u64::saturating_add),
            installed,
        }
    }

    /// What the upgrade downloads, and what it changes on the disk.
    pub(crate) fn summary(&self) -> String {
        summary(self.download, self.installed)
    }
}

#[derive(Debug)]
pub(crate) struct UpdatesWidgets {
    states: States,
    /// The updates held back.
    banner: adw::Banner,
    /// The repository databases that are too old, or dated in the future.
    freshness: adw::Banner,
    /// The date of the newest repository database, under the summary.
    dated: gtk::Label,
    /// How many updates are available.
    title: gtk::Label,
    summary: gtk::Label,
    groups: gtk::Box,
}

impl Component for Updates {
    type Input = UpdatesInput;
    /// The number of available updates, once they are found.
    type Output = usize;
    type Init = ();
    type Root = gtk::Box;
    type Widgets = UpdatesWidgets;
    type CommandOutput = (u64, Found);

    fn init_root() -> Self::Root {
        gtk::Box::new(gtk::Orientation::Vertical, 0)
    }

    fn init(
        _init: Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let banner = adw::Banner::builder()
            .use_markup(false)
            .button_label(tr!("gui-updates-held-details"))
            .revealed(false)
            .build();
        let input = sender.input_sender().clone();
        banner.connect_button_clicked(move |_| input.emit(UpdatesInput::ShowHeld));
        let freshness = adw::Banner::builder().use_markup(false).revealed(false).build();

        let title = gtk::Label::builder().xalign(0.0).wrap(true).css_classes(["title-1"]).build();
        let summary =
            gtk::Label::builder().xalign(0.0).wrap(true).css_classes(["dim-label"]).build();
        let dated = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .visible(false)
            .css_classes(["dim-label", "caption"])
            .build();
        let heading = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(4)
            .hexpand(true)
            .valign(gtk::Align::Center)
            .build();
        heading.append(&title);
        heading.append(&summary);
        heading.append(&dated);
        let upgrade = gtk::Button::builder()
            .child(
                &adw::ButtonContent::builder()
                    .icon_name("folder-download-symbolic")
                    .label(tr!("gui-updates-all"))
                    .build(),
            )
            .css_classes(["pill", "suggested-action"])
            .valign(gtk::Align::Center)
            .build();
        let input = sender.input_sender().clone();
        upgrade.connect_clicked(move |_| input.emit(UpdatesInput::Upgrade));
        // The button goes under the summary when the details leave no room for both.
        let hero = adw::WrapBox::builder().child_spacing(16).line_spacing(12).build();
        hero.append(&heading);
        hero.append(&upgrade);

        let groups =
            gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(28).build();

        let column = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(28)
            .margin_top(28)
            .margin_bottom(40)
            .margin_start(24)
            .margin_end(24)
            .build();
        column.append(&hero);
        column.append(&groups);
        let clamp = adw::Clamp::builder().maximum_size(CONTENT_WIDTH).child(&column).build();
        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&clamp)
            .build();

        // The empty state says the system is up to date, which holds only as far as the
        // repository databases are recent: it offers to refresh them.
        let refresh = gtk::Button::builder()
            .label(tr!("gui-refresh"))
            .action_name(format!("win.{}", shortcuts::REFRESH))
            .halign(gtk::Align::Center)
            .css_classes(["pill"])
            .build();
        let states = States::new(&scrolled, "object-select-symbolic").empty_child(&refresh);
        let top = gtk::Box::new(gtk::Orientation::Vertical, 0);
        top.append(&banner);
        top.append(&freshness);
        let input = sender.input_sender().clone();
        let pane = SidePane::new(states.widget(), LIST_WIDTH, move || {
            input.emit(UpdatesInput::Closed);
        })
        .with_top(&top);
        root.append(pane.widget());
        let widgets = UpdatesWidgets { states, banner, freshness, dated, title, summary, groups };
        let model = Self {
            system: None,
            reads: Reads::default(),
            held: Vec::new(),
            count: None,
            listed: BTreeMap::new(),
            pane,
            lists: Vec::new(),
        };
        ComponentParts { model, widgets }
    }

    fn update_with_view(
        &mut self,
        widgets: &mut Self::Widgets,
        input: Self::Input,
        sender: ComponentSender<Self>,
        root: &Self::Root,
    ) {
        match input {
            UpdatesInput::Loaded(Ok(system)) => {
                widgets.states.loading();
                self.count = None;
                self.pane.reload(&system);
                self.system = Some(Arc::clone(&system));
                let read = self.reads.start();
                sender.spawn_oneshot_command(move || (read, find(&system)));
            }
            UpdatesInput::Loaded(Err(reason)) => {
                self.reads.forget();
                widgets.states.unreadable(&reason);
            }
            UpdatesInput::Select(index, key) => {
                for (_, other) in self.lists.iter().enumerate().filter(|(each, _)| *each != index) {
                    other.unselect_all();
                }
                // The details would cover the list: the arrow keys move in it, and only a click
                // or Enter opens them.
                if !self.pane.is_narrow() {
                    self.open(key);
                }
            }
            UpdatesInput::Activate(key) => {
                if self.pane.is_narrow() {
                    self.open(key);
                }
            }
            UpdatesInput::Closed => {
                for list in &self.lists {
                    if let Some(row) = list.selected_row() {
                        row.grab_focus();
                    }
                    list.unselect_all();
                }
            }
            UpdatesInput::Upgrade => {
                let refresh = self.system.as_ref().is_some_and(|system| system.needs_refresh());
                transaction::ask(Request::Upgrade { refresh, listed: self.listed.clone() });
            }
            UpdatesInput::ShowHeld => present_held(&self.held, root),
            UpdatesInput::Shown => self.show_freshness(widgets),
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
        let (groups, held, installed) = match found {
            Found::Failed(reason) => {
                widgets.states.error(&tr!("gui-updates-failed"), &reason);
                return;
            }
            Found::Updates { groups, held, installed } => (groups, held, installed),
        };
        widgets.banner.set_title(&held_title(&held));
        widgets.banner.set_revealed(!held.is_empty());
        self.held = held;

        let totals = Totals::of(&groups, installed);
        let count = totals.count;
        // The window has gone when nothing receives the output, and nothing remains to show.
        let _ = sender.output(count);
        self.count = Some(count);
        self.listed = groups
            .iter()
            .flat_map(|group| &group.updates)
            .map(|update| (update.name.clone(), update.to.clone()))
            .collect();
        self.show_freshness(widgets);
        self.lists.clear();
        if count == 0 {
            self.pane.hide();
            return;
        }
        widgets.title.set_label(&tr!("gui-updates-count", count = count));
        widgets.summary.set_label(&totals.summary());
        clear(&widgets.groups);
        for (index, group) in groups.iter().enumerate() {
            let (section, list) = group_widget(index, group, &sender);
            widgets.groups.append(&section);
            self.lists.push(list);
        }
        widgets.states.content();
    }
}

impl Updates {
    fn open(&self, key: PackageKey) {
        if let Some(system) = &self.system {
            self.pane.show(system, key);
        }
    }

    /// Says how recent the repository databases are: when they were last refreshed, under the
    /// summary or under the title of the empty state, and a banner for each database the last
    /// refresh could not check, too old, or dated in the future.
    fn show_freshness(&self, widgets: &UpdatesWidgets) {
        let Some(system) = &self.system else { return };
        let Recency { dated, warning } = recency(system);
        widgets.freshness.set_title(&warning);
        widgets.freshness.set_revealed(!warning.is_empty());
        widgets.dated.set_label(&dated);
        widgets.dated.set_visible(!dated.is_empty());
        if self.count == Some(0) {
            let (title, unknown) = no_update(&system.unchecked());
            widgets.states.judge_empty(unknown.is_empty());
            let detail = if unknown.is_empty() { dated } else { unknown };
            widgets.states.empty(&title, (!detail.is_empty()).then_some(detail.as_str()));
        }
    }
}

/// What a screen says when it finds no update: a title, and what is not known, or nothing.
/// `unchecked` is [`System::unchecked`]. The system is up to date only when it is empty.
pub(crate) fn no_update(unchecked: &[String]) -> (String, String) {
    if unchecked.is_empty() {
        return (tr!("gui-updates-none"), String::new());
    }
    let unknown =
        tr!("gui-updates-unchecked", count = unchecked.len(), names = unchecked.join(", "));
    (tr!("gui-updates-none-found"), unknown)
}

/// How recent the repository databases are, as text. Each text is empty when it has nothing
/// to say.
#[derive(Debug)]
pub(crate) struct Recency {
    /// When the repositories were last refreshed, and by which tool.
    pub(crate) dated: String,
    /// The databases the last refresh could not check, the ones that are too old, and the ones
    /// dated in the future.
    pub(crate) warning: String,
}

/// How recent the repository databases of `system` are, as the clock reads now.
/// `piko_db::repo::freshness` judges each age.
pub(crate) fn recency(system: &System) -> Recency {
    let dates: Vec<(String, Option<Publication>)> = system
        .repositories
        .iter()
        .map(|repository| {
            let publication =
                repository.newest().and_then(piko_db::repo::RepoDatabase::publication);
            (repository.name.clone(), publication)
        })
        .collect();
    let judged = judge(&dates, SystemTime::now());
    let mut warnings = Vec::new();
    if let Some(refreshed) = &system.last_refresh
        && !refreshed.failed.is_empty()
    {
        let names: Vec<String> = refreshed.failed.iter().map(|name| printable(name)).collect();
        warnings.push(tr!(
            "gui-updates-refresh-failed",
            count = names.len(),
            names = names.join(", ")
        ));
    }
    warnings.push(judged.warning());
    // The date of the newest database stands in for a refresh no record dates.
    let dated = match &system.last_refresh {
        Some(refreshed) => refreshed_text(refreshed.at, &printable(&refreshed.tool)),
        None => judged.newest.map(dated_text).unwrap_or_default(),
    };
    Recency { dated, warning: warnings.join(" ").trim().to_owned() }
}

/// What the ages of the repository databases say.
#[derive(Debug, Default, Eq, PartialEq)]
struct Judged {
    /// The publication of the newest database, apart from one dated in the future. A refresh
    /// that changed anything dates it, as most repositories change every day.
    newest: Option<Publication>,
    /// The repositories whose database is older than `DEFAULT_MAX_AGE`.
    stale: Vec<String>,
    /// The repositories whose database is dated in the future.
    future: Vec<String>,
}

impl Judged {
    /// The text of the banner: what is wrong with the dates, or nothing.
    fn warning(&self) -> String {
        let days = DEFAULT_MAX_AGE.as_secs() / 86_400;
        let mut sentences = Vec::new();
        if !self.stale.is_empty() {
            sentences.push(tr!(
                "gui-updates-stale",
                count = self.stale.len(),
                names = self.stale.join(", "),
                days = days
            ));
        }
        if !self.future.is_empty() {
            sentences.push(tr!(
                "gui-updates-future",
                count = self.future.len(),
                names = self.future.join(", ")
            ));
        }
        sentences.join(" ")
    }
}

/// A moment, as a sentence of the updates screen names it.
enum Moment {
    /// Today, at this time.
    Today(String),
    /// Yesterday, at this time.
    Yesterday(String),
    /// This date, this many days ago.
    Day(String, u64),
}

/// `at`, in epoch seconds, as a moment in the time zone of the machine. `None` when it cannot
/// be shown.
fn moment(at: i64) -> Option<Moment> {
    let time = gtk::glib::DateTime::from_unix_local(at).ok()?;
    let format = |pattern: &str| time.format(pattern).map(|text| text.to_string()).ok();
    let clock = format("%H:%M").unwrap_or_default();
    if let Ok(today) = gtk::glib::DateTime::now_local() {
        if today.ymd() == time.ymd() {
            return Some(Moment::Today(clock));
        }
        if today.add_days(-1).is_ok_and(|yesterday| yesterday.ymd() == time.ymd()) {
            return Some(Moment::Yesterday(clock));
        }
    }
    let age = u64::try_from(at).ok().and_then(|at| {
        let then = std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_secs(at))?;
        SystemTime::now().duration_since(then).ok()
    });
    let days = age.map(|age| age.as_secs() / 86_400).unwrap_or_default();
    Some(Moment::Day(format("%-d %B %Y").unwrap_or_default(), days))
}

/// "The repositories were last refreshed today at 07:09, by pamac.", or nothing when the date
/// cannot be shown.
fn refreshed_text(at: i64, tool: &str) -> String {
    match moment(at) {
        Some(Moment::Today(time)) => tr!("gui-updates-refreshed-today", time = time, tool = tool),
        Some(Moment::Yesterday(time)) => {
            tr!("gui-updates-refreshed-yesterday", time = time, tool = tool)
        }
        Some(Moment::Day(date, days)) => {
            tr!("gui-updates-refreshed", date = date, days = days, tool = tool)
        }
        None => String::new(),
    }
}

/// Judges the publication of each repository database at `now`. A repository with no date
/// counts for nothing.
fn judge(dates: &[(String, Option<Publication>)], now: SystemTime) -> Judged {
    let mut judged = Judged::default();
    for (name, publication) in dates {
        let Some(publication) = *publication else { continue };
        match freshness::staleness(publication, now, Some(DEFAULT_MAX_AGE)) {
            Staleness::FromTheFuture { .. } => {
                judged.future.push(name.clone());
                continue;
            }
            Staleness::Stale { .. } => judged.stale.push(name.clone()),
            Staleness::Fresh => {}
        }
        if judged.newest.is_none_or(|newest| newest.at < publication.at) {
            judged.newest = Some(publication);
        }
    }
    judged
}

/// "The newest repository database dates from today at 14:02.", in the time zone of the
/// machine, or nothing when the date cannot be shown.
fn dated_text(publication: Publication) -> String {
    match i64::try_from(publication.at).ok().and_then(moment) {
        Some(Moment::Today(time)) => tr!("gui-updates-dated-today", time = time),
        Some(Moment::Yesterday(time)) => tr!("gui-updates-dated-yesterday", time = time),
        Some(Moment::Day(date, days)) => tr!("gui-updates-dated", date = date, days = days),
        None => String::new(),
    }
}

/// "318 MiB to download · 4 MiB more on the disk", from the download size and the installed
/// size before and after.
fn summary(download: u64, installed: (u64, u64)) -> String {
    let (before, after) = installed;
    let download = i18n::size(download);
    if after >= before {
        let change = i18n::size(after.saturating_sub(before));
        tr!("gui-updates-summary-grow", download = download, change = change)
    } else {
        let change = i18n::size(before.saturating_sub(after));
        tr!("gui-updates-summary-shrink", download = download, change = change)
    }
}

/// The title of the banner: how many updates are held back, and which ones. The details
/// dialog names the rule that holds each one.
fn held_title(held: &[Held]) -> String {
    let list: Vec<String> =
        held.iter().map(|each| format!("{} {} → {}", each.name, each.from, each.to)).collect();
    tr!("gui-updates-held", count = held.len(), updates = list.join(", "))
}

/// The heading and the card of the repository at `index`, and the list in its card.
fn group_widget(
    index: usize,
    group: &Group,
    sender: &ComponentSender<Updates>,
) -> (gtk::Box, gtk::ListBox) {
    let download =
        group.updates.iter().map(|update| update.download).fold(0_u64, u64::saturating_add);
    let heading = gtk::Box::builder().spacing(12).margin_start(4).margin_end(4).build();
    heading.append(
        &gtk::Label::builder()
            .label(&group.repository)
            .xalign(0.0)
            .hexpand(true)
            .css_classes(["heading"])
            .build(),
    );
    heading.append(
        &gtk::Label::builder()
            .label(tr!(
                "gui-updates-group",
                count = group.updates.len(),
                size = i18n::size(download)
            ))
            .css_classes(["dim-label", "caption"])
            .build(),
    );

    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::Single)
        .css_classes(["boxed-list"])
        .build();
    let mut names = Vec::with_capacity(group.updates.len());
    let mut hidden = Vec::new();
    for (position, update) in group.updates.iter().enumerate() {
        let row = update_row(update);
        if position >= VISIBLE_ROWS {
            row.set_visible(false);
            hidden.push(row.clone());
        }
        list.append(&row);
        names.push(update.name.clone());
    }
    let more = (!hidden.is_empty()).then(|| {
        let label = gtk::Label::builder()
            .label(tr!("gui-updates-more", count = hidden.len()))
            .margin_top(16)
            .margin_bottom(16)
            .css_classes(["accent", "heading"])
            .build();
        let row = gtk::ListBoxRow::builder().child(&label).selectable(false).build();
        list.append(&row);
        row
    });
    let key = Rc::new(move |row: &gtk::ListBoxRow| {
        let name = usize::try_from(row.index()).ok().and_then(|position| names.get(position));
        name.map(|name| PackageKey::Installed(name.clone()))
    });
    let selected = Rc::clone(&key);
    let input = sender.input_sender().clone();
    list.connect_row_selected(move |_, row| {
        if let Some(key) = row.and_then(|row| selected(row)) {
            input.emit(UpdatesInput::Select(index, key));
        }
    });
    let input = sender.input_sender().clone();
    list.connect_row_activated(move |list, row| {
        if more.as_ref().is_some_and(|more| more == row) {
            for each in &hidden {
                each.set_visible(true);
            }
            list.remove(row);
        } else if let Some(key) = key(row) {
            input.emit(UpdatesInput::Activate(key));
        }
    });

    let section = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(8).build();
    section.append(&heading);
    section.append(&list);
    (section, list)
}

/// The row of one update: its name and description, then the two versions and the size.
fn update_row(update: &Update) -> gtk::ListBoxRow {
    let text = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .hexpand(true)
        .valign(gtk::Align::Center)
        .build();
    text.append(
        &gtk::Label::builder()
            .label(&update.name)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["heading"])
            .build(),
    );
    text.append(
        &gtk::Label::builder()
            .label(&update.description)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["dim-label"])
            .build(),
    );
    let versions = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .valign(gtk::Align::Center)
        .build();
    // The only markup of this crate: both versions are escaped before they enter it.
    let markup = format!(
        "<span alpha=\"60%\">{}</span> → <span weight=\"medium\">{}</span>",
        gtk::glib::markup_escape_text(&update.from),
        gtk::glib::markup_escape_text(&update.to)
    );
    versions.append(
        &gtk::Label::builder()
            .label(markup)
            .use_markup(true)
            .xalign(1.0)
            .ellipsize(gtk::pango::EllipsizeMode::Middle)
            .css_classes(["monospace", "caption"])
            .build(),
    );
    versions.append(
        &gtk::Label::builder()
            .label(i18n::size(update.download))
            .xalign(1.0)
            .css_classes(["dim-label", "caption", "numeric"])
            .build(),
    );
    let content = gtk::Box::builder()
        .spacing(16)
        .margin_top(10)
        .margin_bottom(10)
        .margin_start(16)
        .margin_end(16)
        .build();
    content.append(&text);
    content.append(&versions);
    gtk::ListBoxRow::builder().child(&content).build()
}

/// A dialog that lists each update held back, with the rule that holds it.
fn present_held(held: &[Held], parent: &impl IsA<gtk::Widget>) {
    let lines: Vec<String> = held
        .iter()
        .map(|each| match &each.reason {
            IgnoreReason::Package { pattern } => tr!(
                "gui-held-package",
                name = each.name.as_str(),
                from = each.from.as_str(),
                to = each.to.as_str(),
                pattern = printable(pattern)
            ),
            // The group is named only when the pattern does not already name it.
            IgnoreReason::Group { group, pattern } if group == pattern => tr!(
                "gui-held-group",
                name = each.name.as_str(),
                from = each.from.as_str(),
                to = each.to.as_str(),
                pattern = printable(pattern)
            ),
            IgnoreReason::Group { group, pattern } => tr!(
                "gui-held-group-via",
                name = each.name.as_str(),
                from = each.from.as_str(),
                to = each.to.as_str(),
                group = printable(group),
                pattern = printable(pattern)
            ),
            other => tr!(
                "gui-held-other",
                name = each.name.as_str(),
                from = each.from.as_str(),
                to = each.to.as_str(),
                reason = printable(&other.to_string())
            ),
        })
        .collect();
    let dialog = adw::AlertDialog::builder()
        .heading(tr!("gui-held-title", count = held.len()))
        .body(lines.join("\n"))
        .build();
    dialog.add_response("close", &tr!("gui-held-close"));
    dialog.present(Some(parent));
}

/// What the updates of `system` add up to, or why they cannot be found.
pub(crate) fn totals(system: &System) -> Result<Totals, String> {
    match find(system) {
        Found::Updates { groups, installed, .. } => Ok(Totals::of(&groups, installed)),
        Found::Failed(reason) => Err(reason),
    }
}

/// The updates of `system`: [`piko_db::local::LocalDatabase::check_updates_ignoring`] over the
/// repositories in priority order, each update under the repository its new version comes
/// from.
fn find(system: &System) -> Found {
    let updates = match system.local.check_updates_ignoring(system.newest(), &system.ignores) {
        Ok(updates) => updates,
        Err(error) => return Found::Failed(i18n::localized(&error)),
    };
    let mut groups: Vec<Group> = system
        .repositories
        .iter()
        .map(|repository| Group { repository: repository.name.clone(), updates: Vec::new() })
        .collect();
    let mut installed = (0_u64, 0_u64);
    for update in &updates.available {
        let (old, new) = (update.installed(), update.available());
        // The repository that holds the very package the check chose.
        let index = system.repositories.iter().position(|repository| {
            repository.newest().is_some_and(|database| {
                database.get(new.name()).is_some_and(|each| std::ptr::eq(each, new))
            })
        });
        let Some(group) = index.and_then(|index| groups.get_mut(index)) else { continue };
        let before = old.eager().map(|eager| eager.installed_size()).unwrap_or_default();
        installed =
            (installed.0.saturating_add(before), installed.1.saturating_add(new.installed_size()));
        group.updates.push(Update {
            name: old.name().to_string(),
            description: new.desc().map(|desc| printable(desc.description())).unwrap_or_default(),
            from: old.version().to_string(),
            to: new.version().to_string(),
            download: new.compressed_size(),
        });
    }
    groups.retain(|group| !group.updates.is_empty());
    let held = updates
        .ignored
        .iter()
        .map(|(update, reason)| Held {
            name: update.installed().name().to_string(),
            from: update.installed().version().to_string(),
            to: update.available().version().to_string(),
            reason: reason.clone(),
        })
        .collect();
    Found::Updates { groups, held, installed }
}

#[cfg(test)]
#[expect(
    clippy::panic,
    clippy::unwrap_used,
    reason = "a failing assertion in a test should abort it loudly"
)]
mod tests {
    use super::*;

    #[test]
    fn the_system_is_up_to_date_only_when_every_repository_was_read() {
        assert_eq!(no_update(&[]), (tr!("gui-updates-none"), String::new()));
        let (title, unknown) = no_update(&["core".to_owned()]);
        assert_eq!(title, tr!("gui-updates-none-found"));
        assert!(unknown.contains("core"), "{unknown}");
    }

    #[test]
    fn the_newest_database_dates_the_repositories_and_each_wrong_age_is_named() {
        use piko_db::repo::freshness::Tier;
        const DAY: u64 = 86_400;
        let now = std::time::UNIX_EPOCH + std::time::Duration::from_secs(100 * DAY);
        let at = |days: u64| Some(Publication { at: days * DAY, tier: Tier::Unauthenticated });
        let dates = vec![
            ("core".to_owned(), at(93)),
            ("extra".to_owned(), at(99)),
            ("old".to_owned(), at(10)),
            ("ahead".to_owned(), at(150)),
            ("broken".to_owned(), None),
        ];
        let judged = judge(&dates, now);
        assert_eq!(judged.newest, at(99));
        assert_eq!(judged.stale, ["old"]);
        assert_eq!(judged.future, ["ahead"]);

        let fresh = judge(&dates.iter().take(2).cloned().collect::<Vec<_>>(), now);
        assert_eq!(fresh.warning(), "");
        assert_eq!(judge(&[], now), Judged::default());
    }

    #[test]
    fn the_summary_says_whether_the_disk_use_grows_or_shrinks() {
        let plain = |text: String| text.replace(['\u{2068}', '\u{2069}'], "");
        assert_eq!(
            plain(summary(2048, (1024, 3072))),
            "2.00 KiB to download · 2.00 KiB more on the disk"
        );
        assert_eq!(plain(summary(0, (3072, 1024))), "0 B to download · 2.00 KiB freed on the disk");
    }

    #[test]
    #[ignore = "reads the system of this machine"]
    fn each_update_is_under_the_repository_of_its_new_version() {
        let system = System::load().unwrap();
        let Found::Updates { groups, .. } = find(&system) else {
            panic!("the updates cannot be found")
        };
        for group in groups {
            let newest = system
                .repositories
                .iter()
                .find(|repository| repository.name == group.repository)
                .and_then(crate::system::Repository::newest)
                .unwrap();
            for update in &group.updates {
                assert!(system.local.get_str(&update.name).is_some());
                assert_eq!(newest.get_str(&update.name).unwrap().version().to_string(), update.to);
            }
        }
    }
}
