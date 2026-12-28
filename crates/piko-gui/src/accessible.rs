//! What a screen reader says for a widget with no text of its own.

use relm4::gtk;
use relm4::gtk::prelude::*;

/// Gives `widget`, which shows an icon and no text, the name `label`: a screen reader says it,
/// and the tooltip shows it.
pub(crate) fn name(widget: &(impl IsA<gtk::Widget> + IsA<gtk::Accessible>), label: &str) {
    widget.set_tooltip_text(Some(label));
    self::label(widget, label);
}

/// Gives `widget`, which the text around it names on the screen, the name `label`: only a screen
/// reader says it.
pub(crate) fn label(widget: &impl IsA<gtk::Accessible>, label: &str) {
    widget.update_property(&[gtk::accessible::Property::Label(label)]);
}

/// The icon `name`, hidden from a screen reader: the text beside it already says what it
/// shows.
pub(crate) fn icon(name: &str) -> gtk::Image {
    gtk::Image::builder().icon_name(name).accessible_role(gtk::AccessibleRole::Presentation).build()
}
