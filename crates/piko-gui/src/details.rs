//! The details of one package: a header, then an overview, its dependencies and its files.
//!
//! Each screen that lists packages shows it beside its list, or over it when the window is too
//! narrow for both (`crate::side_pane`). What it shows is read on a worker thread, and every
//! value a package chose is escaped before it is shown.
//!
//! Its install and remove buttons mark the package in the selection of the window
//! (`crate::selection`), as the check box of a row does. They start no transaction: the bar of
//! the selection does.
//!
//! A dependency, an installed package that requires the one shown, and the package that keeps
//! it installed each open their own details in place. The back button shows the package before,
//! then the list when the details cover it.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use alpm_types::{PackageInstallReason, RelationOrSoname, Url};
use piko_db::local::LocalPackage;
use piko_db::printable;
use piko_db::repo::{RepoDatabase, RepoPackage};
use piko_db::resolve::installed_satisfier;
use piko_db::solve::{Universe, UniverseOptions, WhyResult, explain_why_installed};
use relm4::adw::prelude::*;
use relm4::typed_view::list::{RelmListItem, TypedListView};
use relm4::{Component, ComponentParts, ComponentSender, Sender, adw, gtk};

use crate::accessible;
use crate::i18n::{self, tr};
use crate::package_list::PackageKey;
use crate::selection::{self, Kind};
use crate::shortcuts;
use crate::states::States;
use crate::system::{Reinstall, System};
use crate::widgets::boxed_list;

/// The name of the overview tab.
const OVERVIEW: &str = "overview";
/// The name of the dependencies tab.
const DEPENDENCIES: &str = "dependencies";
/// The name of the files tab.
const FILES: &str = "files";

/// The name of the action group of the details.
const ACTIONS: &str = "details";
/// The action that shows the package of a link, by its index in `DetailsWidgets::links`.
const FOLLOW: &str = "follow";

/// Whether something installed satisfies a dependency.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Satisfied {
    /// An installed package satisfies it, by name or by `%PROVIDES%`.
    Yes,
    /// Nothing installed satisfies it: a transaction installs a package for it.
    No,
    /// The question has no answer here: a soname, or an installed `desc` that cannot be read.
    Unknown,
}

/// One optional dependency of the package.
#[derive(Debug)]
pub(crate) struct Optional {
    /// The relation it asks for, as the package writes it, escaped.
    pub(crate) name: String,
    /// The name of the relation, which a transaction installs.
    pub(crate) target: String,
    /// What it adds, as the package says.
    pub(crate) reason: String,
    pub(crate) satisfied: Satisfied,
    /// Why an install of [`Optional::target`] would install nothing
    /// (`Installable::held_target`). `None` when it installs a package, and when something
    /// installed satisfies it.
    pub(crate) held: Option<String>,
}

/// A package the details name, and the package it opens when the user follows it. `None`
/// when no package answers it, as a soname, or a dependency nothing satisfies.
#[derive(Debug)]
struct Link {
    /// The text of the link, escaped.
    text: String,
    /// The package it opens.
    key: Option<PackageKey>,
}

impl Link {
    fn installed(name: &str) -> Self {
        Self { text: printable(name), key: Some(PackageKey::Installed(name.to_string())) }
    }
}

/// Why an installed dependency is installed, as `piko_db::solve::explain_why_installed`
/// answers it.
#[derive(Debug)]
enum Why {
    /// An explicitly installed package requires it, directly or through other dependencies.
    RequiredBy(Link),
    /// No explicitly installed package requires it, but these name it as an optional
    /// dependency.
    OptionalFor(Vec<Link>),
    /// Installed packages require it, but no explicitly installed package requires them.
    OnlyRequiredBy(Vec<Link>),
    /// Nothing installed requires it: an orphan.
    Nothing,
}

/// What the details show of one package.
#[derive(Debug)]
pub(crate) struct Info {
    name: String,
    description: String,
    /// The version, the repository, the architecture and whether it is installed.
    meta: String,
    url: Option<String>,
    installed: bool,
    /// Why an install that names the package would install nothing, so it cannot be marked.
    /// `None` for an installed package.
    held: Option<String>,
    /// Whether an installed package can be marked to reinstall it.
    reinstall: Option<Reinstall>,
    /// The properties of the overview, each a title and a value.
    properties: Vec<(String, String)>,
    /// Why the package is installed, shown after the property at this index.
    why: Option<(usize, Why)>,
    /// The `%GROUPS%` of the package, as it writes them. Each one links to its group.
    groups: Vec<String>,
    /// The dependencies, as the package writes them, each with the package that satisfies it.
    depends: Vec<Link>,
    optional: Vec<Optional>,
    /// The installed packages that depend on this one, or why they cannot be read.
    required_by: Result<RequiredBy, String>,
}

/// The installed packages that depend on one package.
#[derive(Debug, Default)]
struct RequiredBy {
    links: Vec<Link>,
    /// Why each package that can be missing from `links` could not be read.
    unreadable: Vec<String>,
}

/// The package the details show, as the button that marks it reads it.
#[derive(Debug)]
struct Shown {
    name: String,
    installed: bool,
    /// Why it cannot be marked to install, if it cannot.
    held: Option<String>,
    /// Whether it can be marked to reinstall it, when it is installed.
    reinstall: Option<Reinstall>,
}

#[derive(Debug)]
pub(crate) struct Details {
    /// The number of the last package asked for. A result for an older one is dropped.
    generation: u64,
    url: Option<String>,
    /// The package shown, as its button marks it.
    package: Option<Shown>,
    /// The package asked for last, which a reload of the system shows again.
    key: Option<PackageKey>,
    /// The packages shown before, the last one first to go back to.
    back: Vec<PackageKey>,
    /// Whether the details cover the list, so the back button returns to it.
    alone: bool,
    /// The system the details read, which a link reads again.
    system: Option<Arc<System>>,
    files: TypedListView<FileRow, gtk::NoSelection>,
    /// Whether the files of the package shown were asked for. They are read when its files tab
    /// first shows.
    files_asked: bool,
    /// The text of the filter of the files, in lowercase, which the filter of the list reads.
    files_filter: Rc<RefCell<String>>,
}

#[derive(Debug)]
pub(crate) enum DetailsInput {
    /// Show this package of this system, and forget the packages shown before.
    Show(Arc<System>, PackageKey),
    /// Show the package of the link at this index in `DetailsWidgets::links`.
    Follow(u32),
    /// Show the package shown before, or the list when there is none and the details cover it.
    Back,
    Close,
    /// The details cover the list, or show beside it again.
    Alone(bool),
    /// Show the package shown, if any, as this system, read again, has it.
    Reload(Arc<System>),
    /// Forget the package shown: the details are hidden.
    Clear,
    /// Show the tab with this name.
    Tab(&'static str),
    OpenUrl,
    /// Mark the package shown to install or to remove it, or remove its mark.
    Mark,
    /// Mark the installed package shown to reinstall it, or remove its mark.
    MarkReinstall,
    /// Mark this optional dependency to install it, or remove its mark.
    MarkOptional(String),
    /// The selection changed: show the marks again.
    Marks,
    /// Show only the files whose path holds this text, in any case.
    FilterFiles(String),
}

/// What the details ask of the pane that holds them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DetailsOutput {
    /// Hide them.
    Close,
}

/// What a worker thread reads.
#[derive(Debug)]
pub(crate) enum Read {
    /// The details of a package, with the number of the request.
    Info(u64, Box<Info>),
    /// The files of a package, with the number of the request, or why they cannot be read.
    Files(u64, Result<Vec<String>, String>),
    /// The package is no longer in its database.
    Gone(u64),
}

#[derive(Debug)]
pub(crate) struct DetailsWidgets {
    /// The states of the whole view.
    states: States,
    /// The button that shows the package shown before, or the list.
    back: gtk::Button,
    /// The button that closes the details beside the list.
    close: gtk::Button,
    /// The package of each link of the package shown, by the index its action carries.
    links: Vec<PackageKey>,
    name: gtk::Label,
    description: gtk::Label,
    /// The version line.
    meta: gtk::Label,
    website: gtk::Button,
    /// The button that marks the package to install or to remove it.
    action: gtk::ToggleButton,
    /// The button that marks an installed package to reinstall it.
    reinstall: gtk::ToggleButton,
    tabs: adw::ToggleGroup,
    pages: gtk::Stack,
    properties: gtk::ListBox,
    depends: gtk::ListBox,
    depends_section: gtk::Box,
    optional: gtk::ListBox,
    /// The button of each optional dependency that nothing installed satisfies, with the name
    /// it marks and why it cannot mark it, if it cannot.
    optional_marks: Vec<(String, gtk::ToggleButton, Option<String>)>,
    optional_section: gtk::Box,
    required_by: gtk::ListBox,
    required_by_section: gtk::Box,
    files_states: States,
    /// The filter field of the files, which shows only when the package has files.
    files_entry: gtk::SearchEntry,
}

impl Component for Details {
    type Input = DetailsInput;
    type Output = DetailsOutput;
    type Init = ();
    type Root = gtk::Box;
    type Widgets = DetailsWidgets;
    type CommandOutput = Read;

    fn init_root() -> Self::Root {
        gtk::Box::builder().orientation(gtk::Orientation::Vertical).hexpand(true).build()
    }

    fn init(
        _init: Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let (identity, name, description, meta) = identity();
        let (back, close) = navigation(&root, &sender);
        let (buttons, website, action, reinstall) = buttons(&sender);
        let input = sender.input_sender().clone();
        selection::listen(move |_| input.send(DetailsInput::Marks).is_ok());
        let header = adw::WrapBox::builder().child_spacing(18).line_spacing(12).build();
        header.append(&identity);
        header.append(&buttons);

        let tabs = tabs(&sender);

        let properties = boxed_list();
        let overview = column();
        overview.append(&properties);

        let depends = boxed_list();
        let depends_section = section(&tr!("gui-details-depends"));
        depends_section.append(&depends);
        let optional = boxed_list();
        let optional_section = section(&tr!("gui-details-optional"));
        optional_section.append(&optional);
        let required_by = boxed_list();
        let required_by_section = section(&tr!("gui-details-required-by"));
        required_by_section.append(&required_by);
        let all = column();
        all.append(&depends_section);
        all.append(&optional_section);
        all.append(&required_by_section);

        let FilesTab {
            list: files,
            filter: files_filter,
            states: files_states,
            entry: files_entry,
            page: files_page,
        } = files_tab(&sender);

        let pages = gtk::Stack::builder().vexpand(true).build();
        pages.add_named(&scrolled(&overview), Some(OVERVIEW));
        pages.add_named(&scrolled(&all), Some(DEPENDENCIES));
        pages.add_named(&files_page, Some(FILES));

        let top = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(24)
            .margin_top(6)
            .margin_start(28)
            .margin_end(28)
            .margin_bottom(12)
            .build();
        top.append(&header);
        top.append(&tabs);
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.append(&top);
        content.append(&pages);
        let states = States::new(&content, "package-x-generic-symbolic");
        states.empty(&tr!("gui-details-none"), None);
        root.append(states.widget());

        let widgets = DetailsWidgets {
            states,
            back,
            close,
            links: Vec::new(),
            name,
            description,
            meta,
            website,
            action,
            reinstall,
            tabs,
            pages,
            properties,
            depends,
            depends_section,
            optional,
            optional_marks: Vec::new(),
            optional_section,
            required_by,
            required_by_section,
            files_states,
            files_entry,
        };
        ComponentParts {
            model: Self {
                generation: 0,
                url: None,
                package: None,
                key: None,
                back: Vec::new(),
                alone: false,
                system: None,
                files,
                files_asked: false,
                files_filter,
            },
            widgets,
        }
    }

    fn update_with_view(
        &mut self,
        widgets: &mut Self::Widgets,
        input: Self::Input,
        sender: ComponentSender<Self>,
        root: &Self::Root,
    ) {
        match input {
            DetailsInput::Reload(system) => {
                if let Some(key) = self.key.clone() {
                    let key = current_key(&system, key);
                    self.load(widgets, system, key, &sender);
                }
            }
            DetailsInput::Show(system, key) => {
                self.back.clear();
                self.open(widgets, system, key, &sender);
            }
            DetailsInput::Follow(index) => {
                let link = usize::try_from(index).ok().and_then(|index| widgets.links.get(index));
                if let (Some(key), Some(system), Some(shown)) =
                    (link.cloned(), self.system.clone(), self.key.clone())
                {
                    self.back.push(shown);
                    self.open(widgets, system, key, &sender);
                }
            }
            DetailsInput::Back => {
                if let Some(system) = self.system.clone()
                    && let Some(key) = self.back.pop()
                {
                    let key = current_key(&system, key);
                    self.open(widgets, system, key, &sender);
                } else if self.alone {
                    sender.input(DetailsInput::Close);
                }
            }
            DetailsInput::Close => {
                // The pane has gone when nothing receives the output, and nothing remains to
                // hide.
                let _ = sender.output(DetailsOutput::Close);
            }
            DetailsInput::Alone(alone) => {
                self.alone = alone;
                self.show_navigation(widgets);
            }
            // The widgets keep the package they show: the details can still be sliding away.
            DetailsInput::Clear => {
                self.back.clear();
                self.key = None;
                self.generation = self.generation.wrapping_add(1);
                self.package = None;
            }
            DetailsInput::Tab(tab) => {
                widgets.pages.set_visible_child_name(tab);
                if widgets.tabs.active_name().as_deref() != Some(tab) {
                    widgets.tabs.set_active_name(Some(tab));
                }
                if tab == FILES {
                    self.read_files(&sender);
                }
            }
            DetailsInput::OpenUrl => {
                if let Some(url) = &self.url {
                    let window = root.root().and_downcast::<gtk::Window>();
                    gtk::UriLauncher::new(url).launch(
                        window.as_ref(),
                        None::<&gtk::gio::Cancellable>,
                        |_| {},
                    );
                }
            }
            // The buttons are set from the selection too, which toggles them: only a state the
            // selection does not have yet is a click.
            DetailsInput::Mark => {
                if let Some(shown) = &self.package {
                    follow(&shown.name, Kind::of(shown.installed), widgets.action.is_active());
                }
            }
            DetailsInput::MarkReinstall => {
                if let Some(shown) = &self.package
                    && shown.installed
                {
                    follow(&shown.name, Kind::Install, widgets.reinstall.is_active());
                }
            }
            DetailsInput::MarkOptional(name) => {
                let active = widgets
                    .optional_marks
                    .iter()
                    .any(|(each, button, _)| *each == name && button.is_active());
                if active != selection::marked(&name).is_some() {
                    selection::toggle(&name, Kind::Install);
                }
            }
            DetailsInput::Marks => show_marks(widgets, self.package.as_ref()),
            DetailsInput::FilterFiles(text) => {
                let text = text.to_lowercase();
                if *self.files_filter.borrow() != text {
                    *self.files_filter.borrow_mut() = text;
                    self.files.notify_filter_changed(0);
                    self.show_files(widgets);
                }
            }
        }
    }

    fn update_cmd_with_view(
        &mut self,
        widgets: &mut Self::Widgets,
        read: Self::CommandOutput,
        sender: ComponentSender<Self>,
        _root: &Self::Root,
    ) {
        match read {
            Read::Info(generation, info) if generation == self.generation => {
                self.url.clone_from(&info.url);
                self.package = Some(Shown {
                    name: info.name.clone(),
                    installed: info.installed,
                    held: info.held.clone(),
                    reinstall: info.reinstall.clone(),
                });
                fill(widgets, &info, sender.input_sender());
                show_marks(widgets, self.package.as_ref());
                widgets.states.content();
                if widgets.tabs.active_name().as_deref() == Some(FILES) {
                    self.read_files(&sender);
                }
            }
            Read::Files(generation, files) if generation == self.generation => match files {
                Ok(paths) => {
                    self.files.extend_from_iter(paths.into_iter().map(FileRow::new));
                    widgets.files_entry.set_visible(!self.files.is_empty());
                    self.show_files(widgets);
                }
                Err(reason) => {
                    widgets.files_states.error(&tr!("gui-details-files-unreadable"), &reason);
                }
            },
            Read::Gone(generation) if generation == self.generation => {
                widgets.states.empty(&tr!("gui-details-gone"), None);
            }
            _ => {}
        }
    }
}

impl Details {
    /// Shows the files the filter keeps, or why there are none.
    fn show_files(&self, widgets: &DetailsWidgets) {
        let shown = self.files.view.model().map_or(0, |model| model.n_items());
        if self.files.is_empty() {
            widgets.files_states.empty(&tr!("gui-details-files-none"), None);
        } else if shown == 0 {
            widgets.files_states.empty(&tr!("gui-details-files-none-kept"), None);
        } else {
            widgets.files_states.content();
        }
    }

    /// Shows the back button while it has somewhere to go, and names where, and the close
    /// button while the details are beside the list.
    fn show_navigation(&self, widgets: &DetailsWidgets) {
        let to_list = self.back.is_empty();
        widgets.back.set_visible(!to_list || self.alone);
        let name = if to_list { tr!("gui-details-back-to-list") } else { tr!("gui-details-back") };
        accessible::name(&widgets.back, &name);
        widgets.close.set_visible(!self.alone);
    }

    /// Reads the files of the package shown on a worker thread, the first time its files tab
    /// shows.
    ///
    /// The files of a repository package come from the `.files` archive of its repository, which
    /// is decompressed up to the package: up to 600 ms for `extra`. Most packages are shown with
    /// no look at their files, so the read waits for the tab.
    fn read_files(&mut self, sender: &ComponentSender<Self>) {
        if self.files_asked {
            return;
        }
        let (Some(system), Some(key)) = (self.system.clone(), self.key.clone()) else { return };
        self.files_asked = true;
        let generation = self.generation;
        sender.spawn_oneshot_command(move || Read::Files(generation, files(&system, &key)));
    }

    /// Shows another package than the one shown: `key` in `system`, from its first tab.
    fn open(
        &mut self,
        widgets: &DetailsWidgets,
        system: Arc<System>,
        key: PackageKey,
        sender: &ComponentSender<Self>,
    ) {
        widgets.tabs.set_active_name(Some(OVERVIEW));
        widgets.pages.set_visible_child_name(OVERVIEW);
        // The filter of the files stays for the next package: it is cleared with its field.
        if !widgets.files_entry.text().is_empty() {
            widgets.files_entry.set_text("");
        }
        self.load(widgets, system, key, sender);
    }

    /// Reads `key` in `system` on a worker thread, and shows it once read, on the tab that shows.
    /// Its files are read later, by [`Details::read_files`].
    fn load(
        &mut self,
        widgets: &DetailsWidgets,
        system: Arc<System>,
        key: PackageKey,
        sender: &ComponentSender<Self>,
    ) {
        self.key = Some(key.clone());
        self.system = Some(Arc::clone(&system));
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.package = None;
        self.show_navigation(widgets);
        widgets.states.loading();
        widgets.files_states.loading();
        widgets.files_entry.set_visible(false);
        self.files.clear();
        self.files_asked = false;
        sender.spawn_oneshot_command(move || match info(&system, &key) {
            Some(info) => Read::Info(generation, Box::new(info)),
            None => Read::Gone(generation),
        });
    }
}

/// Sets the buttons of the details from the selection: `package` is the package shown.
fn show_marks(widgets: &DetailsWidgets, package: Option<&Shown>) {
    if let Some(Shown { name, installed, held, reinstall }) = package {
        let mark = selection::marked(name);
        let marked = mark == Some(Kind::of(*installed));
        widgets.action.set_active(marked);
        // A held package cannot be marked, and the button says why. A mark can always go.
        let held = held.as_deref().filter(|_| !installed && !marked);
        widgets.action.set_sensitive(held.is_none());
        widgets.action.set_tooltip_text(held);
        if marked {
            widgets.action.set_child(Some(&selected()));
            widgets.action.set_css_classes(&["pill"]);
        } else if *installed {
            widgets.action.set_label(&tr!("gui-details-remove"));
            widgets.action.set_css_classes(&["pill", "destructive-action"]);
        } else {
            widgets.action.set_label(&tr!("gui-details-install"));
            widgets.action.set_css_classes(&["pill", "suggested-action"]);
        }
        let reinstall = reinstall.as_ref().filter(|_| *installed);
        widgets.reinstall.set_visible(reinstall.is_some());
        let reinstalling = *installed && mark == Some(Kind::Install);
        widgets.reinstall.set_active(reinstalling);
        let held = match reinstall {
            Some(Reinstall::Held(rule)) if !reinstalling => Some(rule.as_str()),
            _ => None,
        };
        widgets.reinstall.set_sensitive(held.is_none());
        widgets.reinstall.set_tooltip_text(held);
        if reinstalling {
            widgets.reinstall.set_child(Some(&selected()));
        } else {
            widgets.reinstall.set_label(&tr!("gui-details-reinstall"));
        }
    }
    for (name, button, held) in &widgets.optional_marks {
        let marked = selection::marked(name).is_some();
        button.set_active(marked);
        let held = held.as_deref().filter(|_| !marked);
        button.set_sensitive(held.is_none());
        button.set_tooltip_text(held);
        if marked {
            button.set_child(Some(&selected()));
        } else {
            button.set_label(&tr!("gui-details-install"));
        }
    }
}

/// Sets the mark of `name` from a button that marks it as `kind`, now `active`. A mark of the
/// other kind goes first: an installed package is marked to remove it or to reinstall it, not
/// both.
fn follow(name: &str, kind: Kind, active: bool) {
    let marked = selection::marked(name);
    if active == (marked == Some(kind)) {
        return;
    }
    if marked.is_some() {
        selection::toggle(name, kind);
    }
    if active {
        selection::toggle(name, kind);
    }
}

/// The content of a button whose package is in the selection.
fn selected() -> adw::ButtonContent {
    adw::ButtonContent::builder()
        .icon_name("object-select-symbolic")
        .label(tr!("gui-details-selected"))
        .build()
}

fn fill(widgets: &mut DetailsWidgets, info: &Info, input: &Sender<DetailsInput>) {
    widgets.name.set_label(&info.name);
    widgets.description.set_label(&info.description);
    widgets.description.set_visible(!info.description.is_empty());
    widgets.meta.set_label(&info.meta);
    widgets.website.set_visible(info.url.is_some());

    widgets.links.clear();
    widgets.properties.remove_all();
    for (index, (title, value)) in info.properties.iter().enumerate() {
        if !value.is_empty() {
            widgets.properties.append(&property(title, value));
        }
        if let Some((after, why)) = &info.why
            && *after == index
        {
            let row = why_row(why, &mut widgets.links);
            widgets.properties.append(&row);
        }
    }
    if !info.groups.is_empty() {
        widgets.properties.append(&groups_row(&info.groups));
    }

    widgets.depends_section.set_visible(!info.depends.is_empty());
    widgets.depends.remove_all();
    for link in &info.depends {
        let row = name_row(link, &mut widgets.links);
        widgets.depends.append(&row);
    }

    widgets.optional.remove_all();
    widgets.optional_marks.clear();
    for optional in &info.optional {
        let (row, mark) = optional_row(optional, input);
        widgets.optional.append(&row);
        widgets
            .optional_marks
            .extend(mark.map(|button| (optional.target.clone(), button, optional.held.clone())));
    }
    widgets.optional_section.set_visible(!info.optional.is_empty());

    widgets.required_by.remove_all();
    match &info.required_by {
        Ok(RequiredBy { links, unreadable }) => {
            for link in links {
                let row = name_row(link, &mut widgets.links);
                widgets.required_by.append(&row);
            }
            if !unreadable.is_empty() {
                let title = tr!("gui-details-required-by-incomplete");
                widgets.required_by.append(&property(&title, &unreadable.join("\n")));
            }
            let shown = !links.is_empty() || !unreadable.is_empty();
            widgets.required_by_section.set_visible(shown);
        }
        Err(reason) => {
            widgets.required_by.append(&property(&tr!("gui-details-unreadable"), reason));
            widgets.required_by_section.set_visible(true);
        }
    }
}

/// The icon, the name, the description and the line under them of the package shown, with
/// the three labels.
fn identity() -> (gtk::Box, gtk::Label, gtk::Label, gtk::Label) {
    // The tile keeps its size: the image centered in it expands, and would otherwise widen it.
    let tile = gtk::Box::builder()
        .width_request(64)
        .height_request(64)
        .hexpand(false)
        .vexpand(false)
        .halign(gtk::Align::Start)
        .valign(gtk::Align::Center)
        .css_classes(["card"])
        .build();
    tile.append(
        &gtk::Image::builder()
            .icon_name("package-x-generic-symbolic")
            .accessible_role(gtk::AccessibleRole::Presentation)
            .pixel_size(32)
            .hexpand(true)
            .css_classes(["dim-label"])
            .build(),
    );
    let name = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .selectable(true)
        .css_classes(["title-1"])
        .build();
    let description = gtk::Label::builder().xalign(0.0).wrap(true).build();
    let meta = gtk::Label::builder().xalign(0.0).wrap(true).css_classes(["dim-label"]).build();
    let text = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(4)
        .hexpand(true)
        .valign(gtk::Align::Center)
        .build();
    text.append(&name);
    text.append(&description);
    text.append(&meta);
    let identity = gtk::Box::builder().spacing(18).build();
    identity.append(&tile);
    identity.append(&text);
    (identity, name, description, meta)
}

/// The buttons of the package shown, with the website button, the button that marks the
/// package, and the reinstall button.
fn buttons(
    sender: &ComponentSender<Details>,
) -> (adw::WrapBox, gtk::Button, gtk::ToggleButton, gtk::ToggleButton) {
    let website = gtk::Button::builder()
        .child(
            &adw::ButtonContent::builder()
                .icon_name("adw-external-link-symbolic")
                .label(tr!("gui-details-website"))
                .build(),
        )
        .valign(gtk::Align::Center)
        .build();
    let input = sender.input_sender().clone();
    website.connect_clicked(move |_| input.emit(DetailsInput::OpenUrl));
    let action = gtk::ToggleButton::builder()
        .css_classes(["pill", "suggested-action"])
        .valign(gtk::Align::Center)
        .build();
    let input = sender.input_sender().clone();
    action.connect_toggled(move |_| input.emit(DetailsInput::Mark));
    let reinstall = gtk::ToggleButton::builder()
        .label(tr!("gui-details-reinstall"))
        .css_classes(["pill"])
        .valign(gtk::Align::Center)
        .visible(false)
        .build();
    let input = sender.input_sender().clone();
    reinstall.connect_toggled(move |_| input.emit(DetailsInput::MarkReinstall));
    // The buttons go under the name when the pane is too narrow for both, and under each
    // other when it is too narrow for them.
    let buttons =
        adw::WrapBox::builder().child_spacing(8).line_spacing(8).valign(gtk::Align::Center).build();
    buttons.append(&website);
    buttons.append(&reinstall);
    buttons.append(&action);
    (buttons, website, action, reinstall)
}

/// The back and close buttons in a bar at the top of `root`, the action that follows a link,
/// and Alt+Left, which goes back.
fn navigation(root: &gtk::Box, sender: &ComponentSender<Details>) -> (gtk::Button, gtk::Button) {
    let back = gtk::Button::builder()
        .icon_name("go-previous-symbolic")
        .visible(false)
        .css_classes(["flat"])
        .build();
    let input = sender.input_sender().clone();
    back.connect_clicked(move |_| input.emit(DetailsInput::Back));
    let close = gtk::Button::builder()
        .icon_name("window-close-symbolic")
        .halign(gtk::Align::End)
        .hexpand(true)
        .css_classes(["flat"])
        .build();
    accessible::name(&close, &tr!("gui-details-close"));
    let input = sender.input_sender().clone();
    close.connect_clicked(move |_| input.emit(DetailsInput::Close));
    // The bar is outside the states: a package that is gone can be closed too.
    let bar = gtk::Box::builder().margin_top(6).margin_start(12).margin_end(12).build();
    bar.append(&back);
    bar.append(&close);
    root.append(&bar);
    let follow = gtk::gio::SimpleAction::new(FOLLOW, Some(gtk::glib::VariantTy::UINT32));
    let input = sender.input_sender().clone();
    follow.connect_activate(move |_, index| {
        if let Some(index) = index.and_then(gtk::glib::Variant::get::<u32>) {
            input.emit(DetailsInput::Follow(index));
        }
    });
    let actions = gtk::gio::SimpleActionGroup::new();
    actions.add_action(&follow);
    root.insert_action_group(ACTIONS, Some(&actions));
    let keys = gtk::ShortcutController::new();
    let input = sender.input_sender().clone();
    keys.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string("<Alt>Left"),
        Some(gtk::CallbackAction::new(move |_, _| {
            input.emit(DetailsInput::Back);
            gtk::glib::Propagation::Stop
        })),
    ));
    root.add_controller(keys);
    (back, close)
}

fn tabs(sender: &ComponentSender<Details>) -> adw::ToggleGroup {
    let tabs = adw::ToggleGroup::builder().halign(gtk::Align::Start).build();
    for (tab, label) in [
        (OVERVIEW, tr!("gui-details-overview")),
        (DEPENDENCIES, tr!("gui-details-dependencies")),
        (FILES, tr!("gui-details-files")),
    ] {
        tabs.add(adw::Toggle::builder().name(tab).label(label).build());
    }
    tabs.set_active_name(Some(OVERVIEW));
    let input = sender.input_sender().clone();
    tabs.connect_active_name_notify(move |tabs| {
        let tab = match tabs.active_name().as_deref() {
            Some(DEPENDENCIES) => DEPENDENCIES,
            Some(FILES) => FILES,
            _ => OVERVIEW,
        };
        input.emit(DetailsInput::Tab(tab));
    });
    tabs
}

#[derive(Debug)]
struct FilesTab {
    list: TypedListView<FileRow, gtk::NoSelection>,
    filter: Rc<RefCell<String>>,
    states: States,
    entry: gtk::SearchEntry,
    page: gtk::Box,
}

/// The files tab: a field that filters the files, above their list.
fn files_tab(sender: &ComponentSender<Details>) -> FilesTab {
    let mut files = TypedListView::<FileRow, gtk::NoSelection>::new();
    files.view.add_css_class("file-list");
    let files_filter = Rc::new(RefCell::new(String::new()));
    let shared = Rc::clone(&files_filter);
    files.add_filter(move |row| keeps_file(row, &shared.borrow()));
    let files_scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&files.view)
        .build();
    let files_states = States::new(&files_scrolled, "folder-symbolic");
    let files_entry = gtk::SearchEntry::builder()
        .placeholder_text(tr!("gui-details-files-filter"))
        .margin_start(28)
        .margin_end(28)
        .margin_bottom(6)
        .visible(false)
        .build();
    let input = sender.input_sender().clone();
    files_entry.connect_search_changed(move |entry| {
        input.emit(DetailsInput::FilterFiles(entry.text().to_string()));
    });
    // Enter in the field moves to the files.
    let view = files.view.clone();
    files_entry.connect_activate(move |_| {
        view.grab_focus();
    });
    let files_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
    files_page.append(&files_entry);
    files_page.append(files_states.widget());
    FilesTab {
        list: files,
        filter: files_filter,
        states: files_states,
        entry: files_entry,
        page: files_page,
    }
}

/// The page of a tab, before it scrolls.
fn column() -> gtk::Box {
    gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(24)
        .margin_top(12)
        .margin_bottom(40)
        .margin_start(28)
        .margin_end(28)
        .build()
}

fn scrolled(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(child).build()
}

/// A section: a heading, above what the caller appends.
fn section(title: &str) -> gtk::Box {
    let heading = gtk::Label::builder()
        .label(title)
        .xalign(0.0)
        .margin_start(4)
        .margin_end(4)
        .css_classes(["heading"])
        .build();
    let section = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(8).build();
    section.append(&heading);
    section
}

/// A row of the overview: a title, and its value at the end.
fn property(title: &str, value: &str) -> gtk::ListBoxRow {
    let content = gtk::Box::builder()
        .spacing(16)
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(16)
        .margin_end(16)
        .build();
    content.append(
        &gtk::Label::builder()
            .label(title)
            .xalign(0.0)
            .valign(gtk::Align::Start)
            .css_classes(["dim-label"])
            .build(),
    );
    content.append(
        &gtk::Label::builder()
            .label(value)
            .xalign(1.0)
            .hexpand(true)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .selectable(true)
            .justify(gtk::Justification::Right)
            .build(),
    );
    gtk::ListBoxRow::builder().activatable(false).child(&content).build()
}

fn badge(text: &str, class: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .valign(gtk::Align::Center)
        .css_classes(["badge", class])
        .build()
}

/// Records the package of `link` in `links`, and makes `widget` show it when activated.
/// Returns whether the link opens a package.
fn follows(widget: &impl IsA<gtk::Actionable>, link: &Link, links: &mut Vec<PackageKey>) -> bool {
    let Some(key) = &link.key else { return false };
    let Ok(index) = u32::try_from(links.len()) else { return false };
    links.push(key.clone());
    widget.set_action_name(Some(&format!("{ACTIONS}.{FOLLOW}")));
    widget.set_action_target_value(Some(&index.to_variant()));
    true
}

/// The row of a dependency, or of a package that depends on the one shown: its name. A row
/// whose link opens a package is activatable, with an arrow at its end.
fn name_row(link: &Link, links: &mut Vec<PackageKey>) -> gtk::ListBoxRow {
    let content = gtk::Box::builder()
        .spacing(12)
        .margin_top(8)
        .margin_bottom(8)
        .margin_start(16)
        .margin_end(16)
        .build();
    content.append(
        &gtk::Label::builder()
            .label(&link.text)
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["monospace"])
            .build(),
    );
    let row = gtk::ListBoxRow::builder().activatable(false).child(&content).build();
    if follows(&row, link, links) {
        row.set_activatable(true);
        content.append(&accessible::icon("go-next-symbolic"));
    }
    row
}

/// A button that looks like a link. A name longer than the row is cut short.
fn link_button(text: &str) -> gtk::Button {
    gtk::Button::builder().label(text).can_shrink(true).css_classes(["flat", "link"]).build()
}

/// The row that says why the package is installed, with a link to each package it names.
fn why_row(why: &Why, links: &mut Vec<PackageKey>) -> gtk::ListBoxRow {
    let content = gtk::Box::builder()
        .spacing(16)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(16)
        .margin_end(16)
        .build();
    content.append(
        &gtk::Label::builder()
            .label(tr!("gui-details-why"))
            .xalign(0.0)
            .wrap(true)
            .valign(gtk::Align::Center)
            .css_classes(["dim-label"])
            .build(),
    );
    let (text, names) = match why {
        Why::RequiredBy(link) => (tr!("gui-why-required-by"), std::slice::from_ref(link)),
        Why::OptionalFor(names) => (tr!("gui-why-optional-for"), names.as_slice()),
        Why::OnlyRequiredBy(names) => (tr!("gui-why-only-required-by"), names.as_slice()),
        Why::Nothing => (tr!("gui-why-nothing"), &[][..]),
    };
    let value =
        adw::WrapBox::builder().halign(gtk::Align::End).hexpand(true).child_spacing(4).build();
    value.append(&gtk::Label::builder().label(text).wrap(true).valign(gtk::Align::Center).build());
    for link in names {
        let button = link_button(&link.text);
        if !follows(&button, link, links) {
            button.set_sensitive(false);
        }
        value.append(&button);
    }
    content.append(&value);
    gtk::ListBoxRow::builder().activatable(false).child(&content).build()
}

/// The row of the groups of the package: a link to each one, which shows it on the groups
/// screen.
fn groups_row(groups: &[String]) -> gtk::ListBoxRow {
    let content = gtk::Box::builder()
        .spacing(16)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(16)
        .margin_end(16)
        .build();
    content.append(
        &gtk::Label::builder()
            .label(tr!("gui-details-groups"))
            .xalign(0.0)
            .valign(gtk::Align::Center)
            .css_classes(["dim-label"])
            .build(),
    );
    let links =
        adw::WrapBox::builder().halign(gtk::Align::End).hexpand(true).child_spacing(4).build();
    for group in groups {
        let link = link_button(&printable(group));
        link.set_tooltip_text(Some(&tr!("gui-details-show-group", group = printable(group))));
        let name = group.clone();
        link.connect_clicked(move |link| {
            // The window answers the action, and it always holds the details.
            let _ = link.activate_action(
                &format!("win.{}", shortcuts::SHOW_GROUP),
                Some(&name.to_variant()),
            );
        });
        links.append(&link);
    }
    content.append(&links);
    gtk::ListBoxRow::builder().activatable(false).child(&content).build()
}

/// The row of one optional dependency: its name and reason, and whether it is installed. A
/// missing one has a button, returned too, that sends `MarkOptional` to `input`.
fn optional_row(
    optional: &Optional,
    input: &Sender<DetailsInput>,
) -> (gtk::ListBoxRow, Option<gtk::ToggleButton>) {
    let text = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .hexpand(true)
        .build();
    text.append(
        &gtk::Label::builder().label(&optional.name).xalign(0.0).css_classes(["monospace"]).build(),
    );
    if !optional.reason.is_empty() {
        text.append(
            &gtk::Label::builder()
                .label(&optional.reason)
                .xalign(0.0)
                .wrap(true)
                .css_classes(["dim-label"])
                .build(),
        );
    }
    let content = gtk::Box::builder()
        .spacing(12)
        .margin_top(8)
        .margin_bottom(8)
        .margin_start(16)
        .margin_end(16)
        .build();
    content.append(&text);
    let mark = if optional.satisfied == Satisfied::Yes {
        content.append(&badge(&tr!("gui-details-satisfied"), "success"));
        None
    } else {
        let install = gtk::ToggleButton::builder()
            .label(tr!("gui-details-install"))
            .valign(gtk::Align::Center)
            .build();
        let input = input.clone();
        let target = optional.target.clone();
        install.connect_toggled(move |_| input.emit(DetailsInput::MarkOptional(target.clone())));
        content.append(&install);
        Some(install)
    };
    (gtk::ListBoxRow::builder().activatable(false).child(&content).build(), mark)
}

#[derive(Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct FileRow {
    /// The path, as the package writes it.
    path: String,
    /// The path in lowercase, which the filter of the files reads. It is set once, when the
    /// files are read, rather than at each key the user types in the filter.
    lowercase: String,
}

impl FileRow {
    fn new(path: String) -> Self {
        let lowercase = path.to_lowercase();
        Self { path, lowercase }
    }
}

impl RelmListItem for FileRow {
    type Root = gtk::Label;
    type Widgets = ();

    fn setup(_item: &gtk::ListItem) -> (gtk::Label, ()) {
        let label = gtk::Label::builder()
            .xalign(0.0)
            .margin_start(28)
            .margin_end(28)
            .margin_top(7)
            .margin_bottom(7)
            .ellipsize(gtk::pango::EllipsizeMode::Middle)
            .css_classes(["monospace"])
            .build();
        (label, ())
    }

    fn bind(&mut self, _widgets: &mut (), root: &mut gtk::Label) {
        root.set_label(&self.path);
    }
}

/// Whether the filter of the files keeps `row`: `text`, in lowercase, is empty or in its path,
/// in any case.
fn keeps_file(row: &FileRow, text: &str) -> bool {
    text.is_empty() || row.lowercase.contains(text)
}

/// The dependencies of a package, as it writes them, escaped, each with the package that
/// satisfies it: the installed one, as `alpm_find_satisfier` over the local database finds it,
/// or else the one a transaction would install (`SyncRepos::find_satisfiers`). A soname links
/// to nothing.
fn dependencies(system: &System, depends: &[RelationOrSoname]) -> Vec<Link> {
    let installable = system.installable();
    depends
        .iter()
        .map(|each| {
            let key = match each {
                RelationOrSoname::Relation(relation) => {
                    match installed_satisfier(&system.local, relation) {
                        Ok(Some(package)) => {
                            Some(PackageKey::Installed(package.name().to_string()))
                        }
                        Ok(None) | Err(_) => installable.satisfier(system, each),
                    }
                }
                _ => None,
            };
            Link { text: printable(&each.to_string()), key }
        })
        .collect()
}

/// The optional dependencies of a package, each with whether it is installed.
pub(crate) fn optionals(
    system: &System,
    optional: &[alpm_types::OptionalDependency],
) -> Vec<Optional> {
    let installable = system.installable();
    optional
        .iter()
        .map(|each| {
            let target = each.package_relation().name.to_string();
            let satisfied = match installed_satisfier(&system.local, each.package_relation()) {
                Ok(Some(_)) => Satisfied::Yes,
                Ok(None) => Satisfied::No,
                Err(_) => Satisfied::Unknown,
            };
            let held = match satisfied {
                Satisfied::Yes => None,
                Satisfied::No | Satisfied::Unknown => installable.held_target(&target),
            };
            Optional {
                name: printable(&each.package_relation().to_string()),
                target,
                reason: each.description().as_deref().map(printable).unwrap_or_default(),
                satisfied,
                held,
            }
        })
        .collect()
}

/// `key` in `system`: an installed package that a transaction removed becomes the package of
/// the first repository that has its name, so the details still show it.
fn current_key(system: &System, key: PackageKey) -> PackageKey {
    match key {
        PackageKey::Installed(name) if system.local.get_str(&name).is_none() => {
            let index = (0..system.repositories.len()).find(|index| {
                system.database(*index).is_some_and(|database| database.get_str(&name).is_some())
            });
            match index {
                Some(index) => PackageKey::Repository(index, name),
                None => PackageKey::Installed(name),
            }
        }
        other => other,
    }
}

/// The details of `key`, or `None` when its database no longer has it.
fn info(system: &System, key: &PackageKey) -> Option<Info> {
    match key {
        PackageKey::Installed(name) => {
            system.local.get_str(name).map(|package| installed(system, package))
        }
        PackageKey::Repository(index, name) => {
            let repository = system.repositories.get(*index)?.name.clone();
            let package = system.database(*index)?.get_str(name)?;
            Some(available(system, package, &repository))
        }
    }
}

/// A timestamp in the time zone of the machine, or nothing.
fn date(system: &System, epoch: Option<i64>) -> String {
    epoch.map(|epoch| piko_txn::history::render_timestamp(epoch, system.zone)).unwrap_or_default()
}

/// The values of a list, separated by commas, escaped.
fn list<T: std::fmt::Display>(values: &[T]) -> String {
    values.iter().map(|value| printable(&value.to_string())).collect::<Vec<_>>().join(", ")
}

impl Info {
    /// The details of `name` before its database is read.
    fn new(name: String, installed: bool, required_by: Result<RequiredBy, String>) -> Self {
        Self {
            name,
            description: String::new(),
            meta: String::new(),
            url: None,
            installed,
            held: None,
            reinstall: None,
            properties: Vec::new(),
            why: None,
            groups: Vec::new(),
            depends: Vec::new(),
            optional: Vec::new(),
            required_by,
        }
    }
}

/// The address of `url`, when the website button may open it: an `http` or `https` address.
///
/// The package chose the address, and the desktop opens any other scheme with the program that
/// claims it: a `file` address opens a local file, and a custom scheme starts its own handler.
fn web_page(url: &Url) -> Option<String> {
    matches!(url.inner().scheme(), "http" | "https").then(|| url.to_string())
}

/// The installed packages whose `%DEPENDS%` requires `name`, as `pacman -Qi` lists them under
/// "Required By", or why the local database cannot be read. None, for a package not installed.
fn required_by(system: &System, name: &str) -> Result<RequiredBy, String> {
    let dependents = system.dependents().map_err(str::to_owned)?.get(name);
    Ok(RequiredBy {
        links: dependents.required_by.iter().map(|each| Link::installed(each.as_ref())).collect(),
        unreadable: dependents
            .unreadable
            .iter()
            .map(|each| i18n::localized(&*each.error))
            .collect(),
    })
}

/// Why the installed package `name` is installed, or `None` when the local database cannot
/// be read or the package was installed explicitly. A chain of dependencies names only the
/// explicitly installed package at its start.
fn why(system: &System, name: &str) -> Option<Why> {
    let universe = Universe::build(&system.local, [], UniverseOptions::new()).ok()?;
    let links = |ids: &[piko_db::solve::SolvableId]| -> Vec<Link> {
        ids.iter()
            .filter_map(|id| universe.get(*id))
            .map(|solvable| Link::installed(solvable.name().as_ref()))
            .collect()
    };
    match explain_why_installed(&universe, name)? {
        WhyResult::Explicit(_) => None,
        WhyResult::Chain(chain) => links(&chain).into_iter().next().map(Why::RequiredBy),
        WhyResult::Optional { optional_for, .. } => Some(Why::OptionalFor(links(&optional_for))),
        WhyResult::Orphan { direct, .. } if direct.is_empty() => Some(Why::Nothing),
        WhyResult::Orphan { direct, .. } => Some(Why::OnlyRequiredBy(links(&direct))),
    }
}

fn installed(system: &System, package: &LocalPackage) -> Info {
    let name = package.name().to_string();
    let version = package.version().to_string();
    let available = system.repositories.iter().find_map(|repository| {
        let database = repository.database.as_ref().ok()?;
        database.get_str(&name).map(|each| (repository.name.clone(), each))
    });
    let mut info = Info::new(name.clone(), true, required_by(system, &name));
    info.reinstall = system.installable().reinstall(package.name(), package.version());
    let (desc, eager) = match package.desc().and_then(|desc| Ok((desc, package.eager()?))) {
        Ok(read) => read,
        Err(error) => {
            info.meta = version;
            info.properties.push((tr!("gui-details-unreadable"), i18n::localized(&*error)));
            return info;
        }
    };
    info.description = printable(desc.description());
    let architecture = desc.architecture().to_string();
    info.meta = match &available {
        Some((repository, _)) => tr!(
            "gui-details-meta-installed",
            version = version.as_str(),
            repository = repository.as_str(),
            architecture = architecture
        ),
        None => {
            tr!("gui-details-meta-local", version = version.as_str(), architecture = architecture)
        }
    };
    info.url = desc.url().and_then(web_page);
    if let Some((repository, newer)) =
        available.filter(|(_, available)| available.version() > package.version())
    {
        info.properties.push((
            tr!("gui-details-update"),
            tr!(
                "gui-details-in-repository",
                version = newer.version().to_string(),
                repository = repository
            ),
        ));
    }
    let reason = match eager.install_reason() {
        PackageInstallReason::Explicit => tr!("gui-reason-explicit"),
        PackageInstallReason::Depend => tr!("gui-reason-dependency"),
    };
    info.properties.extend([
        (tr!("gui-details-licenses"), list(desc.licenses().unwrap_or_default())),
        (tr!("gui-details-installed-size"), i18n::size(eager.installed_size())),
        (tr!("gui-details-reason"), reason),
    ]);
    if eager.install_reason() == PackageInstallReason::Depend {
        let after = info.properties.len().saturating_sub(1);
        info.why = why(system, &name).map(|why| (after, why));
    }
    info.properties.extend([
        (tr!("gui-details-install-date"), date(system, desc.install_date().ok())),
        (tr!("gui-details-build-date"), date(system, desc.build_date().ok())),
        (tr!("gui-details-conflicts"), conflicts(eager.conflicts())),
        (tr!("gui-details-provides"), list(eager.provides())),
        (
            tr!("gui-details-packager"),
            desc.packager().map(|each| printable(&each.to_string())).unwrap_or_default(),
        ),
    ]);
    info.groups = eager.groups().iter().map(ToString::to_string).collect();
    info.depends = dependencies(system, eager.depends());
    info.optional = optionals(system, desc.optional_depends().unwrap_or_default());
    info
}

fn available(system: &System, package: &RepoPackage, repository: &str) -> Info {
    let version = package.version().to_string();
    let local = system.local.get(package.name());
    let name = package.name().to_string();
    let required_by = required_by(system, &name);
    let mut info = Info::new(name, local.is_some(), required_by);
    match local {
        None => info.held = system.installable().held(package.name()),
        Some(local) => {
            info.reinstall = system.installable().reinstall(local.name(), local.version());
        }
    }
    let desc = match package.desc() {
        Ok(desc) => desc,
        Err(error) => {
            info.meta = version;
            info.properties.push((tr!("gui-details-unreadable"), i18n::localized(&*error)));
            return info;
        }
    };
    info.description = printable(desc.description());
    info.meta = match local {
        Some(local) => tr!(
            "gui-details-meta-other",
            version = version,
            repository = repository,
            architecture = desc.architecture().to_string(),
            installed = local.version().to_string()
        ),
        None => tr!(
            "gui-details-meta-available",
            version = version,
            repository = repository,
            architecture = desc.architecture().to_string()
        ),
    };
    info.url = desc.url().and_then(web_page);
    info.properties.extend([
        (tr!("gui-details-licenses"), list(desc.licenses().unwrap_or_default())),
        (tr!("gui-details-download-size"), i18n::size(package.compressed_size())),
        (tr!("gui-details-installed-size"), i18n::size(package.installed_size())),
        (tr!("gui-details-build-date"), date(system, desc.build_date().ok())),
        (tr!("gui-details-conflicts"), conflicts(package.conflicts())),
        (tr!("gui-details-provides"), list(package.provides())),
        (
            tr!("gui-details-packager"),
            desc.packager().map(|each| printable(&each.to_string())).unwrap_or_default(),
        ),
    ]);
    info.groups = package.groups().iter().map(ToString::to_string).collect();
    info.depends = dependencies(system, package.depends().unwrap_or_default());
    info.optional = optionals(system, desc.optional_depends().unwrap_or_default());
    info
}

/// The conflicts of a package, or "none".
fn conflicts<T: std::fmt::Display>(values: &[T]) -> String {
    if values.is_empty() { tr!("gui-details-conflicts-none") } else { list(values) }
}

/// The files of `key`, or why they cannot be read. A repository package needs the `.files`
/// database of its repository, which `pacman -Fy` downloads.
fn files(system: &System, key: &PackageKey) -> Result<Vec<String>, String> {
    match key {
        PackageKey::Installed(name) => {
            let Some(package) = system.local.get_str(name) else { return Ok(Vec::new()) };
            let list = package.file_list().map_err(|error| i18n::localized(&*error))?;
            Ok(list.map(|path| printable(&format!("/{path}"))).collect())
        }
        PackageKey::Repository(index, name) => system
            .database(*index)
            .map_or_else(|| Ok(Vec::new()), |each| repository_files(each, name)),
    }
}

/// The files of the package `name` of `database`, or why they cannot be read.
///
/// `RepoDatabase::file_lists` reads this package alone. `RepoPackage::file_list` would load the
/// files of every package of the repository, and keep them while the window is open: 3.7 s and
/// 620 MB for `extra`.
fn repository_files(database: &RepoDatabase, name: &str) -> Result<Vec<String>, String> {
    let Some(package) = database.get_str(name) else { return Ok(Vec::new()) };
    let Some((_, list)) = database.file_lists([package]).into_iter().next() else {
        return Ok(Vec::new());
    };
    let list = list.map_err(|error| i18n::localized(&*error))?;
    Ok(list.iter().map(|path| printable(&format!("/{}", path.display()))).collect())
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use piko_db::fixture::{MINIMAL_REPO_FILES, PackageSpec, RepoFixture};
    use piko_db::repo::RepoName;

    use super::*;

    /// The read of one package keeps nothing of the others: without the archive, the files of
    /// another package cannot be read.
    #[test]
    fn the_files_of_a_repository_package_are_read_alone() {
        let fixture = RepoFixture::new();
        let packages = [PackageSpec::new("bar", "1.0.0-1"), PackageSpec::new("foo", "1.0.0-1")];
        let members = |member: &str, text: &dyn Fn(&PackageSpec) -> String| {
            packages
                .iter()
                .map(|each| (format!("{}/{member}", each.entry()), text(each)))
                .collect::<Vec<_>>()
        };
        let write = |archive: &str, members: &[(String, String)]| {
            let members: Vec<(&str, &[u8])> =
                members.iter().map(|(path, text)| (path.as_str(), text.as_bytes())).collect();
            fixture.write_gzip_archive(archive, &members)
        };
        write("core.db", &members("desc", &PackageSpec::repo_desc));
        let archive = write("core.files", &members("files", &|_| MINIMAL_REPO_FILES.to_owned()));
        let core = RepoName::parse("core").unwrap();
        let database = RepoDatabase::open_repo(fixture.path(), &core).unwrap();

        let files = repository_files(&database, "foo").unwrap();
        assert_eq!(files, ["/usr/", "/usr/bin/", "/usr/bin/foo"]);
        assert_eq!(repository_files(&database, "gone"), Ok(Vec::new()));

        std::fs::remove_file(archive).unwrap();
        assert!(repository_files(&database, "bar").is_err());
    }

    /// The website button opens a web page, and no address of another scheme a package chose.
    #[test]
    fn only_a_web_address_opens_from_the_details() {
        let page = |text: &str| web_page(&text.parse::<Url>().unwrap());
        assert_eq!(page("https://archlinux.org/").as_deref(), Some("https://archlinux.org/"));
        assert_eq!(page("HTTP://example.org").as_deref(), Some("http://example.org/"));
        for refused in ["file:///etc/passwd", "smb://host/share", "steam://run/1", "javascript:x"] {
            assert_eq!(page(refused), None, "{refused}");
        }
    }

    #[test]
    fn the_file_filter_keeps_a_path_that_holds_the_text_in_any_case() {
        let gedit = FileRow::new("usr/bin/gedit".to_owned());
        let editor = FileRow::new("usr/share/applications/org.gnome.TextEditor.desktop".to_owned());
        assert!(keeps_file(&gedit, ""));
        assert!(keeps_file(&editor, "texteditor"));
        assert!(keeps_file(&gedit, "bin/ged"));
        assert!(!keeps_file(&gedit, "lib"));
    }
}
