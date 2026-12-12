//! The sidebar: one row per screen, with a heading above the system screens.

use relm4::adw::prelude::*;
use relm4::{ComponentParts, ComponentSender, SimpleComponent, gtk};

use crate::accessible;
use crate::i18n::tr;
use crate::screen::{Screen, Section};

/// The screens whose row counts something.
const COUNTED: [Screen; 2] = [Screen::Updates, Screen::Merge];

/// The list of screens. It reports the screen the user selects.
#[derive(Debug)]
pub(crate) struct Sidebar {
    /// The badge at the end of each row that counts something: the updates, the pending files.
    badges: Vec<(Screen, gtk::Label)>,
    /// The list of the rows.
    list: gtk::ListBox,
}

/// What the sidebar is asked to show.
#[derive(Debug)]
pub(crate) enum SidebarInput {
    /// The number of things to see on this screen. The badge is hidden for zero.
    Count(Screen, usize),
    /// Select the row of this screen.
    Select(Screen),
}

impl SimpleComponent for Sidebar {
    type Input = SidebarInput;
    type Output = Screen;
    type Init = Screen;
    type Root = gtk::ListBox;
    type Widgets = ();

    fn init_root() -> Self::Root {
        gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::Browse)
            .css_classes(["navigation-sidebar"])
            .build()
    }

    fn init(
        selected: Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let badges: Vec<(Screen, gtk::Label)> = COUNTED
            .into_iter()
            .map(|screen| {
                let badge = gtk::Label::builder()
                    .visible(false)
                    .valign(gtk::Align::Center)
                    .css_classes(["count-badge", "numeric"])
                    .build();
                // A pending file waits for a decision of the user, so its count does not look like
                // the count of the updates.
                if screen == Screen::Merge {
                    badge.add_css_class("warning");
                }
                (screen, badge)
            })
            .collect();
        for screen in Screen::ALL {
            let badge = badges.iter().find(|(each, _)| *each == screen).map(|(_, badge)| badge);
            root.append(&row(screen, badge));
        }
        let system = tr!("gui-section-system");
        root.set_header_func(move |row, before| {
            let section = Screen::at(row.index()).map(Screen::section);
            let previous =
                before.and_then(|before| Screen::at(before.index())).map(Screen::section);
            if section == Some(Section::System) && previous != section {
                row.set_header(Some(&heading(&system)));
            } else {
                row.set_header(None::<&gtk::Widget>);
            }
        });
        select(&root, selected);
        // Connected after the first selection: the window already shows the screen it opens on.
        root.connect_row_selected(move |_, row| {
            if let Some(screen) = row.and_then(|row| Screen::at(row.index())) {
                // The window has gone when nothing receives the output, and nothing remains to
                // show.
                let _ = sender.output(screen);
            }
        });
        ComponentParts { model: Self { badges, list: root }, widgets: () }
    }

    fn update(&mut self, input: Self::Input, _sender: ComponentSender<Self>) {
        match input {
            SidebarInput::Count(screen, count) => {
                if let Some((_, badge)) = self.badges.iter().find(|(each, _)| *each == screen) {
                    badge.set_label(&count.to_string());
                    badge.set_visible(count > 0);
                }
            }
            SidebarInput::Select(screen) => select(&self.list, screen),
        }
    }
}

/// Selects the row of `screen` in `list`.
fn select(list: &gtk::ListBox, screen: Screen) {
    let index = Screen::ALL.iter().position(|each| *each == screen);
    let index = index.and_then(|index| i32::try_from(index).ok());
    list.select_row(index.and_then(|index| list.row_at_index(index)).as_ref());
}

/// The row of `screen`: its icon, its title, then `badge` if it has one.
fn row(screen: Screen, badge: Option<&gtk::Label>) -> gtk::ListBoxRow {
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    content.append(&accessible::icon(screen.icon()));
    content.append(&gtk::Label::builder().label(screen.title()).xalign(0.0).hexpand(true).build());
    if let Some(badge) = badge {
        content.append(badge);
    }
    gtk::ListBoxRow::builder().child(&content).build()
}

/// The heading of a section.
fn heading(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .margin_top(18)
        .margin_bottom(6)
        .margin_start(12)
        .css_classes(["caption-heading", "dim-label"])
        .build()
}
