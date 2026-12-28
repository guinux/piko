//! The search screen: the installed packages and the repository packages that match a query,
//! beside the details of the selected one.
//!
//! The search field and the button that shows the filters sit in the header bar of the window,
//! which takes them from [`Search::header`].

use std::sync::Arc;

use piko_db::printable;
use piko_db::search::{Placement, Relevance, compare, hide_installed};
use relm4::adw::prelude::*;
use relm4::{Component, ComponentParts, ComponentSender, adw, gtk};

use crate::accessible;
use crate::i18n::tr;
use crate::package_list::{Badge, PackageKey, PackageList, PackageRow};
use crate::side_pane::SidePane;
use crate::states::States;
use crate::system::{Loaded, System};

#[derive(Debug)]
pub(crate) struct Search {
    /// The system, once it is read.
    system: Option<Arc<System>>,
    /// The results.
    list: PackageList,
    /// The number of the last search asked for. A result of an older search is dropped.
    generation: u64,
    /// The name of the repository whose results the filters keep, or `None` for every one.
    repository: Option<String>,
    /// The results beside the details of the selected one.
    pane: SidePane,
    entry: gtk::SearchEntry,
    filters: gtk::ToggleButton,
}

impl Search {
    /// The search field and the filter button, for the header bar of the window.
    pub(crate) fn header(&self) -> (gtk::SearchEntry, gtk::ToggleButton) {
        (self.entry.clone(), self.filters.clone())
    }
}

#[derive(Debug)]
pub(crate) enum SearchInput {
    /// The system is read, or could not be.
    Loaded(Loaded),
    /// Search for this text.
    Query(String),
    Open(PackageKey),
    /// Keep the results of the repository at this index, or every result.
    Repository(Option<usize>),
    /// Keep only the installed packages, or every result.
    InstalledOnly(bool),
}

/// The results of one search, with its number.
#[derive(Debug)]
pub(crate) struct Results {
    generation: u64,
    /// The rows, most relevant first.
    rows: Vec<PackageRow>,
}

#[derive(Debug)]
pub(crate) struct SearchWidgets {
    /// The states of the results column.
    states: States,
    /// The repository filters, built once the system is read.
    chips: adw::WrapBox,
    /// How many results the filters keep.
    count: gtk::Label,
}

impl Component for Search {
    type Input = SearchInput;
    type Output = ();
    type Init = ();
    type Root = gtk::Box;
    type Widgets = SearchWidgets;
    type CommandOutput = Results;

    fn init_root() -> Self::Root {
        gtk::Box::new(gtk::Orientation::Vertical, 0)
    }

    fn init(
        _init: Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let input = sender.input_sender().clone();
        let list = PackageList::new(move |key| input.emit(SearchInput::Open(key)));

        let entry = gtk::SearchEntry::builder()
            .placeholder_text(tr!("gui-search-placeholder"))
            .hexpand(true)
            .build();
        let input = sender.input_sender().clone();
        entry.connect_search_changed(move |entry| {
            input.emit(SearchInput::Query(entry.text().to_string()));
        });
        // Enter in the field moves to the results, and the arrow keys then move between them.
        let results = list.view();
        entry.connect_activate(move |_| {
            results.grab_focus();
        });
        let filters =
            gtk::ToggleButton::builder().icon_name("funnel-symbolic").active(true).build();
        accessible::name(&filters, &tr!("gui-search-filters"));

        let chips = adw::WrapBox::builder().child_spacing(8).line_spacing(8).build();
        let installed = gtk::CheckButton::builder().label(tr!("gui-search-installed-only")).build();
        let input = sender.input_sender().clone();
        installed.connect_toggled(move |check| {
            input.emit(SearchInput::InstalledOnly(check.is_active()));
        });
        let count = gtk::Label::builder()
            .hexpand(true)
            .xalign(1.0)
            .css_classes(["dim-label", "caption"])
            .build();
        // The filters take more than one line when the window is too narrow for them.
        let bar = adw::WrapBox::builder()
            .child_spacing(8)
            .line_spacing(8)
            .margin_top(4)
            .margin_bottom(12)
            .margin_start(16)
            .margin_end(16)
            .build();
        bar.append(&chips);
        bar.append(&gtk::Separator::new(gtk::Orientation::Vertical));
        bar.append(&installed);
        bar.append(&count);
        let revealer = gtk::Revealer::builder().child(&bar).reveal_child(true).build();
        filters.bind_property("active", &revealer, "reveal-child").sync_create().build();

        let states = States::new(list.widget(), "system-search-symbolic");
        let top = gtk::Box::new(gtk::Orientation::Vertical, 0);
        top.append(&revealer);
        top.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        let pane = SidePane::of_packages(&list, states.widget()).with_top(&top);

        root.append(pane.widget());
        ComponentParts {
            model: Self {
                system: None,
                list,
                generation: 0,
                repository: None,
                pane,
                entry,
                filters,
            },
            widgets: SearchWidgets { states, chips, count },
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
            SearchInput::Loaded(Ok(system)) => {
                // The filter stays on its repository, which can have another index now.
                let repositories = system
                    .repositories
                    .iter()
                    .map(|repository| (repository.name.as_str(), repository.database.is_ok()));
                let repository = kept_repository(self.repository.as_deref(), repositories);
                self.set_repository(&system, repository);
                fill_chips(&widgets.chips, &system, repository, &sender);
                self.pane.reload(&system);
                self.system = Some(system);
                // The system is read again after a transaction: the query runs again over it.
                let query = self.entry.text();
                if query.trim().is_empty() {
                    start(&widgets.states);
                } else {
                    sender.input(SearchInput::Query(query.to_string()));
                }
            }
            SearchInput::Loaded(Err(reason)) => widgets.states.unreadable(&reason),
            SearchInput::Query(query) => {
                let Some(system) = self.system.clone() else { return };
                self.generation = self.generation.wrapping_add(1);
                if query.trim().is_empty() {
                    start(&widgets.states);
                    widgets.count.set_label("");
                    self.pane.hide();
                    return;
                }
                widgets.states.loading();
                let generation = self.generation;
                sender.spawn_oneshot_command(move || Results {
                    generation,
                    rows: search(&system, &query),
                });
            }
            SearchInput::Open(key) => {
                if let Some(system) = &self.system {
                    self.pane.show(system, key);
                }
            }
            SearchInput::Repository(repository) => {
                if let Some(system) = self.system.clone() {
                    self.set_repository(&system, repository);
                }
                self.show(widgets);
            }
            SearchInput::InstalledOnly(installed) => {
                self.list.set_installed_only(installed);
                self.show(widgets);
            }
        }
    }

    fn update_cmd_with_view(
        &mut self,
        widgets: &mut Self::Widgets,
        results: Self::CommandOutput,
        _sender: ComponentSender<Self>,
        _root: &Self::Root,
    ) {
        if results.generation != self.generation {
            return;
        }
        self.list.set_rows(results.rows);
        self.show(widgets);
    }
}

impl Search {
    /// Keeps the results of the repository of `system` at this index, or every result.
    fn set_repository(&mut self, system: &System, repository: Option<usize>) {
        self.repository = repository
            .and_then(|index| system.repositories.get(index))
            .map(|repository| repository.name.clone());
        self.list.set_repository(repository);
    }

    /// Shows the results the filters keep. The details stay as they are until another result
    /// is selected.
    fn show(&self, widgets: &SearchWidgets) {
        widgets.count.set_label(&tr!("gui-search-count", count = self.list.visible()));
        self.list.show_in(&widgets.states);
    }
}

/// The state before a search: an invitation to type.
fn start(states: &States) {
    states.empty(&tr!("gui-search-start"), None);
}

/// A filter chip for every repository, after the one that keeps them all. The chip of the
/// repository at index `kept` is on, or the first one for `None`.
fn fill_chips(
    chips: &adw::WrapBox,
    system: &System,
    kept: Option<usize>,
    sender: &ComponentSender<Search>,
) {
    while let Some(child) = chips.first_child() {
        chips.remove(&child);
    }
    let all = gtk::ToggleButton::builder()
        .label(tr!("gui-search-all-repositories"))
        .active(kept.is_none())
        .css_classes(["chip"])
        .build();
    let input = sender.input_sender().clone();
    all.connect_toggled(move |chip| {
        if chip.is_active() {
            input.emit(SearchInput::Repository(None));
        }
    });
    chips.append(&all);
    for (index, repository) in system.repositories.iter().enumerate() {
        let chip = gtk::ToggleButton::builder()
            .label(&repository.name)
            .group(&all)
            .active(kept == Some(index))
            .sensitive(repository.database.is_ok())
            .css_classes(["chip"])
            .build();
        let input = sender.input_sender().clone();
        chip.connect_toggled(move |chip| {
            if chip.is_active() {
                input.emit(SearchInput::Repository(Some(index)));
            }
        });
        chips.append(&chip);
    }
}

/// The index of the repository named `kept` in `repositories`, each with whether its database can
/// be read. A repository with no chip to turn off is not kept.
fn kept_repository<'a>(
    kept: Option<&str>,
    mut repositories: impl Iterator<Item = (&'a str, bool)>,
) -> Option<usize> {
    let kept = kept?;
    repositories.position(|(name, usable)| usable && name == kept)
}

/// What [`compare`] orders a hit by. An installed package with no repository counts as the
/// first one: no repository hit has its name.
fn placement((relevance, row): &(Relevance, PackageRow)) -> Placement<'_> {
    Placement {
        relevance: *relevance,
        installed: row.installed,
        name: &row.name,
        repository: row.repository.unwrap_or(0),
    }
}

/// The packages that match every word of `query`, most relevant first: the installed packages,
/// and the repository packages that are not installed, in the order of
/// `piko_db::search::compare`. An installed package is filed under the first repository that
/// has its name.
fn search(system: &System, query: &str) -> Vec<PackageRow> {
    let terms: Vec<&str> = query.split_whitespace().collect();
    let installable = system.installable();
    let mut hits: Vec<(Relevance, PackageRow)> = Vec::new();
    for (package, kind) in system.local.search(terms.iter().copied()) {
        let repository = system.repositories.iter().position(|repository| {
            repository
                .database
                .as_ref()
                .is_ok_and(|database| database.get(package.name()).is_some())
        });
        hits.push((
            kind,
            PackageRow {
                order: 0,
                key: PackageKey::Installed(package.name().to_string()),
                name: package.name().to_string(),
                version: package.version().to_string(),
                description: package
                    .desc()
                    .map(|desc| printable(desc.description()))
                    .unwrap_or_default(),
                detail: repository
                    .and_then(|index| system.repositories.get(index))
                    .map(|repository| repository.name.clone())
                    .unwrap_or_default(),
                badge: Some(Badge { text: tr!("gui-badge-installed"), style: "success" }),
                explicit: None,
                orphan: false,
                foreign: false,
                installed: true,
                repository,
                held: None,
            },
        ));
    }
    for (index, repository) in system.repositories.iter().enumerate() {
        let Ok(database) = &repository.database else { continue };
        for (package, kind) in hide_installed(database.search(terms.iter().copied()), &system.local)
        {
            hits.push((
                kind,
                PackageRow {
                    order: 0,
                    key: PackageKey::Repository(index, package.name().to_string()),
                    name: package.name().to_string(),
                    version: package.version().to_string(),
                    description: package
                        .desc()
                        .map(|desc| printable(desc.description()))
                        .unwrap_or_default(),
                    detail: repository.name.clone(),
                    badge: None,
                    explicit: None,
                    orphan: false,
                    foreign: false,
                    installed: false,
                    repository: Some(index),
                    held: installable.held(package.name()),
                },
            ));
        }
    }
    hits.sort_by(|left, right| compare(&placement(left), &placement(right)));
    hits.into_iter().enumerate().map(|(order, (_, row))| PackageRow { order, ..row }).collect()
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;

    /// The chips are built again at each read of the system, and the filter follows its
    /// repository by name.
    #[test]
    fn the_filter_stays_on_its_repository_when_the_system_is_read_again() {
        let kept = |name, repositories: &[(&'static str, bool)]| {
            kept_repository(name, repositories.iter().copied())
        };
        assert_eq!(kept(Some("extra"), &[("core", true), ("extra", true)]), Some(1));
        assert_eq!(kept(Some("extra"), &[("extra", true), ("core", true)]), Some(0));
        assert_eq!(kept(Some("extra"), &[("core", true), ("extra", false)]), None);
        assert_eq!(kept(Some("extra"), &[("core", true)]), None);
        assert_eq!(kept(None, &[("core", true)]), None);
    }

    #[test]
    #[ignore = "reads the system of this machine"]
    fn an_installed_package_comes_first_and_once() {
        let system = System::load().unwrap();
        let rows = search(&system, "bash");
        let first = rows.first().unwrap();
        assert_eq!(first.key, PackageKey::Installed("bash".to_owned()));
        assert_eq!(rows.iter().filter(|row| row.name == "bash").count(), 1);
        assert!(rows.iter().any(|row| matches!(row.key, PackageKey::Repository(..))));
        assert!(rows.windows(2).all(|pair| pair.first() < pair.last()));
        assert!(first.installed && first.repository.is_some());
    }

    #[test]
    #[ignore = "reads the system of this machine"]
    fn every_word_must_match() {
        let system = System::load().unwrap();
        assert!(search(&system, "bash zzzz-no-such-word").is_empty());
    }
}
