//! The states every screen goes through: loading, failed, empty, and its content.

use relm4::adw::prelude::*;
use relm4::{adw, gtk};

use crate::i18n::tr;

/// The name of the page that shows the content of a screen.
const CONTENT: &str = "content";
/// The name of the page that shows a spinner.
const LOADING: &str = "loading";
/// The name of the page that says why the screen has no content.
const ERROR: &str = "error";
/// The name of the page that says the screen has nothing to show.
const EMPTY: &str = "empty";

/// A stack with one page per state. The screen puts its content in it, and selects a state.
///
/// A status page reads its description as Pango markup, so each description is escaped: an
/// error can quote a value with a `<` in it.
#[derive(Clone, Debug)]
pub(crate) struct States {
    /// The pages, one visible at a time.
    stack: gtk::Stack,
    error: adw::StatusPage,
    empty: adw::StatusPage,
}

impl States {
    /// The states of a screen whose content is `content`. The empty state shows `icon`.
    pub(crate) fn new(content: &impl IsA<gtk::Widget>, icon: &str) -> Self {
        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .vexpand(true)
            .build();
        let spinner = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .valign(gtk::Align::Center)
            .build();
        spinner.append(&adw::Spinner::builder().width_request(32).height_request(32).build());
        spinner.append(
            &gtk::Label::builder().label(tr!("gui-loading")).css_classes(["dim-label"]).build(),
        );
        let error = adw::StatusPage::builder().icon_name("dialog-error-symbolic").build();
        let empty = adw::StatusPage::builder().icon_name(icon).build();
        stack.add_named(&spinner, Some(LOADING));
        stack.add_named(&error, Some(ERROR));
        stack.add_named(&empty, Some(EMPTY));
        stack.add_named(content, Some(CONTENT));
        stack.set_visible_child_name(LOADING);
        Self { stack, error, empty }
    }

    /// Shows whether the empty state is good news, as an up-to-date system, or a warning.
    pub(crate) fn judge_empty(&self, good: bool) {
        let (icon, class) = if good {
            ("object-select-symbolic", "success-icon")
        } else {
            ("dialog-warning-symbolic", "warning-icon")
        };
        self.empty.set_icon_name(Some(icon));
        self.empty.set_css_classes(&[class]);
    }

    /// Puts `child` under the text of the empty state, as a button that offers what to do.
    pub(crate) fn empty_child(self, child: &impl IsA<gtk::Widget>) -> Self {
        self.empty.set_child(Some(child));
        self
    }

    /// The stack, to put in the screen.
    pub(crate) const fn widget(&self) -> &gtk::Stack {
        &self.stack
    }

    /// Shows a spinner.
    pub(crate) fn loading(&self) {
        self.stack.set_visible_child_name(LOADING);
    }

    pub(crate) fn content(&self) {
        self.stack.set_visible_child_name(CONTENT);
    }

    /// Says that the screen has no content, because of `reason`.
    pub(crate) fn error(&self, title: &str, reason: &str) {
        self.error.set_title(title);
        self.error.set_description(Some(&gtk::glib::markup_escape_text(reason)));
        self.stack.set_visible_child_name(ERROR);
    }

    /// Says that the screen has nothing to show.
    pub(crate) fn empty(&self, title: &str, description: Option<&str>) {
        self.empty.set_title(title);
        self.empty.set_description(description.map(gtk::glib::markup_escape_text).as_deref());
        self.stack.set_visible_child_name(EMPTY);
    }

    /// Says that the system could not be read, which leaves every screen without content.
    pub(crate) fn unreadable(&self, reason: &str) {
        self.error(&tr!("gui-system-unreadable"), reason);
    }
}
