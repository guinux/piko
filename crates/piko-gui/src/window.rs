//! The main window: the sidebar beside the page of the selected screen.
//!
//! The window reads the system once, on a worker thread, and gives the result to each screen.
//! Under the page, a bar shows the packages the selection marks, and starts the transaction
//! that installs or removes them.

use std::sync::Arc;

use relm4::adw::prelude::*;
use relm4::{
    Component, ComponentController, ComponentParts, ComponentSender, Controller, adw, gtk,
};

use crate::accessible;
use crate::i18n::tr;
use crate::screen::Screen;
use crate::screens::groups::{Groups, GroupsInput};
use crate::screens::history::{History, HistoryInput};
use crate::screens::installed::{Installed, InstalledInput};
use crate::screens::keys::{Keys, KeysInput};
use crate::screens::merge::{Merge, MergeInput};
use crate::screens::repositories::{Repositories, RepositoriesInput};
use crate::screens::search::{Search, SearchInput};
use crate::screens::updates::{Updates, UpdatesInput};
use crate::selection::{self, Kind};
use crate::shortcuts;
use crate::sidebar::{Sidebar, SidebarInput};
use crate::system::{Loaded, System};
use crate::transaction::client::Request;
use crate::transaction::{self, TransactionInput, TransactionOutput, TransactionScreen};

/// The screen the window opens on.
const FIRST: Screen = Screen::Updates;

/// The width under which the sidebar and the page no longer fit side by side. The window then
/// shows one of them at a time, with a back button on the page.
const COLLAPSE_BELOW: &str = "max-width: 600sp";

/// The main window, and the screen it shows.
#[derive(Debug)]
pub(crate) struct Window {
    /// The screen the window shows.
    screen: Screen,
    /// The screen shown before the transaction screen, which the window shows again when the
    /// user leaves a transaction.
    previous: Screen,
    /// The components of the window. A component stops when its controller is dropped.
    parts: Parts,
}

/// The components of the window.
#[derive(Debug)]
struct Parts {
    /// The sidebar.
    sidebar: Controller<Sidebar>,
    /// The updates screen.
    updates: Controller<Updates>,
    /// The search screen.
    search: Controller<Search>,
    /// The installed screen.
    installed: Controller<Installed>,
    /// The groups screen.
    groups: Controller<Groups>,
    /// The repositories screen.
    repositories: Controller<Repositories>,
    /// The history screen.
    history: Controller<History>,
    /// The `.pacnew` screen.
    merge: Controller<Merge>,
    /// The keys screen.
    keys: Controller<Keys>,
    /// The transaction screen.
    transaction: Controller<TransactionScreen>,
}

impl Parts {
    /// Gives `loaded` to each screen that reads the system.
    fn load(&self, loaded: &Loaded) {
        self.updates.emit(UpdatesInput::Loaded(loaded.clone()));
        self.search.emit(SearchInput::Loaded(loaded.clone()));
        self.installed.emit(InstalledInput::Loaded(loaded.clone()));
        self.groups.emit(GroupsInput::Loaded(loaded.clone()));
        self.repositories.emit(RepositoriesInput::Loaded(loaded.clone()));
        self.history.emit(HistoryInput::Loaded(loaded.clone()));
        self.transaction.emit(TransactionInput::Loaded(loaded.clone()));
        // A transaction can change the keyring: a keyring package runs `pacman-key` in its
        // scriptlet.
        self.keys.emit(KeysInput::Reload);
        // A transaction can leave a `.pacnew`. The list asks for a password, so it is asked
        // for again only when the screen is shown.
        self.merge.emit(MergeInput::Reload);
    }
}

/// What the window is asked to do.
#[derive(Debug)]
pub(crate) enum WindowInput {
    /// Show this screen.
    Show(Screen),
    /// Show this screen, and select its row in the sidebar: a shortcut asks for it.
    Select(Screen),
    /// Show the members of the group of this name: a link of the details asks for it.
    ShowGroup(String),
    /// What the transaction screen reports.
    Transaction(TransactionOutput),
    /// The selection changed, or refused a mark.
    Selection(selection::Event),
}

/// The widgets the window changes after it is built.
#[derive(Debug)]
pub(crate) struct WindowWidgets {
    /// The pages of the screens, one visible at a time.
    stack: gtk::Stack,
    /// The page beside the sidebar, which holds the stack and has the title of the screen.
    content: adw::NavigationPage,
    /// The sidebar and the page.
    split: adw::NavigationSplitView,
    /// The button that refreshes the repositories, in the header bar of the updates screen.
    refresh: gtk::Button,
    /// The header bar of the page.
    header: adw::HeaderBar,
    /// The search field of the search screen, the title of the header bar on that screen.
    search_entry: gtk::SearchEntry,
    /// The filter button of the search screen, in the header bar on that screen.
    search_filters: gtk::ToggleButton,
    /// The window, which sends the keys typed on the search screen to its field.
    window: adw::ApplicationWindow,
    /// The page and its bars, which shows the bar of the selection.
    content_view: adw::ToolbarView,
    /// The bar of the selection.
    selection: SelectionBar,
    /// The overlay that shows a toast over the window.
    toasts: adw::ToastOverlay,
}

/// The bar under the page: what the selection marks, and the buttons that apply or clear it.
#[derive(Debug)]
struct SelectionBar {
    /// The count of the marked packages, which opens their list.
    count: gtk::MenuButton,
    /// The popover of the list.
    popover: gtk::Popover,
    /// The marked packages, each with a button that removes its mark. Built when the popover
    /// shows.
    list: gtk::ListBox,
    /// The button that starts the transaction.
    apply: gtk::Button,
}

impl Component for Window {
    type Input = WindowInput;
    type Output = ();
    type Init = ();
    type Root = adw::ApplicationWindow;
    type Widgets = WindowWidgets;
    type CommandOutput = Loaded;

    fn init_root() -> Self::Root {
        // The icon the desktop file names, which `data/icons/` installs.
        gtk::Window::set_default_icon_name(crate::APPLICATION_ID);
        adw::ApplicationWindow::builder()
            .title("piko")
            .default_width(1280)
            .default_height(800)
            .width_request(360)
            .height_request(480)
            .build()
    }

    fn init(
        _init: Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let sidebar =
            Sidebar::builder().launch(FIRST).forward(sender.input_sender(), WindowInput::Show);
        let stack =
            gtk::Stack::builder().transition_type(gtk::StackTransitionType::Crossfade).build();
        let updates =
            Updates::builder().launch(()).forward(sidebar.sender(), SidebarInput::Updates);
        let search = Search::builder().launch(()).detach();
        let installed = Installed::builder().launch(()).detach();
        let groups = Groups::builder().launch(()).detach();
        let repositories = Repositories::builder().launch(()).detach();
        let history = History::builder().launch(()).detach();
        let merge = Merge::builder().launch(()).detach();
        let keys = Keys::builder().launch(()).detach();
        let transaction = TransactionScreen::builder()
            .launch_with_broker((), &transaction::REQUESTS)
            .forward(sender.input_sender(), WindowInput::Transaction);
        for screen in Screen::ALL {
            let widget: gtk::Widget = match screen {
                Screen::Updates => updates.widget().clone().upcast(),
                Screen::Search => search.widget().clone().upcast(),
                Screen::Installed => installed.widget().clone().upcast(),
                Screen::Groups => groups.widget().clone().upcast(),
                Screen::Repositories => repositories.widget().clone().upcast(),
                Screen::History => history.widget().clone().upcast(),
                Screen::Transaction => transaction.widget().clone().upcast(),
                Screen::Keys => keys.widget().clone().upcast(),
                Screen::Merge => merge.widget().clone().upcast(),
            };
            stack.add_named(&widget, Some(screen.name()));
        }
        stack.set_visible_child_name(FIRST.name());

        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(sidebar.widget())
            .build();
        let (sidebar_view, sidebar_header) = toolbar(&scrolled);
        sidebar_header.pack_end(&main_menu());
        let sidebar_page =
            adw::NavigationPage::builder().title("piko").child(&sidebar_view).build();
        let refresh = gtk::Button::builder()
            .icon_name("view-refresh-symbolic")
            .action_name(format!("win.{}", shortcuts::REFRESH))
            .visible(FIRST == Screen::Updates)
            .build();
        accessible::name(&refresh, &tr!("gui-refresh"));
        let (content_view, header) = toolbar(&stack);
        let (bar, selection_bar) = selection_bar();
        content_view.add_bottom_bar(&bar);
        content_view.set_reveal_bottom_bars(false);
        header.pack_start(&refresh);
        let (search_entry, search_filters) = search.model().header();
        search_filters.set_visible(FIRST == Screen::Search);
        header.pack_start(&search_filters);
        let content =
            adw::NavigationPage::builder().title(FIRST.title()).child(&content_view).build();
        let split = adw::NavigationSplitView::builder()
            .sidebar(&sidebar_page)
            .content(&content)
            .min_sidebar_width(220.0)
            .build();
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&split));
        root.set_content(Some(&toasts));
        if let Ok(condition) = adw::BreakpointCondition::parse(COLLAPSE_BELOW) {
            let breakpoint = adw::Breakpoint::new(condition);
            breakpoint.add_setter(&split, "collapsed", Some(&true.to_value()));
            root.add_breakpoint(breakpoint);
        }

        add_actions(&root, &sender);
        shortcuts::install(&relm4::main_application());
        let input = sender.input_sender().clone();
        selection::listen(move |event| input.send(WindowInput::Selection(event.clone())).is_ok());

        sender.spawn_oneshot_command(|| System::load().map(Arc::new));

        let parts = Parts {
            sidebar,
            updates,
            search,
            installed,
            groups,
            repositories,
            history,
            merge,
            keys,
            transaction,
        };
        ComponentParts {
            model: Self { screen: FIRST, previous: FIRST, parts },
            widgets: WindowWidgets {
                stack,
                content,
                split,
                refresh,
                header,
                search_entry,
                search_filters,
                window: root.clone(),
                content_view,
                selection: selection_bar,
                toasts,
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
            WindowInput::Show(screen) => {
                self.show(widgets, screen);
                plan_selection(screen);
            }
            WindowInput::Select(screen) => {
                self.select(widgets, screen);
                plan_selection(screen);
            }
            WindowInput::ShowGroup(name) => {
                self.select(widgets, Screen::Groups);
                self.parts.groups.emit(GroupsInput::Show(name));
            }
            WindowInput::Transaction(TransactionOutput::Started) => {
                if self.screen != Screen::Transaction {
                    self.previous = self.screen;
                }
                self.parts.sidebar.emit(SidebarInput::Transaction(true));
                self.select(widgets, Screen::Transaction);
            }
            WindowInput::Transaction(TransactionOutput::Ended { changed }) => {
                self.parts.sidebar.emit(SidebarInput::Transaction(false));
                // The screens show the system as the transaction left it.
                if changed {
                    sender.spawn_oneshot_command(|| System::load().map(Arc::new));
                }
            }
            WindowInput::Transaction(TransactionOutput::Leave) => {
                if self.screen == Screen::Transaction {
                    self.select(widgets, self.previous);
                }
            }
            WindowInput::Transaction(TransactionOutput::History) => {
                self.select(widgets, Screen::History);
            }
            WindowInput::Selection(selection::Event::Changed) => self.show_selection(widgets),
            WindowInput::Selection(selection::Event::Refused { names, kind }) => {
                let title = match kind {
                    Kind::Install => tr!("gui-selection-holds-removals"),
                    Kind::Remove => tr!("gui-selection-holds-installs"),
                };
                let toast = adw::Toast::builder()
                    .title(title)
                    .use_markup(false)
                    .button_label(tr!("gui-selection-replace"))
                    .build();
                toast.connect_button_clicked(move |_| selection::replace(&names, kind));
                widgets.toasts.add_toast(toast);
            }
            WindowInput::Selection(selection::Event::Full) => {
                let title = tr!("gui-selection-full", count = piko_dbus::MAX_TARGETS);
                widgets
                    .toasts
                    .add_toast(adw::Toast::builder().title(title).use_markup(false).build());
            }
        }
    }

    fn update_cmd(
        &mut self,
        loaded: Self::CommandOutput,
        _sender: ComponentSender<Self>,
        _root: &Self::Root,
    ) {
        // A mark the last transaction did is gone: an install that is installed, a removal that
        // is not. What it did not do stays marked, to try again.
        if let Ok(system) = &loaded {
            selection::prune(|name| system.local.get_str(name).is_some());
        }
        self.parts.load(&loaded);
    }
}

impl Window {
    /// Shows `screen`.
    fn show(&mut self, widgets: &WindowWidgets, screen: Screen) {
        self.screen = screen;
        widgets.stack.set_visible_child_name(screen.name());
        widgets.content.set_title(&screen.title());
        widgets.refresh.set_visible(screen == Screen::Updates);
        let searching = screen == Screen::Search;
        widgets.search_filters.set_visible(searching);
        widgets.header.set_title_widget(searching.then_some(&widgets.search_entry));
        // On the search screen, a key typed anywhere in the window goes to the field.
        widgets.search_entry.set_key_capture_widget(searching.then_some(&widgets.window));
        if searching {
            widgets.search_entry.grab_focus();
        }
        self.reveal_selection(widgets, !selection::current().is_empty());
        match screen {
            Screen::Keys => self.parts.keys.emit(KeysInput::Shown),
            Screen::Merge => self.parts.merge.emit(MergeInput::Shown),
            _ => {}
        }
        // When the window is collapsed, a selection in the sidebar opens the page.
        widgets.split.set_show_content(true);
    }

    /// Shows `screen`, and selects its row in the sidebar.
    fn select(&mut self, widgets: &WindowWidgets, screen: Screen) {
        self.show(widgets, screen);
        self.parts.sidebar.emit(SidebarInput::Select(screen));
    }

    /// Shows the bar of the selection when a package is marked, apart from on the transaction
    /// screen.
    fn reveal_selection(&self, widgets: &WindowWidgets, marked: bool) {
        widgets.content_view.set_reveal_bottom_bars(marked && self.screen != Screen::Transaction);
    }

    /// Sets the bar of the selection from the selection.
    fn show_selection(&self, widgets: &WindowWidgets) {
        let current = selection::current();
        let bar = &widgets.selection;
        let count = current.len();
        match current.kind() {
            Some(Kind::Install) => {
                bar.count.set_label(&tr!("gui-selection-install-count", count = count));
                bar.apply.set_label(&tr!("gui-selection-install"));
                bar.apply.set_css_classes(&["suggested-action"]);
            }
            Some(Kind::Remove) => {
                bar.count.set_label(&tr!("gui-selection-remove-count", count = count));
                bar.apply.set_label(&tr!("gui-selection-remove"));
                bar.apply.set_css_classes(&["destructive-action"]);
            }
            None => bar.popover.popdown(),
        }
        if bar.popover.is_visible() {
            fill_selection_list(&bar.list);
        }
        self.reveal_selection(widgets, !current.is_empty());
    }
}

/// Asks for the transaction of the selection when the user opens the transaction screen with
/// packages marked, so the screen shows their plan. The service plans with no password.
///
/// Only a navigation of the user calls it: the screen shows itself when a transaction starts,
/// and a request from there would ask again. A transaction that runs keeps the screen, which
/// shows it rather than the new request.
fn plan_selection(screen: Screen) {
    if screen == Screen::Transaction
        && let Some(request) = selection::current().request()
    {
        transaction::ask(request);
    }
}

/// The bar of the selection, and its widgets.
fn selection_bar() -> (gtk::ActionBar, SelectionBar) {
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .propagate_natural_width(true)
        .max_content_height(360)
        .child(&list)
        .build();
    let popover = gtk::Popover::builder().child(&scrolled).build();
    let shown = list.clone();
    popover.connect_show(move |_| fill_selection_list(&shown));
    let count = gtk::MenuButton::builder()
        .popover(&popover)
        .direction(gtk::ArrowType::Up)
        .css_classes(["flat"])
        .build();
    let clear = gtk::Button::builder().label(tr!("gui-selection-clear")).build();
    clear.connect_clicked(|_| selection::clear());
    let apply = gtk::Button::builder()
        .action_name(format!("win.{}", shortcuts::APPLY_SELECTION))
        .css_classes(["suggested-action"])
        .build();
    let bar = gtk::ActionBar::new();
    bar.pack_start(&count);
    bar.pack_end(&apply);
    bar.pack_end(&clear);
    (bar, SelectionBar { count, popover, list, apply })
}

/// Puts each marked package in `list`, with a button that removes its mark.
fn fill_selection_list(list: &gtk::ListBox) {
    list.remove_all();
    for name in selection::current().names() {
        let label = gtk::Label::builder()
            .label(name)
            .xalign(0.0)
            .hexpand(true)
            // An ellipsized label asks for the width of "…" alone. These widths give the list
            // room for a name: a longer one ends in "…".
            .width_chars(24)
            .max_width_chars(48)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        let unmark = gtk::Button::builder()
            .icon_name("window-close-symbolic")
            .valign(gtk::Align::Center)
            .css_classes(["flat", "circular"])
            .build();
        accessible::name(&unmark, &tr!("gui-selection-unmark", name = name));
        let owned = name.to_owned();
        unmark.connect_clicked(move |_| selection::unmark(&owned));
        let content = gtk::Box::builder()
            .spacing(12)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(12)
            .margin_end(6)
            .build();
        content.append(&label);
        content.append(&unmark);
        list.append(&gtk::ListBoxRow::builder().activatable(false).child(&content).build());
    }
}

/// The actions of the window and of the application that the menu and the shortcuts start.
fn add_actions(window: &adw::ApplicationWindow, sender: &ComponentSender<Window>) {
    let search = gtk::gio::SimpleAction::new(shortcuts::SEARCH, None);
    let input = sender.input_sender().clone();
    search.connect_activate(move |_, _| input.emit(WindowInput::Select(Screen::Search)));
    window.add_action(&search);

    let refresh = gtk::gio::SimpleAction::new(shortcuts::REFRESH, None);
    refresh.connect_activate(|_, _| transaction::ask(Request::Refresh));
    window.add_action(&refresh);

    let apply = gtk::gio::SimpleAction::new(shortcuts::APPLY_SELECTION, None);
    apply.connect_activate(|_, _| {
        if let Some(request) = selection::current().request() {
            transaction::ask(request);
        }
    });
    window.add_action(&apply);

    let install_files = gtk::gio::SimpleAction::new(shortcuts::INSTALL_FILES, None);
    let parent = window.clone();
    install_files.connect_activate(move |_, _| choose_package_files(&parent));
    window.add_action(&install_files);

    let screen = gtk::gio::SimpleAction::new(shortcuts::SCREEN, Some(gtk::glib::VariantTy::STRING));
    let input = sender.input_sender().clone();
    screen.connect_activate(move |_, parameter| {
        let name = parameter.and_then(gtk::glib::Variant::str);
        if let Some(screen) = name.and_then(Screen::named) {
            input.emit(WindowInput::Select(screen));
        }
    });
    window.add_action(&screen);

    let group =
        gtk::gio::SimpleAction::new(shortcuts::SHOW_GROUP, Some(gtk::glib::VariantTy::STRING));
    let input = sender.input_sender().clone();
    group.connect_activate(move |_, parameter| {
        if let Some(name) = parameter.and_then(gtk::glib::Variant::str) {
            input.emit(WindowInput::ShowGroup(name.to_owned()));
        }
    });
    window.add_action(&group);

    let application = relm4::main_application();
    let quit = gtk::gio::SimpleAction::new(shortcuts::QUIT, None);
    let app = application.clone();
    quit.connect_activate(move |_, _| app.quit());
    application.add_action(&quit);
}

/// The menu of the sidebar. Each item shows its shortcut.
fn main_menu() -> gtk::MenuButton {
    let menu = gtk::gio::Menu::new();
    menu.append(
        Some(&tr!("gui-menu-install-files")),
        Some(&format!("win.{}", shortcuts::INSTALL_FILES)),
    );
    menu.append(Some(&tr!("gui-refresh")), Some(&format!("win.{}", shortcuts::REFRESH)));
    let button = gtk::MenuButton::builder()
        .icon_name("open-menu-symbolic")
        .menu_model(&menu)
        .primary(true)
        .build();
    accessible::name(&button, &tr!("gui-menu"));
    button
}

/// Asks the user for package files, and asks the service to install them.
fn choose_package_files(window: &adw::ApplicationWindow) {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(&tr!("gui-files-filter")));
    for pattern in ["*.pkg.tar.zst", "*.pkg.tar.gz", "*.pkg.tar"] {
        filter.add_pattern(pattern);
    }
    let filters = gtk::gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);
    let dialog = gtk::FileDialog::builder()
        .title(tr!("gui-files-title"))
        .accept_label(tr!("gui-files-accept"))
        .filters(&filters)
        .default_filter(&filter)
        .modal(true)
        .build();
    dialog.open_multiple(Some(window), None::<&gtk::gio::Cancellable>, |chosen| {
        // A dismissed dialog is an error with nothing to report.
        let Ok(files) = chosen else { return };
        let paths: Vec<_> = (0..files.n_items())
            .filter_map(|index| files.item(index).and_downcast::<gtk::gio::File>())
            .filter_map(|file| file.path())
            .collect();
        if !paths.is_empty() {
            transaction::ask(Request::InstallFiles(paths));
        }
    });
}

/// `content` under a header bar, and the header bar. The header bar takes its title from the
/// navigation page that holds it.
fn toolbar(content: &impl IsA<gtk::Widget>) -> (adw::ToolbarView, adw::HeaderBar) {
    let view = adw::ToolbarView::builder().content(content).build();
    let header = adw::HeaderBar::new();
    view.add_top_bar(&header);
    (view, header)
}
