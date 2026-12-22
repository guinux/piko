//! Small widgets that several screens build the same way.

use relm4::gtk;
use relm4::gtk::prelude::*;

/// An empty list drawn as a card, whose rows do not stay selected.
pub(crate) fn boxed_list() -> gtk::ListBox {
    gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build()
}

pub(crate) fn clear(container: &gtk::Box) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}
