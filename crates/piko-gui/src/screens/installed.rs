//! The installed screen: every installed package, filtered by text and by kind, sorted by
//! name, by installed size or by install date, beside the details of the selected one.
//!
//! A row has a badge only when its package is an orphan or foreign: the filter tells the
//! explicit packages from the dependencies. With the orphans shown, a button marks each of them
//! to remove, as the button of a group does.

use std::collections::HashSet;
use std::sync::Arc;

use alpm_types::PackageInstallReason;
use piko_db::printable;
use piko_db::solve::{Universe, UniverseOptions, orphans};
use relm4::adw::prelude::*;
use relm4::{Component, ComponentParts, ComponentSender, adw, gtk};

use crate::accessible;
use crate::i18n::{self, tr};
use crate::package_list::{Badge, PackageKey, PackageList, PackageRow, Reason};
use crate::selection::{self, Kind};
use crate::side_pane::SidePane;
use crate::states::States;
use crate::system::{Loaded, System};

/// The installed screen.
#[derive(Debug)]
pub(crate) struct Installed {
    /// The system, once it is read.
    system: Option<Arc<System>>,
    /// The installed packages.
    list: PackageList,
    /// The list beside the details of the selected package.
    pane: SidePane,
    /// Each installed package, as read last.
    entries: Vec<Entry>,
    /// The order of the rows.
    sort: Sort,
    /// The kind of package the list keeps.
    reason: Reason,
}

/// How the rows are sorted.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Sort {
    /// By name.
    #[default]
    Name,
    /// The largest installed size first. The end of a row shows the size.
    Size,
    /// The latest install first. The end of a row shows the date.
    Date,
}

/// The sorts, in the order of the menu.
const SORTS: [Sort; 3] = [Sort::Name, Sort::Size, Sort::Date];

/// One installed package, with what sorts it.
#[derive(Clone, Debug)]
pub(crate) struct Entry {
    /// The row, whose detail is the size.
    row: PackageRow,
    /// The installed size in bytes; 0 when the `desc` cannot be read.
    size: u64,
    /// When it was installed, in seconds since the epoch; `None` when the `desc` cannot say.
    installed_on: Option<i64>,
    /// The install date, as the end of a row shows it.
    date: String,
}

/// What the installed screen is asked to do.
#[derive(Debug)]
pub(crate) enum InstalledInput {
    /// The system is read, or could not be.
    Loaded(Loaded),
    /// Keep the rows that hold this text.
    Filter(String),
    /// Keep the rows of this kind.
    Reason(Reason),
    /// Show every package of this kind: another screen asks for it. The text filter is
    /// cleared.
    ShowKind(Reason),
    /// Sort the rows this way.
    Sort(Sort),
    /// Mark each orphan to remove it.
    MarkOrphans,
    /// Show the details of a package.
    Open(PackageKey),
}

/// The installed packages, as a worker thread reads them.
#[derive(Debug)]
pub(crate) struct Found {
    /// Each package, in name order.
    entries: Vec<Entry>,
    /// Why the orphans cannot be found, when they cannot.
    orphans_unknown: Option<String>,
}

/// The widgets the screen changes.
#[derive(Debug)]
pub(crate) struct InstalledWidgets {
    /// The states of the screen.
    states: States,
    /// The text filter.
    entry: gtk::SearchEntry,
    /// The kind filter, whose toggles show their counts.
    toggles: adw::ToggleGroup,
    /// Why the orphans cannot be found.
    orphans_unknown: gtk::Label,
    /// The button that marks each orphan to remove it.
    mark_orphans: gtk::Button,
}

/// The kinds of the filter, each with the name of its toggle.
const REASONS: [(&str, Reason); 4] = [
    ("all", Reason::All),
    ("explicit", Reason::Explicit),
    ("orphan", Reason::Orphan),
    ("foreign", Reason::Foreign),
];

impl Component for Installed {
    type Input = InstalledInput;
    type Output = ();
    type Init = ();
    type Root = gtk::Box;
    type Widgets = InstalledWidgets;
    type CommandOutput = Found;

    fn init_root() -> Self::Root {
        gtk::Box::new(gtk::Orientation::Vertical, 0)
    }

    fn init(
        _init: Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let input = sender.input_sender().clone();
        let list = PackageList::new(move |key| input.emit(InstalledInput::Open(key)));

        let entry = gtk::SearchEntry::builder()
            .placeholder_text(tr!("gui-installed-filter"))
            .width_request(260)
            .build();
        let input = sender.input_sender().clone();
        entry.connect_search_changed(move |entry| {
            input.emit(InstalledInput::Filter(entry.text().to_string()));
        });
        // Enter in the field moves to the packages.
        let packages = list.view();
        entry.connect_activate(move |_| {
            packages.grab_focus();
        });
        // The names of the kinds are cut short when the window is narrower than their four
        // toggles.
        let toggles = adw::ToggleGroup::builder().can_shrink(true).build();
        for (name, reason) in REASONS {
            toggles.add(adw::Toggle::builder().name(name).label(label(reason, None)).build());
        }
        toggles.set_active_name(Some("all"));
        let input = sender.input_sender().clone();
        toggles.connect_active_name_notify(move |toggles| {
            let active = toggles.active_name();
            let reason = REASONS.iter().find(|(name, _)| active.as_deref() == Some(*name));
            input.emit(InstalledInput::Reason(reason.map_or(Reason::All, |(_, reason)| *reason)));
        });
        let sort = gtk::DropDown::from_strings(&[
            &tr!("gui-installed-sort-name"),
            &tr!("gui-installed-sort-size"),
            &tr!("gui-installed-sort-date"),
        ]);
        sort.set_valign(gtk::Align::Center);
        accessible::name(&sort, &tr!("gui-installed-sort"));
        let input = sender.input_sender().clone();
        sort.connect_selected_notify(move |sort| {
            let chosen = usize::try_from(sort.selected()).ok().and_then(|index| SORTS.get(index));
            input.emit(InstalledInput::Sort(chosen.copied().unwrap_or_default()));
        });
        let mark_orphans = gtk::Button::builder()
            .valign(gtk::Align::Center)
            .visible(false)
            .css_classes(["destructive-action"])
            .build();
        let input = sender.input_sender().clone();
        mark_orphans.connect_clicked(move |_| input.emit(InstalledInput::MarkOrphans));
        // The filters go under the field when the window is too narrow for both.
        let bar = adw::WrapBox::builder()
            .child_spacing(12)
            .line_spacing(8)
            .margin_top(12)
            .margin_bottom(12)
            .margin_start(16)
            .margin_end(16)
            .build();
        bar.append(&entry);
        bar.append(&toggles);
        bar.append(&sort);
        bar.append(&mark_orphans);
        let orphans_unknown = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .visible(false)
            .margin_bottom(12)
            .margin_start(16)
            .margin_end(16)
            .css_classes(["warning", "caption"])
            .build();

        let top = gtk::Box::new(gtk::Orientation::Vertical, 0);
        top.append(&bar);
        top.append(&orphans_unknown);
        top.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        let pane = SidePane::of_packages(&list, list.widget()).with_top(&top);
        let states = States::new(pane.widget(), "package-x-generic-symbolic");
        root.append(states.widget());
        ComponentParts {
            model: Self {
                system: None,
                list,
                pane,
                entries: Vec::new(),
                sort: Sort::Name,
                reason: Reason::All,
            },
            widgets: InstalledWidgets { states, entry, toggles, orphans_unknown, mark_orphans },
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
            InstalledInput::Loaded(Ok(system)) => {
                widgets.states.loading();
                self.pane.reload(&system);
                self.system = Some(Arc::clone(&system));
                sender.spawn_oneshot_command(move || find(&system));
            }
            InstalledInput::Loaded(Err(reason)) => widgets.states.unreadable(&reason),
            InstalledInput::Filter(text) => self.list.set_text(&text),
            InstalledInput::Reason(reason) => {
                self.reason = reason;
                self.list.set_reason(reason);
                self.show_mark_orphans(widgets);
            }
            // Each widget reports its change, which filters the list.
            InstalledInput::ShowKind(reason) => {
                widgets.entry.set_text("");
                let toggle = REASONS.iter().find(|(_, each)| *each == reason);
                widgets.toggles.set_active_name(toggle.map(|(name, _)| *name));
            }
            InstalledInput::Sort(sort) => {
                self.sort = sort;
                self.list.set_rows(rows(&self.entries, sort));
            }
            InstalledInput::MarkOrphans => selection::mark_all(&self.orphans(), Kind::Remove),
            InstalledInput::Open(key) => {
                if let Some(system) = &self.system {
                    self.pane.show(system, key);
                }
            }
        }
    }

    fn update_cmd_with_view(
        &mut self,
        widgets: &mut Self::Widgets,
        found: Self::CommandOutput,
        _sender: ComponentSender<Self>,
        _root: &Self::Root,
    ) {
        if found.entries.is_empty() {
            widgets.states.empty(&tr!("gui-installed-none"), None);
            return;
        }
        for (name, reason) in REASONS {
            let count = found.entries.iter().filter(|entry| reason.keeps(&entry.row)).count();
            if let Some(toggle) = widgets.toggles.toggle_by_name(name) {
                toggle.set_label(Some(&label(reason, Some(count))));
            }
        }
        widgets.orphans_unknown.set_visible(found.orphans_unknown.is_some());
        if let Some(reason) = &found.orphans_unknown {
            widgets
                .orphans_unknown
                .set_label(&tr!("gui-installed-orphans-unknown", reason = reason.as_str()));
        }
        self.entries = found.entries;
        self.list.set_rows(rows(&self.entries, self.sort));
        self.show_mark_orphans(widgets);
        widgets.states.content();
    }
}

impl Installed {
    /// The name of each orphan.
    fn orphans(&self) -> Vec<String> {
        self.entries
            .iter()
            .filter(|entry| entry.row.orphan)
            .map(|entry| entry.row.name.clone())
            .collect()
    }

    /// Shows the button that marks the orphans while the list keeps them, and names their
    /// count.
    fn show_mark_orphans(&self, widgets: &InstalledWidgets) {
        let count = self.entries.iter().filter(|entry| entry.row.orphan).count();
        widgets.mark_orphans.set_visible(self.reason == Reason::Orphan && count > 0);
        widgets.mark_orphans.set_label(&tr!("gui-installed-mark-orphans", count = count));
    }
}

/// How many packages of each kind are installed.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Kinds {
    /// Every installed package.
    pub(crate) all: usize,
    /// The packages installed explicitly.
    pub(crate) explicit: usize,
    /// The packages in no configured repository.
    pub(crate) foreign: usize,
    /// The orphans.
    pub(crate) orphans: usize,
    /// The installed size of the orphans together, in bytes.
    pub(crate) orphans_size: u64,
    /// Why the orphans cannot be found, when they cannot.
    pub(crate) orphans_unknown: Option<String>,
}

/// The installed packages of `system`, counted by the rule the filter of the screen uses.
pub(crate) fn kinds(system: &System) -> Kinds {
    count(&find(system))
}

/// The packages of `found`, counted by kind.
fn count(found: &Found) -> Kinds {
    let count =
        |reason: Reason| found.entries.iter().filter(|entry| reason.keeps(&entry.row)).count();
    Kinds {
        all: count(Reason::All),
        explicit: count(Reason::Explicit),
        foreign: count(Reason::Foreign),
        orphans: count(Reason::Orphan),
        orphans_size: found
            .entries
            .iter()
            .filter(|entry| Reason::Orphan.keeps(&entry.row))
            .map(|entry| entry.size)
            .fold(0_u64, u64::saturating_add),
        orphans_unknown: found.orphans_unknown.clone(),
    }
}

/// The rows of `entries`, sorted by `sort`. A sort by date shows the date at the end of each
/// row, in place of the size. Each sort ends by name, so two equal sizes keep one order.
fn rows(entries: &[Entry], sort: Sort) -> Vec<PackageRow> {
    let mut sorted: Vec<&Entry> = entries.iter().collect();
    match sort {
        Sort::Name => sorted.sort_by(|left, right| left.row.name.cmp(&right.row.name)),
        Sort::Size => sorted.sort_by(|left, right| {
            right.size.cmp(&left.size).then_with(|| left.row.name.cmp(&right.row.name))
        }),
        Sort::Date => sorted.sort_by(|left, right| {
            right
                .installed_on
                .cmp(&left.installed_on)
                .then_with(|| left.row.name.cmp(&right.row.name))
        }),
    }
    sorted
        .into_iter()
        .enumerate()
        .map(|(order, entry)| {
            let mut row = entry.row.clone();
            row.order = order;
            if sort == Sort::Date {
                row.detail.clone_from(&entry.date);
            }
            row
        })
        .collect()
}

/// The install date of `epoch`, in the short form of the language.
fn short_date(epoch: Option<i64>) -> String {
    epoch
        .and_then(|epoch| gtk::glib::DateTime::from_unix_local(epoch).ok())
        .and_then(|time| time.format("%x").ok())
        .map(|text| text.to_string())
        .unwrap_or_default()
}

/// The label of a toggle, with its count once the packages are read.
fn label(reason: Reason, count: Option<usize>) -> String {
    let Some(count) = count else {
        return match reason {
            Reason::All => tr!("gui-installed-all"),
            Reason::Explicit => tr!("gui-installed-explicit"),
            Reason::Orphan => tr!("gui-installed-orphan"),
            Reason::Foreign => tr!("gui-installed-foreign"),
        };
    };
    match reason {
        Reason::All => tr!("gui-installed-all-count", count = count),
        Reason::Explicit => tr!("gui-installed-explicit-count", count = count),
        Reason::Orphan => tr!("gui-installed-orphan-count", count = count),
        Reason::Foreign => tr!("gui-installed-foreign-count", count = count),
    }
}

/// The badge of a row: orphan, then foreign, and nothing for the others. About a thousand
/// rows are dependencies, and a badge on each would say nothing the filter does not.
fn badge(orphan: bool, foreign: bool) -> Option<Badge> {
    if orphan {
        return Some(Badge { text: tr!("gui-badge-orphan"), style: "warning" });
    }
    foreign.then(|| Badge { text: tr!("gui-badge-foreign"), style: "purple" })
}

/// An entry for each installed package, in name order. A package whose `desc` cannot be read
/// keeps its row, with the reason as its description.
///
/// The orphans are [`piko_db::solve::orphans`] over the installed set alone, as
/// `piko list --orphans` finds them (`pacman -Qdt`). The foreign packages are
/// [`piko_db::local::LocalDatabase::foreign`] over the repositories that opened (`pacman -Qm`).
fn find(system: &System) -> Found {
    let (orphaned, orphans_unknown) =
        match Universe::build(&system.local, [], UniverseOptions::new()) {
            Ok(universe) => (
                orphans(&universe)
                    .into_iter()
                    .filter_map(|id| universe.get(id))
                    .map(|solvable| solvable.name().to_string())
                    .collect::<HashSet<String>>(),
                None,
            ),
            Err(error) => (HashSet::new(), Some(i18n::localized(&error))),
        };
    let foreign: HashSet<String> = system
        .local
        .foreign(system.databases())
        .into_iter()
        .map(|package| package.name().to_string())
        .collect();
    let entries = system
        .local
        .iter()
        .enumerate()
        .map(|(order, package)| {
            let name = package.name().to_string();
            let read = package.desc().and_then(|desc| Ok((desc, package.eager()?)));
            let (description, size, installed_on, explicit) = match &read {
                Ok((desc, eager)) => (
                    printable(desc.description()),
                    eager.installed_size(),
                    desc.install_date().ok(),
                    Some(eager.install_reason() == PackageInstallReason::Explicit),
                ),
                Err(error) => (i18n::localized(&**error), 0, None, None),
            };
            let orphan = orphaned.contains(&name);
            let foreign = foreign.contains(&name);
            let row = PackageRow {
                order,
                key: PackageKey::Installed(name.clone()),
                name,
                version: package.version().to_string(),
                description,
                detail: if read.is_ok() { i18n::size(size) } else { String::new() },
                badge: badge(orphan, foreign),
                explicit,
                orphan,
                foreign,
                installed: true,
                repository: None,
                held: None,
            };
            Entry { row, size, installed_on, date: short_date(installed_on) }
        })
        .collect();
    Found { entries, orphans_unknown }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;

    #[test]
    fn only_an_orphan_or_a_foreign_package_has_a_badge() {
        let style = |orphan, foreign| badge(orphan, foreign).map(|b| b.style);
        assert_eq!(style(true, false), Some("warning"));
        assert_eq!(style(true, true), Some("warning"));
        assert_eq!(style(false, true), Some("purple"));
        assert_eq!(style(false, false), None);
    }

    /// An entry of `name`, `size` bytes, installed at `installed_on`.
    fn entry(name: &str, size: u64, installed_on: Option<i64>) -> Entry {
        let row = PackageRow {
            order: 0,
            key: PackageKey::Installed(name.to_owned()),
            name: name.to_owned(),
            version: "1-1".to_owned(),
            description: String::new(),
            detail: format!("{size} B"),
            badge: None,
            explicit: Some(true),
            orphan: false,
            foreign: false,
            installed: true,
            repository: None,
            held: None,
        };
        Entry { row, size, installed_on, date: format!("day {installed_on:?}") }
    }

    #[test]
    fn each_sort_orders_the_rows_and_ends_by_name() {
        let entries = [
            entry("b", 10, Some(100)),
            entry("a", 30, Some(100)),
            entry("c", 30, Some(300)),
            entry("d", 20, None),
        ];
        let names = |sort| -> Vec<String> {
            rows(&entries, sort).into_iter().map(|row| row.name).collect()
        };
        assert_eq!(names(Sort::Name), ["a", "b", "c", "d"]);
        assert_eq!(names(Sort::Size), ["a", "c", "d", "b"]);
        assert_eq!(names(Sort::Date), ["c", "a", "b", "d"]);
        let sorted = rows(&entries, Sort::Date);
        assert!(sorted.windows(2).all(|pair| pair.first() < pair.last()));
    }

    #[test]
    fn a_sort_by_date_shows_the_date_in_place_of_the_size() {
        let entries = [entry("a", 30, Some(100))];
        let detail = |sort| rows(&entries, sort).first().map(|row| row.detail.clone());
        assert_eq!(detail(Sort::Name).as_deref(), Some("30 B"));
        assert_eq!(detail(Sort::Size).as_deref(), Some("30 B"));
        assert_eq!(detail(Sort::Date).as_deref(), Some("day Some(100)"));
    }

    #[test]
    #[ignore = "reads the system of this machine"]
    fn each_installed_package_has_a_row_with_its_reason() {
        let system = System::load().unwrap();
        let found = find(&system);
        assert_eq!(found.orphans_unknown, None);
        let rows: Vec<PackageRow> = found.entries.into_iter().map(|entry| entry.row).collect();
        assert_eq!(rows.len(), system.local.iter().count());
        assert!(rows.iter().all(|row| row.explicit.is_some()), "a desc could not be read");
        assert!(rows.iter().any(|row| row.explicit == Some(true)));
        assert!(rows.iter().any(|row| row.explicit == Some(false)));
        // An orphan is installed as a dependency, by definition.
        assert!(rows.iter().filter(|row| row.orphan).all(|row| row.explicit == Some(false)));
        let foreign = system.local.foreign(system.databases()).len();
        assert_eq!(rows.iter().filter(|row| row.foreign).count(), foreign);
    }
}
