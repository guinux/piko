//! The main window: the sidebar beside the page of the selected screen.
//!
//! The window reads the system once, on a worker thread, and gives the result to each screen.
//! Under the page, a bar shows the packages the selection marks, and starts the transaction
//! that installs or removes them. A transaction shows in a dialog over the window.

use std::sync::Arc;

use relm4::adw::prelude::*;
use relm4::{
    Component, ComponentController, ComponentParts, ComponentSender, Controller, adw, gtk,
};

use crate::accessible;
use crate::background::{self, Unattended};
use crate::check::{self, Ending};
use crate::i18n::tr;
use crate::preferences;
use crate::screen::Screen;
use crate::screens::groups::{Groups, GroupsInput};
use crate::screens::history::{History, HistoryInput};
use crate::screens::home::{Home, HomeInput, HomeOutput};
use crate::screens::installed::{Installed, InstalledInput};
use crate::screens::keys::{Keys, KeysInput};
use crate::screens::merge::{Merge, MergeInput};
use crate::screens::repositories::{Repositories, RepositoriesInput};
use crate::screens::search::{Search, SearchInput};
use crate::screens::updates::{Updates, UpdatesInput};
use crate::selection::{self, Kind};
use crate::shortcuts;
use crate::sidebar::{Sidebar, SidebarInput};
use crate::system::{self, Loaded, Reads, Stamp, System};
use crate::transaction::client::Request;
use crate::transaction::{self, TransactionDialog, TransactionInput, TransactionOutput};
use crate::widgets::boxed_list;
use crate::window_size;

/// The screen the window opens on.
const FIRST: Screen = Screen::Home;

/// The width under which the sidebar and the page no longer fit side by side. The window then
/// shows one of them at a time, with a back button on the page.
const COLLAPSE_BELOW: &str = "max-width: 600sp";

/// The main window, and the screen it shows.
#[derive(Debug)]
pub(crate) struct Window {
    screen: Screen,
    latest: Option<Loaded>,
    reads: Reads,
    /// The screens that have not had the last read of the system. Each gets it when it shows.
    stale: Vec<Screen>,
    /// Whether a transaction runs to its end with no more answer from the user, which the
    /// close handler of the window reads.
    unattended: Unattended,
    /// The components of the window. A component stops when its controller is dropped.
    parts: Parts,
}

#[derive(Debug)]
struct Parts {
    sidebar: Controller<Sidebar>,
    home: Controller<Home>,
    updates: Controller<Updates>,
    search: Controller<Search>,
    installed: Controller<Installed>,
    groups: Controller<Groups>,
    repositories: Controller<Repositories>,
    history: Controller<History>,
    merge: Controller<Merge>,
    keys: Controller<Keys>,
    transaction: Controller<TransactionDialog>,
}

impl Parts {
    fn widget(&self, screen: Screen) -> gtk::Widget {
        match screen {
            Screen::Home => self.home.widget().clone().upcast(),
            Screen::Updates => self.updates.widget().clone().upcast(),
            Screen::Search => self.search.widget().clone().upcast(),
            Screen::Installed => self.installed.widget().clone().upcast(),
            Screen::Groups => self.groups.widget().clone().upcast(),
            Screen::Repositories => self.repositories.widget().clone().upcast(),
            Screen::History => self.history.widget().clone().upcast(),
            Screen::Keys => self.keys.widget().clone().upcast(),
            Screen::Merge => self.merge.widget().clone().upcast(),
        }
    }

    /// Gives `loaded` to `screen`, when it reads the system.
    fn load(&self, screen: Screen, loaded: &Loaded) {
        match screen {
            Screen::Home => self.home.emit(HomeInput::Loaded(loaded.clone())),
            Screen::Updates => self.updates.emit(UpdatesInput::Loaded(loaded.clone())),
            Screen::Search => self.search.emit(SearchInput::Loaded(loaded.clone())),
            Screen::Installed => self.installed.emit(InstalledInput::Loaded(loaded.clone())),
            Screen::Groups => self.groups.emit(GroupsInput::Loaded(loaded.clone())),
            Screen::Repositories => {
                self.repositories.emit(RepositoriesInput::Loaded(loaded.clone()));
            }
            Screen::History => self.history.emit(HistoryInput::Loaded(loaded.clone())),
            // These screens ask the service, when they show.
            Screen::Keys | Screen::Merge => {}
        }
    }

    /// Gives `loaded` to the transaction dialog, and tells the screens that ask the service that
    /// their lists are old. `screen` is the one that shows: it alone asks again now.
    fn reload(&self, loaded: &Loaded, screen: Screen) {
        self.transaction.emit(TransactionInput::Loaded(loaded.clone()));
        // A transaction can change the keyring: a keyring package runs `pacman-key` in its
        // scriptlet.
        self.keys.emit(KeysInput::Reload { shown: screen == Screen::Keys });
        // A transaction can leave a `.pacnew`. A hidden screen still counts the files again for
        // the sidebar, when the service lists them with no password.
        self.merge.emit(MergeInput::Reload { shown: screen == Screen::Merge });
    }
}

#[derive(Debug)]
pub(crate) enum WindowInput {
    Show(Screen),
    /// Show this screen, and select its row in the sidebar: a shortcut asks for it.
    Select(Screen),
    /// Show the window and the available updates, as the disk has them now: the icon of the
    /// panel asks for it, after a check that the window has not read.
    ShowUpdates,
    /// Check for updates: a button or a shortcut asks for it.
    Check,
    /// The check for updates ended.
    Checked(Ending),
    /// Show the members of the group of this name: a link of the details asks for it.
    ShowGroup(String),
    /// The user came back to the window: another tool can have changed the system since.
    Active,
    /// The files of the system have these dates, found for this read of the system.
    Dated(u64, Stamp),
    /// What the home screen asks for, or found.
    Home(HomeOutput),
    /// The service listed this many pending files.
    Pending(usize),
    /// What the transaction dialog reports.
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
    header: adw::HeaderBar,
    /// The search field of the search screen, the title of the header bar on that screen.
    search_entry: gtk::SearchEntry,
    /// The filter button of the search screen, in the header bar on that screen.
    search_filters: gtk::ToggleButton,
    /// The window, which sends the keys typed on the search screen to its field.
    window: adw::ApplicationWindow,
    /// The page and its bars, which shows the bar of the selection.
    content_view: adw::ToolbarView,
    selection: SelectionBar,
    /// The overlay that shows a toast over the window.
    toasts: adw::ToastOverlay,
    /// The toast that shows while a check for updates runs.
    checking: Option<adw::Toast>,
    /// The dialog that shows the transaction, until it closes.
    transaction: Option<adw::Dialog>,
}

/// The bar under the page: what the selection marks, and the buttons that apply or clear it.
#[derive(Debug)]
struct SelectionBar {
    /// The count of the marked packages, which opens their list.
    count: gtk::MenuButton,
    popover: gtk::Popover,
    /// The marked packages, each with a button that removes its mark. Built when the popover
    /// shows.
    list: gtk::ListBox,
    apply: gtk::Button,
}

impl Component for Window {
    type Input = WindowInput;
    type Output = ();
    type Init = ();
    type Root = adw::ApplicationWindow;
    type Widgets = WindowWidgets;
    type CommandOutput = (u64, Loaded);

    fn init_root() -> Self::Root {
        // The icon the desktop file names, which `data/icons/` installs.
        gtk::Window::set_default_icon_name(crate::APPLICATION_ID);
        // The icons the frontend carries (`data/piko-gui.gresource.xml`), which `main`
        // registers. The icon theme does not read them by itself.
        if let Some(display) = gtk::gdk::Display::default() {
            gtk::IconTheme::for_display(&display).add_resource_path(crate::ICONS);
        }
        let size = window_size::restore();
        adw::ApplicationWindow::builder()
            .title("piko")
            .default_width(size.width)
            .default_height(size.height)
            .maximized(size.maximized)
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
        // Each screen asks for its own width: the history, the widest one, would otherwise make
        // every screen wider than a collapsed window. Each asks for its own height too: GTK
        // would otherwise measure the rows of every hidden screen to size the one that shows.
        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .hhomogeneous(false)
            .vhomogeneous(false)
            .build();
        let updates = Updates::builder()
            .launch(())
            .forward(sidebar.sender(), |count| SidebarInput::Count(Screen::Updates, count));
        let search = Search::builder().launch(()).detach();
        let (search_entry, search_filters) = search.model().header();
        let home = Home::builder()
            .launch(search_entry.clone())
            .forward(sender.input_sender(), WindowInput::Home);
        let installed = Installed::builder().launch(()).detach();
        let groups = Groups::builder().launch(()).detach();
        let repositories = Repositories::builder().launch(()).detach();
        let history = History::builder().launch(()).detach();
        let merge =
            Merge::builder().launch(()).forward(sender.input_sender(), WindowInput::Pending);
        let keys = Keys::builder().launch(()).detach();
        let transaction = TransactionDialog::builder()
            .launch_with_broker((), &transaction::REQUESTS)
            .forward(sender.input_sender(), WindowInput::Transaction);
        let parts = Parts {
            sidebar,
            home,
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
        for screen in Screen::ALL {
            stack.add_named(&parts.widget(screen), Some(screen.name()));
        }
        stack.set_visible_child_name(FIRST.name());

        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(parts.sidebar.widget())
            .build();
        let (sidebar_view, sidebar_header) = toolbar(&scrolled);
        sidebar_header.pack_end(&main_menu());
        let sidebar_page =
            adw::NavigationPage::builder().title("piko").child(&sidebar_view).build();
        let (content_view, header) = toolbar(&stack);
        let (bar, selection_bar) = selection_bar();
        content_view.add_bottom_bar(&bar);
        content_view.set_reveal_bottom_bars(false);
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
        // The user can type a search as soon as the window opens.
        parts.home.model().field().grab_focus();
        collapse_when_narrow(&root, &split);

        let unattended = Unattended::default();
        background::install(&root, &unattended);
        let input = sender.input_sender().clone();
        root.connect_is_active_notify(move |window| {
            if window.is_active() {
                let _ = input.send(WindowInput::Active);
            }
        });
        add_actions(&root, &sender);
        shortcuts::install(&relm4::main_application());
        let input = sender.input_sender().clone();
        selection::listen(move |event| input.send(WindowInput::Selection(event.clone())).is_ok());

        let mut reads = Reads::default();
        read_system(&mut reads, &sender);

        ComponentParts {
            model: Self {
                screen: FIRST,
                latest: None,
                reads,
                stale: Vec::new(),
                unattended,
                parts,
            },
            widgets: WindowWidgets {
                stack,
                content,
                split,
                header,
                search_entry,
                search_filters,
                window: root,
                content_view,
                selection: selection_bar,
                toasts,
                checking: None,
                transaction: None,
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
            WindowInput::Show(screen) => self.show(widgets, screen),
            WindowInput::Select(screen) => self.select(widgets, screen),
            WindowInput::ShowUpdates => {
                self.select(widgets, Screen::Updates);
                // The first read runs already.
                if self.latest.is_some() {
                    read_system(&mut self.reads, &sender);
                }
            }
            // A transaction changes the files as it runs, and its end reads the system again.
            WindowInput::Active if widgets.transaction.is_none() => match &self.latest {
                Some(Ok(system)) => {
                    let (dbpath, read) = (system.dbpath.clone(), self.reads.last());
                    let input = sender.input_sender().clone();
                    relm4::spawn_blocking(move || {
                        let _ = input.send(WindowInput::Dated(read, Stamp::of(&dbpath)));
                    });
                }
                // The user can have corrected what stopped the last read, as `pacman.conf`.
                Some(Err(_)) => read_system(&mut self.reads, &sender),
                None => {}
            },
            WindowInput::Active => {}
            WindowInput::Dated(read, stamp) => {
                let changed = matches!(&self.latest, Some(Ok(system)) if system.stamp != stamp);
                if changed && self.reads.is_last(read) {
                    read_system(&mut self.reads, &sender);
                }
            }
            WindowInput::Check => start_check(widgets, &sender),
            WindowInput::Checked(ending) => {
                end_check(widgets);
                match ending {
                    // The files of the system did not change, so no date tells the window.
                    Ending::Complete => read_system(&mut self.reads, &sender),
                    Ending::Incomplete => {
                        read_system(&mut self.reads, &sender);
                        say(widgets, &tr!("gui-check-incomplete"));
                    }
                    // Without `piko-updates`, only the service can download the databases.
                    Ending::Missing => transaction::ask(Request::Refresh { force: false }),
                    Ending::Failed(reason) => {
                        say(widgets, &tr!("gui-check-failed", reason = reason));
                    }
                }
            }
            WindowInput::ShowGroup(name) => {
                self.select(widgets, Screen::Groups);
                self.parts.groups.emit(GroupsInput::Show(name));
            }
            WindowInput::Home(output) => self.follow(widgets, output),
            // The sidebar and the home screen both show the count.
            WindowInput::Pending(count) => {
                self.parts.sidebar.emit(SidebarInput::Count(Screen::Merge, count));
                self.parts.home.emit(HomeInput::Pending(count));
            }
            WindowInput::Transaction(TransactionOutput::Started) => {
                self.present_transaction(widgets);
            }
            WindowInput::Transaction(TransactionOutput::Unattended) => self.unattended.start(),
            WindowInput::Transaction(TransactionOutput::Away) => {
                background::confirm(&widgets.window, &self.unattended);
            }
            WindowInput::Transaction(TransactionOutput::Hide) => {
                background::hide(&widgets.window, &self.unattended);
            }
            WindowInput::Transaction(TransactionOutput::Ended { changed, ending }) => {
                background::ended(&widgets.window, &self.unattended, ending.as_ref());
                // The screens show the system as the transaction left it.
                if changed {
                    read_system(&mut self.reads, &sender);
                }
            }
            // The dialog cannot close on its own: it decided to close.
            WindowInput::Transaction(TransactionOutput::Leave) => leave_transaction(widgets),
            WindowInput::Transaction(TransactionOutput::Locked(path)) => {
                leave_transaction(widgets);
                let input = self.parts.transaction.sender();
                transaction::pages::locked(path.as_deref(), &widgets.window, input);
            }
            WindowInput::Transaction(TransactionOutput::History) => {
                leave_transaction(widgets);
                self.select(widgets, Screen::History);
            }
            WindowInput::Transaction(TransactionOutput::ShowPending(path)) => {
                leave_transaction(widgets);
                self.parts.merge.emit(MergeInput::Reveal(path));
                self.select(widgets, Screen::Merge);
            }
            WindowInput::Selection(selection::Event::Changed) => Self::show_selection(widgets),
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
                say(widgets, &tr!("gui-selection-full", count = piko_dbus::MAX_TARGETS));
            }
        }
    }

    fn update_cmd(
        &mut self,
        (read, loaded): Self::CommandOutput,
        _sender: ComponentSender<Self>,
        _root: &Self::Root,
    ) {
        if !self.reads.is_last(read) {
            if let Ok(older) = loaded {
                system::release(older);
            }
            return;
        }
        // Each screen says so already.
        if let (Some(Err(last)), Err(reason)) = (&self.latest, &loaded)
            && last == reason
        {
            return;
        }
        // A mark that a transaction which stopped, or another tool, did is gone: an install that
        // is installed now, a removal that is not. What is left stays marked, to try again.
        if let Ok(system) = &loaded {
            let before = self.latest.as_ref().and_then(|latest| latest.as_ref().ok());
            selection::prune(
                |name| before.is_none_or(|before| before.local.get_str(name).is_some()),
                |name| system.local.get_str(name).is_some(),
            );
        }
        self.parts.reload(&loaded, self.screen);
        if let Some(Ok(replaced)) = self.latest.replace(loaded) {
            system::release(replaced);
        }
        // Only the screen that shows reads the system now, and each other screen when it shows.
        // Building every list at once, about 1500 installed packages and the groups of every
        // repository, stops the main loop for half a second: while the window opens, or behind
        // the end page of a transaction.
        self.stale = Screen::ALL.to_vec();
        self.refresh(self.screen);
        // The sidebar shows the count of the updates, which these two screens alone find. The home
        // screen finds it on a worker thread, and has few widgets to build.
        if self.screen != Screen::Updates {
            self.refresh(Screen::Home);
        }
    }
}

impl Window {
    fn show(&mut self, widgets: &WindowWidgets, screen: Screen) {
        self.screen = screen;
        widgets.stack.set_visible_child_name(screen.name());
        widgets.content.set_title(&screen.title());
        let searching = screen == Screen::Search;
        widgets.search_filters.set_visible(searching);
        widgets.header.set_title_widget(searching.then_some(&widgets.search_entry));
        self.refresh(screen);
        // On the search screen, a key typed anywhere in the window goes to the field.
        widgets.search_entry.set_key_capture_widget(searching.then_some(&widgets.window));
        if searching {
            widgets.search_entry.grab_focus();
        }
        match screen {
            Screen::Home => self.parts.home.emit(HomeInput::Shown),
            Screen::Updates => self.parts.updates.emit(UpdatesInput::Shown),
            Screen::Keys => self.parts.keys.emit(KeysInput::Shown),
            Screen::Merge => self.parts.merge.emit(MergeInput::Shown),
            _ => {}
        }
        // When the window is collapsed, a selection in the sidebar opens the page.
        widgets.split.set_show_content(true);
    }

    /// Shows the transaction in a dialog over the window, unless one shows it already.
    fn present_transaction(&self, widgets: &mut WindowWidgets) {
        if widgets.transaction.is_some() {
            return;
        }
        let content = self.parts.transaction.widget();
        // The last dialog can still hold the content while it closes.
        let closing = content.ancestor(adw::Dialog::static_type());
        if let Some(closing) = closing.and_downcast::<adw::Dialog>() {
            closing.set_child(gtk::Widget::NONE);
        }
        let dialog = transaction::dialog(content, self.parts.transaction.sender());
        dialog.present(Some(&widgets.window));
        widgets.transaction = Some(dialog);
        self.parts.transaction.emit(TransactionInput::Presented);
    }

    /// Does what the home screen asks for.
    fn follow(&mut self, widgets: &WindowWidgets, output: HomeOutput) {
        match output {
            HomeOutput::Show(screen) => self.select(widgets, screen),
            HomeOutput::ShowKind(reason) => {
                self.select(widgets, Screen::Installed);
                self.parts.installed.emit(InstalledInput::ShowKind(reason));
            }
            HomeOutput::ShowTransaction(key) => {
                self.select(widgets, Screen::History);
                self.parts.history.emit(HistoryInput::Reveal(key));
            }
            HomeOutput::Search => {
                // A letter typed before the focus moved asks again.
                if self.screen != Screen::Search {
                    self.select(widgets, Screen::Search);
                }
                // The focus selects the text, and the next letter would replace it.
                widgets.search_entry.set_position(-1);
                self.parts.home.emit(HomeInput::Searched);
            }
            HomeOutput::Updates(count) => {
                self.parts.sidebar.emit(SidebarInput::Count(Screen::Updates, count));
            }
        }
    }

    /// Gives `screen` the last read of the system, when it has not had it.
    fn refresh(&mut self, screen: Screen) {
        if let Some(index) = self.stale.iter().position(|each| *each == screen) {
            self.stale.swap_remove(index);
            if let Some(loaded) = &self.latest {
                self.parts.load(screen, loaded);
            }
        }
    }

    /// Shows `screen`, and selects its row in the sidebar.
    fn select(&mut self, widgets: &WindowWidgets, screen: Screen) {
        self.show(widgets, screen);
        self.parts.sidebar.emit(SidebarInput::Select(screen));
    }

    fn show_selection(widgets: &WindowWidgets) {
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
        // The bar shows while a package is marked.
        widgets.content_view.set_reveal_bottom_bars(!current.is_empty());
    }
}

/// Closes the dialog that shows the transaction.
fn leave_transaction(widgets: &mut WindowWidgets) {
    if let Some(dialog) = widgets.transaction.take() {
        dialog.force_close();
    }
}

/// Shows `title` in a toast over the window.
fn say(widgets: &WindowWidgets, title: &str) {
    widgets.toasts.add_toast(adw::Toast::builder().title(title).use_markup(false).build());
}

/// Asks `piko-updates` for a check, and says that it runs. The action that starts a check is
/// disabled until the end, and the buttons that start it with it.
fn start_check(widgets: &mut WindowWidgets, sender: &ComponentSender<Window>) {
    if widgets.checking.is_some() {
        return;
    }
    enable_check(widgets, false);
    // No timeout: the end of the check removes the toast.
    let toast =
        adw::Toast::builder().title(tr!("gui-check-runs")).use_markup(false).timeout(0).build();
    widgets.toasts.add_toast(toast.clone());
    widgets.checking = Some(toast);
    let input = sender.input_sender().clone();
    gtk::glib::spawn_future_local(async move {
        // The window has gone when nothing receives the ending.
        let _ = input.send(WindowInput::Checked(check::run().await));
    });
}

fn end_check(widgets: &mut WindowWidgets) {
    if let Some(toast) = widgets.checking.take() {
        toast.dismiss();
    }
    enable_check(widgets, true);
}

fn enable_check(widgets: &WindowWidgets, enabled: bool) {
    let action = widgets.window.lookup_action(shortcuts::CHECK);
    if let Some(action) = action.and_downcast::<gtk::gio::SimpleAction>() {
        action.set_enabled(enabled);
    }
}

/// Reads the system on a worker thread. The window drops the result of a read started before
/// another one.
fn read_system(reads: &mut Reads, sender: &ComponentSender<Window>) {
    let read = reads.start();
    sender.spawn_oneshot_command(move || (read, System::load().map(Arc::new)));
}

fn collapse_when_narrow(root: &adw::ApplicationWindow, split: &adw::NavigationSplitView) {
    if let Ok(condition) = adw::BreakpointCondition::parse(COLLAPSE_BELOW) {
        let breakpoint = adw::Breakpoint::new(condition);
        breakpoint.add_setter(split, "collapsed", Some(&true.to_value()));
        root.add_breakpoint(breakpoint);
    }
}

fn selection_bar() -> (gtk::ActionBar, SelectionBar) {
    let list = boxed_list();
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

    let check = gtk::gio::SimpleAction::new(shortcuts::CHECK, None);
    let input = sender.input_sender().clone();
    check.connect_activate(move |_, _| input.emit(WindowInput::Check));
    window.add_action(&check);

    let refresh = gtk::gio::SimpleAction::new(shortcuts::REFRESH, None);
    refresh.connect_activate(|_, _| transaction::ask(Request::Refresh { force: true }));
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

    let shortcuts_dialog = gtk::gio::SimpleAction::new(shortcuts::SHORTCUTS, None);
    let parent = window.clone();
    shortcuts_dialog.connect_activate(move |_, _| shortcuts::dialog().present(Some(&parent)));
    window.add_action(&shortcuts_dialog);

    let preferences = gtk::gio::SimpleAction::new(shortcuts::PREFERENCES, None);
    let parent = window.clone();
    preferences.connect_activate(move |_, _| preferences::dialog().present(Some(&parent)));
    window.add_action(&preferences);

    let about = gtk::gio::SimpleAction::new(shortcuts::ABOUT, None);
    let parent = window.clone();
    about.connect_activate(move |_, _| about_dialog().present(Some(&parent)));
    window.add_action(&about);

    let application = relm4::main_application();
    let quit = gtk::gio::SimpleAction::new(shortcuts::QUIT, None);
    let app = application.clone();
    // Closing the window stops the application, and asks first while a transaction runs on its
    // own.
    quit.connect_activate(move |_, _| match app.active_window() {
        Some(window) => window.close(),
        None => app.quit(),
    });
    application.add_action(&quit);

    let updates = gtk::gio::SimpleAction::new(shortcuts::SHOW_UPDATES, None);
    let app = application.clone();
    let parent = window.clone();
    let input = sender.input_sender().clone();
    updates.connect_activate(move |_, _| {
        // An application that the bus starts for an action gets no activation of its own, and
        // Relm4 shows the window when it is activated.
        app.activate();
        parent.present();
        input.emit(WindowInput::ShowUpdates);
    });
    application.add_action(&updates);
}

/// The menu of the sidebar. Each item shows its shortcut. The actions on the system come
/// first, then the help, as the GNOME guidelines order a main menu.
fn main_menu() -> gtk::MenuButton {
    let system = gtk::gio::Menu::new();
    system.append(
        Some(&tr!("gui-menu-install-files")),
        Some(&format!("win.{}", shortcuts::INSTALL_FILES)),
    );
    system.append(Some(&tr!("gui-refresh")), Some(&format!("win.{}", shortcuts::REFRESH)));
    let help = gtk::gio::Menu::new();
    help.append(Some(&tr!("gui-preferences")), Some(&format!("win.{}", shortcuts::PREFERENCES)));
    help.append(Some(&tr!("gui-shortcuts")), Some(&format!("win.{}", shortcuts::SHORTCUTS)));
    help.append(Some(&tr!("gui-menu-about")), Some(&format!("win.{}", shortcuts::ABOUT)));
    let menu = gtk::gio::Menu::new();
    menu.append_section(None, &system);
    menu.append_section(None, &help);
    let button = gtk::MenuButton::builder()
        .icon_name("open-menu-symbolic")
        .menu_model(&menu)
        .primary(true)
        .build();
    accessible::name(&button, &tr!("gui-menu"));
    button
}

/// The author of piko, whom the about dialog names.
const AUTHOR: &str = "Guillaume Benoit";

/// The about dialog: the name, the icon and the version of the application, and where its
/// source and its issues are.
fn about_dialog() -> adw::AboutDialog {
    let repository = env!("CARGO_PKG_REPOSITORY");
    adw::AboutDialog::builder()
        .application_name("piko")
        .application_icon(crate::APPLICATION_ID)
        .version(env!("CARGO_PKG_VERSION"))
        .developer_name(AUTHOR)
        .developers([AUTHOR])
        .copyright(format!("© 2026 {AUTHOR}"))
        .comments(tr!("gui-about-comments"))
        .website(repository)
        .issue_url(format!("{repository}/issues"))
        .license(tr!("gui-about-license"))
        .build()
}

/// The names of the package files the file dialog shows: one for each format piko decodes,
/// zstd, gzip, xz and an uncompressed tar.
const PACKAGE_FILES: [&str; 4] = ["*.pkg.tar.zst", "*.pkg.tar.gz", "*.pkg.tar.xz", "*.pkg.tar"];

/// Asks the user for package files, and asks the service to install them.
fn choose_package_files(window: &adw::ApplicationWindow) {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(&tr!("gui-files-filter")));
    for pattern in PACKAGE_FILES {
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

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use alpm_types::PackageFileName;

    use super::*;

    /// The file dialog shows a package file of each format piko decodes, and of no other one.
    #[test]
    fn the_file_dialog_shows_each_format_piko_decodes() {
        let suffixes = ["", ".gz", ".zst", ".xz", ".bz2", ".lz4", ".lz", ".lzo", ".lrz", ".Z"];
        for suffix in suffixes {
            let file = format!("vim-9.1.0-1-x86_64.pkg.tar{suffix}");
            let parsed: PackageFileName = file.parse().unwrap();
            let decoded = piko_db::compression::from_extension(parsed.compression()).is_ok();
            let shown = PACKAGE_FILES
                .iter()
                .any(|pattern| pattern.strip_prefix('*').is_some_and(|end| file.ends_with(end)));
            assert_eq!(shown, decoded, "{file}");
        }
    }
}
