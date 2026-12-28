//! The groups screen: each group the packages of the repositories carry, and the members of one.
//!
//! The groups are `piko_db::groups::repo_group_index`, the index `pacman -Sg` lists. The screen
//! only shows it: a group comes in name order, and its members in name order until the user
//! chooses another sort, a package that two repositories carry once for each, in priority order.
//!
//! The buttons of a group mark its members one by one, as the check boxes do: "Install the
//! group" each member that is not installed and that `pacman.conf` does not hold back
//! (`Installable::held`), "Remove the group" each installed member. A removal of the group
//! name removes the same packages. An install of the group name would ask which members to
//! install, and is not what the buttons do.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use piko_db::groups::repo_group_index;
use piko_db::local::LocalDatabase;
use piko_db::printable;
use piko_db::repo::{RepoDatabase, RepoPackage};
use relm4::adw::prelude::*;
use relm4::{Component, ComponentParts, ComponentSender, adw, gtk};

use crate::accessible;
use crate::i18n::tr;
use crate::package_list::{Badge, PackageKey, PackageList, PackageRow};
use crate::selection::{self, Kind};
use crate::side_pane::SidePane;
use crate::sort::{self, Sort, Sortable};
use crate::states::States;
use crate::system::{Installable, Loaded, Reads, System};
use crate::widgets::boxed_list;

/// The name of the page that lists the groups.
const LIST: &str = "list";
/// The name of the page that lists the members of one group.
const MEMBERS: &str = "members";

/// The sorts of the members, in the order of the menu.
const SORTS: [Sort; 4] = [Sort::Name, Sort::Size, Sort::Installed, Sort::Repository];

/// A group, as the screen shows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Group {
    /// The name of the group, as the packages carry it.
    key: String,
    /// The name of the group, escaped to be shown.
    title: String,
    /// How many packages the group holds. A package that two repositories carry counts once.
    packages: usize,
    installed: usize,
    /// How many of them are not installed, and held back by `pacman.conf`.
    held: usize,
    /// The members "Install the group" marks: not installed, and not held back. Each name once.
    to_install: Vec<String>,
    /// The members "Remove the group" marks: the installed ones. Each name once.
    to_remove: Vec<String>,
    /// The repositories that carry a member, in priority order, separated by commas.
    repositories: String,
    /// Each member, in the order of the index.
    members: Vec<Sortable>,
}

#[derive(Debug)]
pub(crate) struct Groups {
    /// The system, once it is read.
    system: Option<Arc<System>>,
    reads: Reads,
    /// The groups, once they are read.
    groups: Vec<Group>,
    /// The name of the group whose members show, if they do.
    open: Option<String>,
    /// The members of the group that is open.
    list: PackageList,
    /// The order of the members, which stays from one group to the next.
    sort: Sort,
    /// Those members, beside the details of the selected one.
    pane: SidePane,
}

#[derive(Debug)]
pub(crate) enum GroupsInput {
    /// The system is read, or could not be.
    Loaded(Loaded),
    /// Show the members of the group at this index.
    Browse(usize),
    /// Show the members of the group of this name, or the groups whose name holds it when no
    /// group has it.
    Show(String),
    /// Show the list of the groups again.
    Back,
    /// Keep the groups whose name holds this text.
    FilterGroups(String),
    /// Keep the members that hold this text.
    Filter(String),
    /// Sort the members this way.
    Sort(Sort),
    Open(PackageKey),
    /// Mark the members of the open group to install.
    InstallGroup,
    /// Mark the installed members of the open group to remove.
    RemoveGroup,
}

#[derive(Debug)]
pub(crate) struct GroupsWidgets {
    states: States,
    /// The two pages: the groups, and the members of one.
    pages: gtk::Stack,
    rows: gtk::ListBox,
    /// The text the name of a group must hold, in lower case, shared with the filter of `rows`.
    filter: Rc<RefCell<String>>,
    /// The name of the group that is open.
    title: gtk::Label,
    subtitle: gtk::Label,
    /// The text filter of its members.
    entry: gtk::SearchEntry,
    /// The states of the list of its members.
    members: States,
    /// The text filter of the groups.
    groups_entry: gtk::SearchEntry,
    /// The button that marks its members to install.
    install: gtk::Button,
    /// The button that marks its installed members to remove.
    remove: gtk::Button,
}

impl Component for Groups {
    type Input = GroupsInput;
    type Output = ();
    type Init = ();
    type Root = gtk::Box;
    type Widgets = GroupsWidgets;
    type CommandOutput = (u64, Vec<Group>);

    fn init_root() -> Self::Root {
        gtk::Box::new(gtk::Orientation::Vertical, 0)
    }

    fn init(
        _init: Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let input = sender.input_sender().clone();
        let list = PackageList::new(move |key| input.emit(GroupsInput::Open(key)));

        let (page, rows, filter, groups_entry) = group_page(&sender);
        let browse = members_page(&list, &sender);
        let pane = SidePane::of_packages(&list, &browse.widget);
        let pages =
            gtk::Stack::builder().transition_type(gtk::StackTransitionType::SlideLeftRight).build();
        pages.add_named(&page, Some(LIST));
        pages.add_named(pane.widget(), Some(MEMBERS));
        let states = States::new(&pages, "view-grid-symbolic");
        root.append(states.widget());
        let widgets = GroupsWidgets {
            states,
            pages,
            rows,
            filter,
            title: browse.title,
            subtitle: browse.subtitle,
            entry: browse.entry,
            members: browse.members,
            groups_entry,
            install: browse.install,
            remove: browse.remove,
        };
        ComponentParts {
            model: Self {
                system: None,
                reads: Reads::default(),
                groups: Vec::new(),
                open: None,
                list,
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
            GroupsInput::Loaded(Ok(system)) => {
                self.pane.reload(&system);
                self.system = Some(Arc::clone(&system));
                let read = self.reads.start();
                sender.spawn_oneshot_command(move || {
                    let repositories: Vec<Option<&RepoDatabase>> = system
                        .repositories
                        .iter()
                        .map(|repository| repository.database.as_ref().ok())
                        .collect();
                    (read, find(&system.local, &repositories, &system.installable()))
                });
            }
            GroupsInput::Loaded(Err(reason)) => {
                self.reads.forget();
                widgets.states.unreadable(&reason);
            }
            GroupsInput::Browse(index) => {
                let Some(group) = self.groups.get(index) else { return };
                self.open = Some(group.key.clone());
                self.pane.hide();
                widgets.entry.set_text("");
                show_members(&mut self.list, widgets, group, self.sort);
                widgets.pages.set_visible_child_name(MEMBERS);
            }
            GroupsInput::Show(name) => {
                self.open = Some(name.clone());
                self.pane.hide();
                widgets.entry.set_text("");
                match self.groups.iter().find(|group| group.key == name) {
                    Some(group) => {
                        show_members(&mut self.list, widgets, group, self.sort);
                        widgets.pages.set_visible_child_name(MEMBERS);
                    }
                    // Before the groups are read, the group shows once they are. A group no
                    // repository package carries, as one only installed packages carry, shows
                    // the list filtered by its name.
                    None if self.groups.is_empty() => {}
                    None => {
                        self.open = None;
                        widgets.groups_entry.set_text(&name);
                        widgets.pages.set_visible_child_name(LIST);
                    }
                }
            }
            GroupsInput::Back => {
                self.open = None;
                widgets.pages.set_visible_child_name(LIST);
            }
            GroupsInput::FilterGroups(text) => {
                *widgets.filter.borrow_mut() = text.trim().to_lowercase();
                widgets.rows.invalidate_filter();
            }
            GroupsInput::Filter(text) => {
                self.list.set_text(&text);
                self.list.show_in(&widgets.members);
            }
            GroupsInput::Sort(sort) => {
                self.sort = sort;
                let rows = self.open_group().map(|group| sort::rows(&group.members, sort));
                self.list.set_rows(rows.unwrap_or_default());
            }
            GroupsInput::Open(key) => {
                if let Some(system) = &self.system {
                    self.pane.show(system, key);
                }
            }
            GroupsInput::InstallGroup => {
                if let Some(group) = self.open_group() {
                    selection::mark_all(&group.to_install, Kind::Install);
                }
            }
            GroupsInput::RemoveGroup => {
                if let Some(group) = self.open_group() {
                    selection::mark_all(&group.to_remove, Kind::Remove);
                }
            }
        }
    }

    fn update_cmd_with_view(
        &mut self,
        widgets: &mut Self::Widgets,
        (read, groups): Self::CommandOutput,
        sender: ComponentSender<Self>,
        _root: &Self::Root,
    ) {
        if !self.reads.is_last(read) {
            return;
        }
        fill(&widgets.rows, &groups, &sender);
        // The group that is open shows its members as the system is now. A group no package
        // carries any more is gone, and the list shows again.
        let open = self.open.as_ref().and_then(|key| groups.iter().find(|each| each.key == *key));
        match open {
            Some(group) => {
                show_members(&mut self.list, widgets, group, self.sort);
                widgets.pages.set_visible_child_name(MEMBERS);
            }
            None => {
                // A group asked for before the first read, which no repository package carries:
                // the list shows filtered by its name, as `GroupsInput::Show` shows it.
                if let Some(name) = self.open.take().filter(|_| self.groups.is_empty()) {
                    widgets.groups_entry.set_text(&name);
                }
                widgets.pages.set_visible_child_name(LIST);
            }
        }
        if groups.is_empty() {
            widgets.states.empty(&tr!("gui-groups-none"), Some(&tr!("gui-groups-none-detail")));
        } else {
            widgets.states.content();
        }
        self.groups = groups;
    }
}

impl Groups {
    fn open_group(&self) -> Option<&Group> {
        let key = self.open.as_ref()?;
        self.groups.iter().find(|group| group.key == *key)
    }
}

/// The page that lists the groups, its list of rows, the text its filter keeps, and the field
/// of that filter.
fn group_page(
    sender: &ComponentSender<Groups>,
) -> (adw::PreferencesPage, gtk::ListBox, Rc<RefCell<String>>, gtk::SearchEntry) {
    let entry = gtk::SearchEntry::builder()
        .placeholder_text(tr!("gui-groups-filter"))
        .width_request(260)
        .halign(gtk::Align::Start)
        .margin_bottom(12)
        .build();
    let input = sender.input_sender().clone();
    entry.connect_search_changed(move |entry| {
        input.emit(GroupsInput::FilterGroups(entry.text().to_string()));
    });
    let rows = boxed_list();
    rows.set_placeholder(Some(
        &gtk::Label::builder()
            .label(tr!("gui-groups-no-match"))
            .margin_top(12)
            .margin_bottom(12)
            .css_classes(["dim-label"])
            .build(),
    ));
    let filter = Rc::new(RefCell::new(String::new()));
    let shared = Rc::clone(&filter);
    rows.set_filter_func(move |row| {
        let text = shared.borrow();
        text.is_empty()
            || row
                .downcast_ref::<adw::ActionRow>()
                .is_some_and(|row| row.title().to_lowercase().contains(text.as_str()))
    });
    // Enter in the field moves to the first group the filter keeps.
    let focus = rows.clone();
    entry.connect_activate(move |_| {
        let first =
            (0..).map_while(|index| focus.row_at_index(index)).find(|row| row.is_child_visible());
        if let Some(row) = first {
            row.grab_focus();
        }
    });
    let group = adw::PreferencesGroup::builder().title(tr!("gui-groups-title")).build();
    group.add(&entry);
    group.add(&rows);
    let page = adw::PreferencesPage::new();
    page.add(&group);
    (page, rows, filter, entry)
}

/// The page that lists the members of one group, and the widgets of its bar.
#[derive(Debug)]
struct MembersPage {
    widget: gtk::Box,
    title: gtk::Label,
    subtitle: gtk::Label,
    /// The text filter of the members.
    entry: gtk::SearchEntry,
    /// The states of their list.
    members: States,
    install: gtk::Button,
    remove: gtk::Button,
}

fn members_page(list: &PackageList, sender: &ComponentSender<Groups>) -> MembersPage {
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
    accessible::name(&back, &tr!("gui-groups-back"));
    let input = sender.input_sender().clone();
    back.connect_clicked(move |_| input.emit(GroupsInput::Back));
    let heading = gtk::Box::builder().orientation(gtk::Orientation::Vertical).build();
    let title = gtk::Label::builder().xalign(0.0).css_classes(["heading"]).build();
    let subtitle = gtk::Label::builder().xalign(0.0).css_classes(["dim-label", "caption"]).build();
    heading.append(&title);
    heading.append(&subtitle);
    let entry = gtk::SearchEntry::builder()
        .placeholder_text(tr!("gui-groups-members-filter"))
        .width_request(260)
        .build();
    let input = sender.input_sender().clone();
    entry.connect_search_changed(move |entry| {
        input.emit(GroupsInput::Filter(entry.text().to_string()));
    });
    // Enter in the field moves to the members.
    let view = list.view();
    entry.connect_activate(move |_| {
        view.grab_focus();
    });
    let install = gtk::Button::builder()
        .label(tr!("gui-groups-install"))
        .valign(gtk::Align::Center)
        .css_classes(["suggested-action"])
        .build();
    let input = sender.input_sender().clone();
    install.connect_clicked(move |_| input.emit(GroupsInput::InstallGroup));
    let remove = gtk::Button::builder()
        .label(tr!("gui-groups-remove"))
        .valign(gtk::Align::Center)
        .css_classes(["destructive-action"])
        .build();
    let input = sender.input_sender().clone();
    remove.connect_clicked(move |_| input.emit(GroupsInput::RemoveGroup));
    let input = sender.input_sender().clone();
    let sort = sort::menu(SORTS.map(|sort| (sort.label(), sort)), move |sort| {
        input.emit(GroupsInput::Sort(sort));
    });
    let name = gtk::Box::builder().spacing(12).build();
    name.append(&back);
    name.append(&heading);
    bar.append(&name);
    bar.append(&entry);
    bar.append(&sort);
    // The buttons have a line of their own, which wraps so the page is never wider than a
    // collapsed window.
    let actions = adw::WrapBox::builder()
        .child_spacing(12)
        .line_spacing(8)
        .align(1.0)
        .margin_bottom(6)
        .margin_start(12)
        .margin_end(18)
        .build();
    actions.append(&install);
    actions.append(&remove);
    let widget = gtk::Box::new(gtk::Orientation::Vertical, 0);
    widget.append(&bar);
    widget.append(&actions);
    let members = States::new(list.widget(), "package-x-generic-symbolic");
    widget.append(members.widget());
    MembersPage { widget, title, subtitle, entry, members, install, remove }
}

/// Shows the members of `group` in `list`, sorted by `sort`, and its name and counts above them.
fn show_members(list: &mut PackageList, widgets: &GroupsWidgets, group: &Group, sort: Sort) {
    widgets.title.set_label(&group.title);
    let subtitle = if group.held == 0 {
        tr!("gui-groups-members", count = group.packages, installed = group.installed)
    } else {
        tr!(
            "gui-groups-members-held",
            count = group.packages,
            installed = group.installed,
            held = group.held
        )
    };
    widgets.subtitle.set_label(&subtitle);
    // The tooltip says what a click marks, and a disabled button why it marks nothing.
    let install = if group.to_install.is_empty() {
        tr!("gui-groups-install-none")
    } else {
        tr!("gui-groups-install-detail", count = group.to_install.len())
    };
    widgets.install.set_sensitive(!group.to_install.is_empty());
    widgets.install.set_tooltip_text(Some(&install));
    let remove = if group.to_remove.is_empty() {
        tr!("gui-groups-remove-none")
    } else {
        tr!("gui-groups-remove-detail", count = group.to_remove.len())
    };
    widgets.remove.set_sensitive(!group.to_remove.is_empty());
    widgets.remove.set_tooltip_text(Some(&remove));
    list.set_rows(sort::rows(&group.members, sort));
    list.show_in(&widgets.members);
}

fn fill(rows: &gtk::ListBox, groups: &[Group], sender: &ComponentSender<Groups>) {
    rows.remove_all();
    for (index, group) in groups.iter().enumerate() {
        let row = adw::ActionRow::builder()
            .use_markup(false)
            .title(&group.title)
            .subtitle(tr!(
                "gui-groups-summary",
                packages = group.packages,
                installed = group.installed,
                repositories = group.repositories.clone()
            ))
            .activatable(true)
            .build();
        row.add_suffix(&accessible::icon("go-next-symbolic"));
        let input = sender.input_sender().clone();
        row.connect_activated(move |_| input.emit(GroupsInput::Browse(index)));
        rows.append(&row);
    }
}

/// The groups the packages of `repositories` carry, each with a row for each member, marked
/// when it is installed in `local`, and held when `installable` says an install of its name
/// installs nothing.
///
/// `repositories` holds each repository of `System::repositories`, in the same order, and
/// `None` for one that did not open. A row names its repository by that index.
fn find(
    local: &LocalDatabase,
    repositories: &[Option<&RepoDatabase>],
    installable: &Installable<'_>,
) -> Vec<Group> {
    let index = repo_group_index(repositories.iter().flatten().copied());
    let mut groups: Vec<Group> = Vec::new();
    for (name, package) in index.members(&[]) {
        if groups.last().is_none_or(|last| last.key != name) {
            groups.push(Group {
                key: name.to_owned(),
                title: printable(name),
                packages: 0,
                installed: 0,
                held: 0,
                to_install: Vec::new(),
                to_remove: Vec::new(),
                repositories: String::new(),
                members: Vec::new(),
            });
        }
        let Some(group) = groups.last_mut() else { continue };
        // Every package of the index comes from one of `repositories`.
        let Some(repository) = repository_of(repositories, package) else { continue };
        let name = package.name().to_string();
        // The index sorts the members by name, so the packages of one name follow each other.
        let repeated = group.members.last().is_some_and(|last| last.row.name == name);
        let installed = local.get(package.name()).is_some();
        // A name resolves the same way from each copy, so the first copy answers for both.
        let held = match group.members.last().filter(|_| repeated) {
            Some(last) => last.row.held.clone(),
            None if installed => None,
            None => installable.held(package.name()),
        };
        if !repeated {
            group.packages = group.packages.saturating_add(1);
            if installed {
                group.installed = group.installed.saturating_add(1);
                group.to_remove.push(name.clone());
            } else if held.is_some() {
                group.held = group.held.saturating_add(1);
            } else {
                group.to_install.push(name.clone());
            }
        }
        let order = group.members.len();
        let repository_name =
            repositories.get(repository).copied().flatten().map(|db| db.name().to_string());
        let row = PackageRow {
            order,
            key: PackageKey::Repository(repository, name.clone()),
            name,
            version: package.version().to_string(),
            description: package
                .desc()
                .map(|desc| printable(desc.description()))
                .unwrap_or_default(),
            detail: repository_name.unwrap_or_default(),
            badge: installed.then(|| Badge { text: tr!("gui-badge-installed"), style: "success" }),
            explicit: None,
            orphan: false,
            foreign: false,
            installed,
            repository: Some(repository),
            held,
        };
        group.members.push(Sortable { row, size: package.installed_size() });
    }
    for group in &mut groups {
        let mut carriers: Vec<usize> =
            group.members.iter().filter_map(|member| member.row.repository).collect();
        carriers.sort_unstable();
        carriers.dedup();
        group.repositories = carriers
            .iter()
            .filter_map(|index| repositories.get(*index).copied().flatten())
            .map(|database| database.name().to_string())
            .collect::<Vec<_>>()
            .join(", ");
    }
    groups
}

/// The index in `repositories` of the repository that holds the very `package`: the one whose
/// package of that name is `package` itself, compared by address.
fn repository_of(repositories: &[Option<&RepoDatabase>], package: &RepoPackage) -> Option<usize> {
    repositories.iter().position(|database| {
        database
            .and_then(|database| database.get(package.name()))
            .is_some_and(|each| std::ptr::eq(each, package))
    })
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use piko_db::config::DbUsage;
    use piko_db::fixture::{BuiltScenario, PackageSpec, Scenario};
    use piko_db::resolve::IgnoreList;

    use super::*;

    /// The groups of `scenario`, with `IgnorePkg` set to `ignored`.
    fn groups_of(scenario: &BuiltScenario, ignored: &[&str]) -> Vec<Group> {
        let repositories: Vec<Option<&RepoDatabase>> = scenario.repos().iter().map(Some).collect();
        let ignored: Vec<String> = ignored.iter().map(|each| (*each).to_owned()).collect();
        let installable = Installable::new(
            scenario.repos().iter().map(|db| (DbUsage::ALL, db)),
            IgnoreList::new(&ignored, &[]),
        );
        find(scenario.local(), &repositories, &installable)
    }

    fn names(group: &Group) -> Vec<(&str, Option<usize>)> {
        group.members.iter().map(|each| (each.row.name.as_str(), each.row.repository)).collect()
    }

    #[test]
    fn each_group_lists_its_members_in_name_order_under_their_repository() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("bash", "1.0.0-1").groups(["shells"]))
            .repo(
                "core",
                [
                    PackageSpec::new("zsh", "1.0.0-1").groups(["shells", "base"]),
                    PackageSpec::new("bash", "1.0.0-1").groups(["shells"]),
                ],
            )
            .repo("extra", [PackageSpec::new("acl", "1.0.0-1").groups(["base"])])
            .build();
        let groups = groups_of(&scenario, &[]);

        let keys: Vec<&str> = groups.iter().map(|group| group.key.as_str()).collect();
        assert_eq!(keys, ["base", "shells"]);
        let base = groups.first().unwrap();
        assert_eq!(names(base), [("acl", Some(1)), ("zsh", Some(0))]);
        assert_eq!((base.packages, base.installed), (2, 0));
        assert_eq!(base.repositories, "core, extra");
        let shells = groups.last().unwrap();
        assert_eq!(names(shells), [("bash", Some(0)), ("zsh", Some(0))]);
        assert_eq!((shells.packages, shells.installed), (2, 1));
        assert!(shells.members.first().unwrap().row.installed);
        let orders: Vec<usize> = shells.members.iter().map(|each| each.row.order).collect();
        assert_eq!(orders, [0, 1]);
    }

    /// A package that two repositories carry is a member twice, in priority order, and counts
    /// once.
    #[test]
    fn a_package_of_two_repositories_is_listed_twice_and_counted_once() {
        let scenario = Scenario::new()
            .repo("core", [PackageSpec::new("vim", "1.0.0-1").groups(["editors"])])
            .repo("extra", [PackageSpec::new("vim", "2.0.0-1").groups(["editors"])])
            .build();
        let groups = groups_of(&scenario, &[]);

        let editors = groups.first().unwrap();
        assert_eq!(names(editors), [("vim", Some(0)), ("vim", Some(1))]);
        assert_eq!(editors.packages, 1);
    }

    /// A repository that did not open keeps its index, so the rows of the others still name
    /// theirs.
    #[test]
    fn a_repository_that_did_not_open_keeps_the_index_of_the_others() {
        let scenario = Scenario::new()
            .repo("extra", [PackageSpec::new("acl", "1.0.0-1").groups(["base"])])
            .build();
        let repositories = vec![None, scenario.repos().first()];
        let installable = Installable::new(
            scenario.repos().iter().map(|db| (DbUsage::ALL, db)),
            IgnoreList::default(),
        );

        let groups = find(scenario.local(), &repositories, &installable);

        assert_eq!(names(groups.first().unwrap()), [("acl", Some(1))]);
    }

    /// "Install the group" marks each member that is neither installed nor held back, and
    /// "Remove the group" each installed one, each name once.
    #[test]
    fn the_buttons_of_a_group_mark_what_a_transaction_can_do() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("bash", "1.0.0-1").groups(["shells"]))
            .repo(
                "core",
                [
                    PackageSpec::new("bash", "1.0.0-1").groups(["shells"]),
                    PackageSpec::new("fish", "1.0.0-1").groups(["shells"]),
                    PackageSpec::new("zsh", "1.0.0-1").groups(["shells"]),
                ],
            )
            .repo("extra", [PackageSpec::new("zsh", "1.0.0-1").groups(["shells"])])
            .build();

        let groups = groups_of(&scenario, &["fish"]);

        let shells = groups.first().unwrap();
        assert_eq!(shells.to_install, ["zsh"]);
        assert_eq!(shells.to_remove, ["bash"]);
        assert_eq!((shells.packages, shells.installed, shells.held), (3, 1, 1));
        let held: Vec<(&str, bool)> = shells
            .members
            .iter()
            .map(|each| (each.row.name.as_str(), each.row.held.is_some()))
            .collect();
        assert_eq!(held, [("bash", false), ("fish", true), ("zsh", false), ("zsh", false)]);
    }

    #[test]
    #[ignore = "reads the system of this machine"]
    fn each_group_of_this_system_lists_its_members_in_name_order() {
        let system = System::load().unwrap();
        let repositories: Vec<Option<&RepoDatabase>> =
            system.repositories.iter().map(|each| each.database.as_ref().ok()).collect();
        let groups = find(&system.local, &repositories, &system.installable());
        assert!(!groups.is_empty(), "no repository package carries a group");
        assert!(
            groups
                .windows(2)
                .all(|pair| pair.first().map(|g| &g.key) < pair.last().map(|g| &g.key))
        );
        for group in &groups {
            assert!(
                group.members.windows(2).all(|pair| {
                    pair.first().map(|each| &each.row.name)
                        <= pair.last().map(|each| &each.row.name)
                }),
                "{} is not in name order",
                group.key
            );
            assert!(group.members.iter().all(|each| each.row.repository.is_some()));
            assert!(group.installed <= group.packages);
        }
    }
}
