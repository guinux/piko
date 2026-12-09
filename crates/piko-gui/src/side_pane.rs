//! A list beside the details of the package selected in it, with a handle between the two.

use std::sync::Arc;

use relm4::gtk::prelude::*;
use relm4::{Component, ComponentController, Controller, gtk};

use crate::details::{Details, DetailsInput};
use crate::package_list::PackageKey;
use crate::system::System;

/// The width of the list when the details first show, in pixels. The user moves the handle
/// between the two panes to change it.
const LIST_WIDTH: i32 = 360;

/// The narrowest the list gets, in pixels.
const LIST_MIN_WIDTH: i32 = 240;

/// The list and the details. The details stay hidden until a package is shown: the list takes
/// the whole width until then.
#[derive(Debug)]
pub(crate) struct SidePane {
    /// The two panes.
    paned: gtk::Paned,
    /// The details.
    details: Controller<Details>,
}

impl SidePane {
    /// A pane with `list` on the start side.
    pub(crate) fn new(list: &impl IsA<gtk::Widget>) -> Self {
        list.set_width_request(LIST_MIN_WIDTH);
        let details = Details::builder().launch(()).detach();
        details.widget().set_visible(false);
        let paned = gtk::Paned::builder()
            .orientation(gtk::Orientation::Horizontal)
            .start_child(list)
            .end_child(details.widget())
            .resize_start_child(false)
            .shrink_start_child(false)
            .shrink_end_child(false)
            .position(LIST_WIDTH)
            .vexpand(true)
            .build();
        Self { paned, details }
    }

    /// The panes, to put in a screen.
    pub(crate) const fn widget(&self) -> &gtk::Paned {
        &self.paned
    }

    /// Shows the details of `key`, beside the list.
    pub(crate) fn show(&self, system: &Arc<System>, key: PackageKey) {
        if !self.details.widget().is_visible() {
            self.details.widget().set_visible(true);
            self.paned.set_position(LIST_WIDTH);
        }
        self.details.emit(DetailsInput::Show(Arc::clone(system), key));
    }

    /// Shows the package shown, if any, again, as `system` has it after a transaction.
    pub(crate) fn reload(&self, system: &Arc<System>) {
        self.details.emit(DetailsInput::Reload(Arc::clone(system)));
    }

    /// Hides the details, so the list takes the whole width again.
    pub(crate) fn hide(&self) {
        self.details.widget().set_visible(false);
        self.details.emit(DetailsInput::Clear);
    }
}
