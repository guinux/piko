//! A list beside the details of the row selected in it, with a handle between the two.
//!
//! A pane too narrow for both shows one at a time: the details slide over the list, and their
//! back button returns to it. Each screen that lists packages shows their details in a
//! [`SidePane`]. A screen that always has a row selected, such as the history, puts its own details
//! in a [`PinnedPane`].

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use relm4::adw::prelude::*;
use relm4::{Component, ComponentController, Controller, adw, gtk};

use crate::accessible;
use crate::details::{Details, DetailsInput, DetailsOutput};
use crate::i18n::tr;
use crate::package_list::{PackageKey, PackageList};
use crate::system::System;

/// The width of a list of packages when the details first show, in pixels. The user moves the
/// handle between the two panes to change it.
const LIST_WIDTH: i32 = 420;

/// The narrowest the list gets beside the details, in pixels.
const LIST_MIN_WIDTH: i32 = 240;

/// The width up to which the details slide over the list: beside it, they would be narrower
/// than their own header.
const ONE_AT_A_TIME: &str = "max-width: 720sp";

/// The smallest size of the pane, in pixels. `adw::BreakpointBin` takes none from its child:
/// the width is what a window at its narrowest gives a screen.
const MIN_SIZE: (i32, i32) = (360, 200);

/// The name of the page that shows the list, and the details beside it when both fit.
const LIST: &str = "list";
/// The name of the page that shows the details alone.
const DETAILS: &str = "details";

/// The list and the details. The details stay hidden until a package is shown: the list takes
/// the whole width until then.
#[derive(Debug)]
pub(crate) struct SidePane {
    /// The widgets, and what they show.
    layout: Layout,
    details: Controller<Details>,
}

impl SidePane {
    /// A pane with `list` on the start side, `width` pixels wide when the details first show.
    /// `closed` runs when the user closes the details: the screen takes the selection off the
    /// row, so a click on the same row opens them again.
    pub(crate) fn new(
        list: &impl IsA<gtk::Widget>,
        width: i32,
        closed: impl Fn() + 'static,
    ) -> Self {
        let details = Details::builder().launch(());
        let layout = Layout::new(list, details.widget(), width, false);
        let closing = layout.clone();
        let details = details.connect_receiver(move |details, output| match output {
            DetailsOutput::Close => {
                closing.hide();
                details.emit(DetailsInput::Clear);
                closed();
            }
        });

        let pane = Self { layout, details };
        let arranged = pane.layout.clone();
        let input = pane.details.sender().clone();
        pane.connect_narrow(move |narrow| {
            arranged.arrange();
            input.emit(DetailsInput::Alone(narrow));
        });

        // Escape closes the details from the list too, and does nothing here when they are
        // hidden.
        let keys = gtk::ShortcutController::new();
        let shown = Rc::clone(&pane.layout.shown);
        let input = pane.details.sender().clone();
        keys.add_shortcut(gtk::Shortcut::new(
            gtk::ShortcutTrigger::parse_string("Escape"),
            Some(gtk::CallbackAction::new(move |_, _| {
                if !shown.get() {
                    return gtk::glib::Propagation::Proceed;
                }
                input.emit(DetailsInput::Close);
                gtk::glib::Propagation::Stop
            })),
        ));
        pane.layout.bin.add_controller(keys);
        pane
    }

    /// A pane beside `page`, which holds `list`. A row opens its details when it is selected,
    /// and, when the details would cover the list, only when it is clicked or on Enter.
    pub(crate) fn of_packages(list: &PackageList, page: &impl IsA<gtk::Widget>) -> Self {
        let pane = Self::new(page, LIST_WIDTH, list.release());
        pane.connect_narrow(list.open_on_activate());
        pane
    }

    /// Puts `top` above the list and the details, over the whole width. The details cover it
    /// too when they show alone.
    pub(crate) fn with_top(self, top: &impl IsA<gtk::Widget>) -> Self {
        self.layout.page.prepend(top);
        self
    }

    /// The pane, to put in a screen.
    pub(crate) const fn widget(&self) -> &adw::BreakpointBin {
        &self.layout.bin
    }

    /// Whether the list and the details show one at a time.
    pub(crate) fn is_narrow(&self) -> bool {
        self.layout.is_narrow()
    }

    /// Runs `changed` each time the pane starts or stops showing one side at a time.
    fn connect_narrow(&self, changed: impl Fn(bool) + 'static) {
        self.layout.connect_narrow(changed);
    }

    /// Shows the details of `key`, beside the list or over it.
    pub(crate) fn show(&self, system: &Arc<System>, key: PackageKey) {
        self.details.emit(DetailsInput::Show(Arc::clone(system), key));
        self.layout.show();
    }

    /// Shows the package shown, if any, again, as `system` has it after a transaction.
    pub(crate) fn reload(&self, system: &Arc<System>) {
        self.details.emit(DetailsInput::Reload(Arc::clone(system)));
    }

    /// Hides the details, so the list takes the whole width again.
    pub(crate) fn hide(&self) {
        self.layout.hide();
        self.details.emit(DetailsInput::Clear);
    }
}

/// A list, and details that always show beside it. A pane too narrow for both shows the list until
/// the user opens a row.
#[derive(Debug)]
pub(crate) struct PinnedPane {
    layout: Layout,
}

impl PinnedPane {
    /// A pane with `list` on the start side, `width` pixels wide, and `details` on the other one.
    pub(crate) fn new(
        list: &impl IsA<gtk::Widget>,
        details: &impl IsA<gtk::Widget>,
        width: i32,
    ) -> Self {
        let back =
            gtk::Button::builder().icon_name("go-previous-symbolic").css_classes(["flat"]).build();
        accessible::name(&back, &tr!("gui-details-back-to-list"));
        let bar = gtk::Box::builder().margin_top(6).margin_start(12).visible(false).build();
        bar.append(&back);
        let side = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .css_classes(["view"])
            .build();
        side.append(&bar);
        details.set_vexpand(true);
        side.append(details);

        let layout = Layout::new(list, &side, width, true);
        let arranged = layout.clone();
        layout.connect_narrow(move |narrow| {
            bar.set_visible(narrow);
            arranged.arrange();
        });
        let covered = layout.clone();
        back.connect_clicked(move |_| covered.hide());
        let keys = gtk::ShortcutController::new();
        for trigger in ["Escape", "<Alt>Left"] {
            let covered = layout.clone();
            keys.add_shortcut(gtk::Shortcut::new(
                gtk::ShortcutTrigger::parse_string(trigger),
                Some(gtk::CallbackAction::new(move |_, _| {
                    if !covered.is_narrow() || !covered.shown.get() {
                        return gtk::glib::Propagation::Proceed;
                    }
                    covered.hide();
                    gtk::glib::Propagation::Stop
                })),
            ));
        }
        layout.bin.add_controller(keys);
        Self { layout }
    }

    /// Puts `top` above the list and the details, over the whole width. The details cover it
    /// too when they show alone.
    pub(crate) fn with_top(self, top: &impl IsA<gtk::Widget>) -> Self {
        self.layout.page.prepend(top);
        self
    }

    /// The pane, to put in a screen.
    pub(crate) const fn widget(&self) -> &adw::BreakpointBin {
        &self.layout.bin
    }

    /// Shows the details over the list, when the pane is too narrow for both.
    pub(crate) fn open(&self) {
        self.layout.show();
    }
}

/// The widgets of the pane. Only the details move between the two layouts, so the list keeps
/// its scroll position and its focus.
#[derive(Clone, Debug)]
struct Layout {
    /// The whole pane, whose breakpoint is on when it is narrow.
    bin: adw::BreakpointBin,
    /// The page of the list and the page of the details.
    stack: gtk::Stack,
    /// What is above the list, and the two panes.
    page: gtk::Box,
    /// The list, and the details when both fit.
    paned: gtk::Paned,
    /// The page that holds the details when they show alone.
    alone: gtk::Box,
    details: gtk::Box,
    /// Whether the details show beside the list although the user opened none.
    pinned: bool,
    /// Whether the user opened the details.
    shown: Rc<Cell<bool>>,
    /// The width of the list beside the details, as the user left it.
    width: Rc<Cell<i32>>,
    /// Whether the details take the focus once they are mapped again: the move between the two
    /// layouts takes it from the widget that had it, and Escape would reach nothing.
    refocus: Rc<Cell<bool>>,
}

impl Layout {
    /// `list`, `width` pixels wide once `details` show beside it: at once when `pinned`.
    fn new(list: &impl IsA<gtk::Widget>, details: &gtk::Box, width: i32, pinned: bool) -> Self {
        list.set_width_request(LIST_MIN_WIDTH);
        details.set_visible(pinned);
        let paned = gtk::Paned::builder()
            .orientation(gtk::Orientation::Horizontal)
            .start_child(list)
            .end_child(details)
            .resize_start_child(false)
            .shrink_start_child(false)
            .shrink_end_child(false)
            .position(width)
            .vexpand(true)
            .build();
        let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        page.append(&paned);
        let alone = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::SlideLeftRight)
            .hhomogeneous(false)
            .build();
        stack.add_named(&page, Some(LIST));
        stack.add_named(&alone, Some(DETAILS));
        let (min_width, min_height) = MIN_SIZE;
        let bin = adw::BreakpointBin::builder()
            .child(&stack)
            .width_request(min_width)
            .height_request(min_height)
            .vexpand(true)
            .build();
        if let Ok(condition) = adw::BreakpointCondition::parse(ONE_AT_A_TIME) {
            bin.add_breakpoint(adw::Breakpoint::new(condition));
        }
        let refocus: Rc<Cell<bool>> = Rc::default();
        let wanted = Rc::clone(&refocus);
        details.connect_map(move |details| {
            if wanted.get() {
                let (details, wanted) = (details.clone(), Rc::clone(&wanted));
                gtk::glib::idle_add_local_once(move || {
                    // The first child holds the back and close buttons. The focus on a value
                    // would select its text.
                    let buttons = details.first_child();
                    if buttons.is_some_and(|each| each.child_focus(gtk::DirectionType::TabForward))
                    {
                        wanted.set(false);
                    }
                });
            }
        });
        Self {
            bin,
            stack,
            page,
            paned,
            alone,
            details: details.clone(),
            pinned,
            shown: Rc::default(),
            width: Rc::new(Cell::new(width)),
            refocus,
        }
    }

    fn is_narrow(&self) -> bool {
        self.bin.current_breakpoint().is_some()
    }

    /// Runs `changed` each time the pane starts or stops showing one side at a time.
    fn connect_narrow(&self, changed: impl Fn(bool) + 'static) {
        self.bin.connect_current_breakpoint_notify(move |bin| {
            changed(bin.current_breakpoint().is_some())
        });
    }

    /// Puts the details beside the list or on their own page, as the width of the pane asks,
    /// with no transition. Details that show keep showing.
    fn arrange(&self) {
        let shown = self.shown.get();
        self.refocus.set(shown && self.bin.focus_child().is_some());
        let beside = self.paned.end_child().is_some();
        let page = if self.is_narrow() {
            if beside {
                self.keep_width();
                self.paned.set_end_child(gtk::Widget::NONE);
                self.alone.append(&self.details);
                self.details.set_visible(true);
            }
            if shown { DETAILS } else { LIST }
        } else {
            if !beside {
                self.alone.remove(&self.details);
                self.paned.set_end_child(Some(&self.details));
                self.details.set_visible(shown || self.pinned);
                self.paned.set_position(self.width.get());
            }
            LIST
        };
        self.stack.set_visible_child_full(page, gtk::StackTransitionType::None);
    }

    fn show(&self) {
        if self.shown.replace(true) {
            return;
        }
        if self.is_narrow() {
            self.stack.set_visible_child_name(DETAILS);
        } else if !self.pinned {
            self.details.set_visible(true);
            self.paned.set_position(self.width.get());
        }
    }

    fn hide(&self) {
        if !self.shown.get() {
            return;
        }
        self.keep_width();
        self.shown.set(false);
        if self.is_narrow() {
            self.stack.set_visible_child_name(LIST);
        } else if !self.pinned {
            self.details.set_visible(false);
        }
    }

    /// Remembers the width of the list while the details show beside it. A list as wide as the
    /// details allow is one a narrower window pushed back, not a width the user chose.
    fn keep_width(&self) {
        let position = self.paned.position();
        if (self.shown.get() || self.pinned)
            && self.paned.end_child().is_some()
            && position < self.paned.max_position()
        {
            self.width.set(position);
        }
    }
}
