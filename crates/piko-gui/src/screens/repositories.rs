//! The repositories screen: each repository `pacman.conf` registers, and the packages of one,
//! sorted by name, by installed size, or with the installed ones first.

use std::sync::Arc;

use piko_db::printable;
use relm4::adw::prelude::*;
use relm4::{Component, ComponentParts, ComponentSender, adw, gtk};

use crate::accessible;
use crate::i18n::{self, tr};
use crate::package_list::{Badge, PackageKey, PackageList, PackageRow};
use crate::side_pane::SidePane;
use crate::sort::{self, Sort, Sortable};
use crate::states::States;
use crate::system::{Loaded, System};

/// The name of the page that lists the repositories.
const LIST: &str = "list";
/// The name of the page that lists the packages of one repository.
const PACKAGES: &str = "packages";

/// The sorts of the packages, in the order of the menu.
const SORTS: [Sort; 3] = [Sort::Name, Sort::Size, Sort::Installed];

#[derive(Debug)]
pub(crate) struct Repositories {
    /// The system, once it is read.
    system: Option<Arc<System>>,
    /// The name of the repository whose packages show, if they do.
    open: Option<String>,
    /// The number of the last list of packages asked for. A list asked for earlier is dropped.
    generation: u64,
    /// The packages of the repository that is open.
    list: PackageList,
    /// Those packages, as read last, in name order.
    packages: Vec<Sortable>,
    /// The order of the rows, which stays from one repository to the next.
    sort: Sort,
    /// Those packages, beside the details of the selected one.
    pane: SidePane,
}

/// The packages of one repository, with the number of the request that asked for them.
#[derive(Debug)]
pub(crate) struct Listed {
    generation: u64,
    packages: Vec<Sortable>,
}

#[derive(Debug)]
pub(crate) enum RepositoriesInput {
    /// The system is read, or could not be.
    Loaded(Loaded),
    /// Show the packages of the repository at this index.
    Browse(usize),
    /// Show the list of the repositories again.
    Back,
    /// Keep the packages that hold this text.
    Filter(String),
    /// Sort the packages this way.
    Sort(Sort),
    Open(PackageKey),
}

#[derive(Debug)]
pub(crate) struct RepositoriesWidgets {
    states: States,
    /// The two pages: the repositories, and the packages of one.
    pages: gtk::Stack,
    /// The group that holds the rows of the repositories.
    group: adw::PreferencesGroup,
    /// The rows of the repositories, removed before the system is shown again.
    rows: Vec<adw::ActionRow>,
    /// The name of the repository that is open.
    title: gtk::Label,
    /// How many packages it has.
    subtitle: gtk::Label,
    /// The text filter of its packages.
    entry: gtk::SearchEntry,
    /// The states of the list of its packages.
    packages: States,
}

impl Component for Repositories {
    type Input = RepositoriesInput;
    type Output = ();
    type Init = ();
    type Root = gtk::Box;
    type Widgets = RepositoriesWidgets;
    type CommandOutput = Listed;

    fn init_root() -> Self::Root {
        gtk::Box::new(gtk::Orientation::Vertical, 0)
    }

    fn init(
        _init: Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let input = sender.input_sender().clone();
        let list = PackageList::new(move |key| input.emit(RepositoriesInput::Open(key)));

        let group = adw::PreferencesGroup::builder().title(tr!("gui-repositories-title")).build();
        let page = adw::PreferencesPage::new();
        page.add(&group);

        // The filter and the sort go under the name when the window is too narrow for the three.
        let bar = adw::WrapBox::builder()
            .child_spacing(12)
            .line_spacing(8)
            .margin_top(12)
            .margin_bottom(6)
            .margin_start(12)
            .margin_end(18)
            .build();
        let back =
            gtk::Button::builder().icon_name("go-previous-symbolic").css_classes(["flat"]).build();
        accessible::name(&back, &tr!("gui-repositories-back"));
        let input = sender.input_sender().clone();
        back.connect_clicked(move |_| input.emit(RepositoriesInput::Back));
        let heading = gtk::Box::builder().orientation(gtk::Orientation::Vertical).build();
        let title = gtk::Label::builder().xalign(0.0).css_classes(["heading"]).build();
        let subtitle =
            gtk::Label::builder().xalign(0.0).css_classes(["dim-label", "caption"]).build();
        heading.append(&title);
        heading.append(&subtitle);
        let entry = gtk::SearchEntry::builder()
            .placeholder_text(tr!("gui-repositories-filter"))
            .width_request(260)
            .build();
        let input = sender.input_sender().clone();
        entry.connect_search_changed(move |entry| {
            input.emit(RepositoriesInput::Filter(entry.text().to_string()));
        });
        // Enter in the field moves to the packages.
        let packages = list.view();
        entry.connect_activate(move |_| {
            packages.grab_focus();
        });
        let input = sender.input_sender().clone();
        let sort = sort::menu(SORTS.map(|sort| (sort.label(), sort)), move |sort| {
            input.emit(RepositoriesInput::Sort(sort));
        });
        let name = gtk::Box::builder().spacing(12).build();
        name.append(&back);
        name.append(&heading);
        bar.append(&name);
        bar.append(&entry);
        bar.append(&sort);
        let packages = States::new(list.widget(), "package-x-generic-symbolic");
        let browse = gtk::Box::new(gtk::Orientation::Vertical, 0);
        browse.append(&bar);
        browse.append(packages.widget());
        let pane = SidePane::of_packages(&list, &browse);

        let pages =
            gtk::Stack::builder().transition_type(gtk::StackTransitionType::SlideLeftRight).build();
        pages.add_named(&page, Some(LIST));
        pages.add_named(pane.widget(), Some(PACKAGES));
        let states = States::new(&pages, "network-server-symbolic");
        root.append(states.widget());
        let widgets = RepositoriesWidgets {
            states,
            pages,
            group,
            rows: Vec::new(),
            title,
            subtitle,
            entry,
            packages,
        };
        ComponentParts {
            model: Self {
                system: None,
                open: None,
                generation: 0,
                list,
                packages: Vec::new(),
                sort: Sort::Name,
                pane,
            },
            widgets,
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
            RepositoriesInput::Loaded(Ok(system)) => {
                for row in widgets.rows.drain(..) {
                    widgets.group.remove(&row);
                }
                widgets.rows = fill(&widgets.group, &system, &sender);
                if system.repositories.is_empty() {
                    widgets.states.empty(&tr!("gui-repositories-none"), None);
                } else {
                    widgets.states.content();
                }
                self.pane.reload(&system);
                self.system = Some(Arc::clone(&system));
                // The repository that is open shows its packages as the system is now, with the
                // same filter. A repository that no longer opens is gone, and the list shows
                // again.
                let open = self.open.as_ref().and_then(|name| {
                    system
                        .repositories
                        .iter()
                        .position(|each| each.name == *name && each.database.is_ok())
                });
                match open {
                    Some(index) => self.list_packages(index, &sender),
                    None => {
                        self.open = None;
                        widgets.pages.set_visible_child_name(LIST);
                    }
                }
            }
            RepositoriesInput::Loaded(Err(reason)) => widgets.states.unreadable(&reason),
            RepositoriesInput::Browse(index) => {
                let Some(system) = self.system.clone() else { return };
                let Some(repository) = system.repositories.get(index) else { return };
                self.open = Some(repository.name.clone());
                self.pane.hide();
                widgets.title.set_label(&repository.name);
                widgets.subtitle.set_label("");
                widgets.entry.set_text("");
                // The filter, cleared above, reports its change while the packages are read.
                self.packages.clear();
                widgets.packages.loading();
                widgets.pages.set_visible_child_name(PACKAGES);
                self.list_packages(index, &sender);
            }
            RepositoriesInput::Back => {
                self.open = None;
                widgets.pages.set_visible_child_name(LIST);
            }
            RepositoriesInput::Filter(text) => {
                self.list.set_text(&text);
                if !self.packages.is_empty() {
                    self.list.show_in(&widgets.packages);
                }
            }
            RepositoriesInput::Sort(sort) => {
                self.sort = sort;
                self.list.set_rows(sort::rows(&self.packages, sort));
            }
            RepositoriesInput::Open(key) => {
                if let Some(system) = &self.system {
                    self.pane.show(system, key);
                }
            }
        }
    }

    fn update_cmd_with_view(
        &mut self,
        widgets: &mut Self::Widgets,
        listed: Self::CommandOutput,
        _sender: ComponentSender<Self>,
        _root: &Self::Root,
    ) {
        if listed.generation != self.generation {
            return;
        }
        self.packages = listed.packages;
        let count = self.packages.len();
        widgets.subtitle.set_label(&tr!("gui-repositories-packages", count = count));
        if self.packages.is_empty() {
            widgets.packages.empty(&tr!("gui-repositories-empty"), None);
        } else {
            self.list.set_rows(sort::rows(&self.packages, self.sort));
            self.list.show_in(&widgets.packages);
        }
    }
}

impl Repositories {
    /// Reads the packages of the repository at `index` on a worker thread, as a new request.
    fn list_packages(&mut self, index: usize, sender: &ComponentSender<Self>) {
        let Some(system) = self.system.clone() else { return };
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        sender.spawn_oneshot_command(move || Listed {
            generation,
            packages: packages(&system, index),
        });
    }
}

/// Adds a row for each repository of `system` to `group`, and returns the rows. A repository
/// that opened can be browsed; one that did not says why.
fn fill(
    group: &adw::PreferencesGroup,
    system: &System,
    sender: &ComponentSender<Repositories>,
) -> Vec<adw::ActionRow> {
    let mut rows = Vec::with_capacity(system.repositories.len());
    for (index, repository) in system.repositories.iter().enumerate() {
        let row = adw::ActionRow::builder().use_markup(false).title(&repository.name).build();
        match &repository.database {
            Ok(database) => {
                row.set_subtitle(&tr!(
                    "gui-repositories-summary",
                    packages = database.len(),
                    servers = repository.servers
                ));
                row.set_activatable(true);
                row.add_suffix(&accessible::icon("go-next-symbolic"));
                let input = sender.input_sender().clone();
                row.connect_activated(move |_| input.emit(RepositoriesInput::Browse(index)));
            }
            Err(reason) => {
                row.set_subtitle(reason);
                row.add_css_class("error");
            }
        }
        group.add(&row);
        rows.push(row);
    }
    rows
}

/// Each package of the repository at `index`, in name order, marked when it is installed.
fn packages(system: &System, index: usize) -> Vec<Sortable> {
    let Some(database) = system.database(index) else { return Vec::new() };
    let installable = system.installable();
    let mut packages: Vec<Sortable> = database
        .iter()
        .map(|package| {
            let installed = system.local.get(package.name()).is_some();
            let size = package.installed_size();
            let row = PackageRow {
                order: 0,
                key: PackageKey::Repository(index, package.name().to_string()),
                name: package.name().to_string(),
                version: package.version().to_string(),
                description: package
                    .desc()
                    .map(|desc| printable(desc.description()))
                    .unwrap_or_default(),
                detail: i18n::size(size),
                badge: installed
                    .then(|| Badge { text: tr!("gui-badge-installed"), style: "success" }),
                explicit: None,
                orphan: false,
                foreign: false,
                installed,
                repository: Some(index),
                held: if installed { None } else { installable.held(package.name()) },
            };
            Sortable { row, size }
        })
        .collect();
    packages.sort_by(|left, right| left.row.name.cmp(&right.row.name));
    packages
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;

    #[test]
    #[ignore = "reads the system of this machine"]
    fn a_repository_lists_each_of_its_packages_in_name_order() {
        let system = System::load().unwrap();
        let (index, database) = system
            .repositories
            .iter()
            .enumerate()
            .find_map(|(index, each)| each.database.as_ref().ok().map(|db| (index, db)))
            .unwrap();
        let rows = sort::rows(&packages(&system, index), Sort::Name);
        assert_eq!(rows.len(), database.len());
        assert!(
            rows.windows(2)
                .all(|pair| pair.first().map(|row| &row.name) < pair.last().map(|row| &row.name))
        );
        assert!(rows.iter().any(|row| row.badge.is_some()), "no package of it is installed");
    }
}
