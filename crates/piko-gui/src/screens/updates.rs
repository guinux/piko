//! The updates screen: what a system upgrade would change, grouped by repository, and what
//! `IgnorePkg` and `IgnoreGroup` hold back.

use std::sync::Arc;

use piko_db::printable;
use piko_db::resolve::IgnoreReason;
use relm4::adw::prelude::*;
use relm4::{Component, ComponentParts, ComponentSender, adw, gtk};

use crate::details;
use crate::i18n::{self, tr};
use crate::package_list::PackageKey;
use crate::states::States;
use crate::system::{Loaded, System};
use crate::transaction::{self, client::Request};

/// How many updates a repository group shows before its "show more" row.
const VISIBLE_ROWS: usize = 5;

/// The widest the content grows, in pixels. A wider window centers it.
const CONTENT_WIDTH: i32 = 880;

/// The updates screen.
#[derive(Debug)]
pub(crate) struct Updates {
    /// The system, once it is read.
    system: Option<Arc<System>>,
    /// The updates held back, for the dialog that lists them.
    held: Vec<Held>,
}

/// What the updates screen is asked to do.
#[derive(Debug)]
pub(crate) enum UpdatesInput {
    /// The system is read, or could not be.
    Loaded(Loaded),
    /// Show the details of a package.
    Open(PackageKey),
    /// List the updates held back, with the rule that holds each one.
    ShowHeld,
}

/// One available update.
#[derive(Debug)]
pub(crate) struct Update {
    /// The package name.
    name: String,
    /// The description of the new version, escaped.
    description: String,
    /// The installed version.
    from: String,
    /// The version the repository has.
    to: String,
    /// The size of the package to download.
    download: u64,
}

/// The updates one repository provides.
#[derive(Debug)]
pub(crate) struct Group {
    /// The repository.
    repository: String,
    /// Its updates, in name order.
    updates: Vec<Update>,
}

/// An update `IgnorePkg` or `IgnoreGroup` holds back.
#[derive(Debug)]
pub(crate) struct Held {
    /// The package name.
    name: String,
    /// The installed version.
    from: String,
    /// The version the repository has.
    to: String,
    /// The rule that holds it back.
    reason: IgnoreReason,
}

/// What a worker thread finds.
#[derive(Debug)]
pub(crate) enum Found {
    /// The available updates, by repository in priority order.
    Updates {
        /// The groups.
        groups: Vec<Group>,
        /// The updates held back.
        held: Vec<Held>,
        /// The installed size of the installed versions, then of the new versions.
        installed: (u64, u64),
    },
    /// The updates could not be found.
    Failed(String),
}

/// The widgets the screen changes.
#[derive(Debug)]
pub(crate) struct UpdatesWidgets {
    /// The states of the screen.
    states: States,
    /// The updates held back.
    banner: adw::Banner,
    /// How many updates are available.
    title: gtk::Label,
    /// What the upgrade downloads, and what it changes on the disk.
    summary: gtk::Label,
    /// The repository groups.
    groups: gtk::Box,
}

impl Component for Updates {
    type Input = UpdatesInput;
    /// The number of available updates, once they are found.
    type Output = usize;
    type Init = ();
    type Root = gtk::Box;
    type Widgets = UpdatesWidgets;
    type CommandOutput = Found;

    fn init_root() -> Self::Root {
        gtk::Box::new(gtk::Orientation::Vertical, 0)
    }

    fn init(
        _init: Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let banner = adw::Banner::builder()
            .use_markup(false)
            .button_label(tr!("gui-updates-held-details"))
            .revealed(false)
            .build();
        let input = sender.input_sender().clone();
        banner.connect_button_clicked(move |_| input.emit(UpdatesInput::ShowHeld));

        let title = gtk::Label::builder().xalign(0.0).wrap(true).css_classes(["title-1"]).build();
        let summary =
            gtk::Label::builder().xalign(0.0).wrap(true).css_classes(["dim-label"]).build();
        let heading = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(4)
            .hexpand(true)
            .valign(gtk::Align::Center)
            .build();
        heading.append(&title);
        heading.append(&summary);
        let upgrade = gtk::Button::builder()
            .child(
                &adw::ButtonContent::builder()
                    .icon_name("folder-download-symbolic")
                    .label(tr!("gui-updates-all"))
                    .build(),
            )
            .css_classes(["pill", "suggested-action"])
            .valign(gtk::Align::Center)
            .build();
        upgrade.connect_clicked(|_| transaction::ask(Request::Upgrade));
        let hero = gtk::Box::builder().spacing(16).build();
        hero.append(&heading);
        hero.append(&upgrade);

        let groups =
            gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(28).build();

        let column = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(28)
            .margin_top(28)
            .margin_bottom(40)
            .margin_start(24)
            .margin_end(24)
            .build();
        column.append(&hero);
        column.append(&groups);
        let clamp = adw::Clamp::builder().maximum_size(CONTENT_WIDTH).child(&column).build();
        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&clamp)
            .build();

        let states = States::new(&scrolled, "object-select-symbolic").success_icon();
        root.append(&banner);
        root.append(states.widget());
        let widgets = UpdatesWidgets { states, banner, title, summary, groups };
        ComponentParts { model: Self { system: None, held: Vec::new() }, widgets }
    }

    fn update_with_view(
        &mut self,
        widgets: &mut Self::Widgets,
        input: Self::Input,
        sender: ComponentSender<Self>,
        root: &Self::Root,
    ) {
        match input {
            UpdatesInput::Loaded(Ok(system)) => {
                widgets.states.loading();
                self.system = Some(Arc::clone(&system));
                sender.spawn_oneshot_command(move || find(&system));
            }
            UpdatesInput::Loaded(Err(reason)) => widgets.states.unreadable(&reason),
            UpdatesInput::Open(key) => {
                if let Some(system) = &self.system {
                    details::present(system, &key, root);
                }
            }
            UpdatesInput::ShowHeld => present_held(&self.held, root),
        }
    }

    fn update_cmd_with_view(
        &mut self,
        widgets: &mut Self::Widgets,
        found: Self::CommandOutput,
        sender: ComponentSender<Self>,
        _root: &Self::Root,
    ) {
        let (groups, held, installed) = match found {
            Found::Failed(reason) => {
                widgets.states.error(&tr!("gui-updates-failed"), &reason);
                return;
            }
            Found::Updates { groups, held, installed } => (groups, held, installed),
        };
        widgets.banner.set_title(&held_title(&held));
        widgets.banner.set_revealed(!held.is_empty());
        self.held = held;

        let count =
            groups.iter().map(|group| group.updates.len()).fold(0_usize, usize::saturating_add);
        // The window has gone when nothing receives the output, and nothing remains to show.
        let _ = sender.output(count);
        if count == 0 {
            widgets.states.empty(&tr!("gui-updates-none"), None);
            return;
        }
        let download = groups
            .iter()
            .flat_map(|group| &group.updates)
            .map(|update| update.download)
            .fold(0_u64, u64::saturating_add);
        widgets.title.set_label(&tr!("gui-updates-count", count = count));
        widgets.summary.set_label(&summary(download, installed));
        while let Some(child) = widgets.groups.first_child() {
            widgets.groups.remove(&child);
        }
        for group in &groups {
            widgets.groups.append(&group_widget(group, &sender));
        }
        widgets.states.content();
    }
}

/// "318 MiB to download · 4 MiB more on the disk", from the download size and the installed
/// size before and after.
fn summary(download: u64, installed: (u64, u64)) -> String {
    let (before, after) = installed;
    let download = i18n::size(download);
    if after >= before {
        let change = i18n::size(after.saturating_sub(before));
        tr!("gui-updates-summary-grow", download = download, change = change)
    } else {
        let change = i18n::size(before.saturating_sub(after));
        tr!("gui-updates-summary-shrink", download = download, change = change)
    }
}

/// The title of the banner: how many updates are held back, and which ones. The details
/// dialog names the rule that holds each one.
fn held_title(held: &[Held]) -> String {
    let list: Vec<String> =
        held.iter().map(|each| format!("{} {} → {}", each.name, each.from, each.to)).collect();
    tr!("gui-updates-held", count = held.len(), updates = list.join(", "))
}

/// The heading and the card of one repository.
fn group_widget(group: &Group, sender: &ComponentSender<Updates>) -> gtk::Box {
    let download =
        group.updates.iter().map(|update| update.download).fold(0_u64, u64::saturating_add);
    let heading = gtk::Box::builder().spacing(12).margin_start(4).margin_end(4).build();
    heading.append(
        &gtk::Label::builder()
            .label(&group.repository)
            .xalign(0.0)
            .hexpand(true)
            .css_classes(["heading"])
            .build(),
    );
    heading.append(
        &gtk::Label::builder()
            .label(tr!(
                "gui-updates-group",
                count = group.updates.len(),
                size = i18n::size(download)
            ))
            .css_classes(["dim-label", "caption"])
            .build(),
    );

    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    let mut names = Vec::with_capacity(group.updates.len());
    let mut hidden = Vec::new();
    for (index, update) in group.updates.iter().enumerate() {
        let row = update_row(update);
        if index >= VISIBLE_ROWS {
            row.set_visible(false);
            hidden.push(row.clone());
        }
        list.append(&row);
        names.push(update.name.clone());
    }
    let more = (!hidden.is_empty()).then(|| {
        let label = gtk::Label::builder()
            .label(tr!("gui-updates-more", count = hidden.len()))
            .margin_top(16)
            .margin_bottom(16)
            .css_classes(["accent", "heading"])
            .build();
        let row = gtk::ListBoxRow::builder().child(&label).build();
        list.append(&row);
        row
    });
    let input = sender.input_sender().clone();
    list.connect_row_activated(move |list, row| {
        if more.as_ref().is_some_and(|more| more == row) {
            for each in &hidden {
                each.set_visible(true);
            }
            list.remove(row);
            return;
        }
        let name = usize::try_from(row.index()).ok().and_then(|index| names.get(index));
        if let Some(name) = name {
            input.emit(UpdatesInput::Open(PackageKey::Installed(name.clone())));
        }
    });

    let section = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(8).build();
    section.append(&heading);
    section.append(&list);
    section
}

/// The row of one update: its name and description, then the two versions and the size.
fn update_row(update: &Update) -> gtk::ListBoxRow {
    let text = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .hexpand(true)
        .valign(gtk::Align::Center)
        .build();
    text.append(
        &gtk::Label::builder().label(&update.name).xalign(0.0).css_classes(["heading"]).build(),
    );
    text.append(
        &gtk::Label::builder()
            .label(&update.description)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["dim-label"])
            .build(),
    );
    let versions = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .valign(gtk::Align::Center)
        .build();
    // The only markup of this crate: both versions are escaped before they enter it.
    let markup = format!(
        "<span alpha=\"60%\">{}</span> → <span weight=\"medium\">{}</span>",
        gtk::glib::markup_escape_text(&update.from),
        gtk::glib::markup_escape_text(&update.to)
    );
    versions.append(
        &gtk::Label::builder()
            .label(markup)
            .use_markup(true)
            .xalign(1.0)
            .css_classes(["monospace", "caption"])
            .build(),
    );
    versions.append(
        &gtk::Label::builder()
            .label(i18n::size(update.download))
            .xalign(1.0)
            .css_classes(["dim-label", "caption", "numeric"])
            .build(),
    );
    let content = gtk::Box::builder()
        .spacing(16)
        .margin_top(10)
        .margin_bottom(10)
        .margin_start(16)
        .margin_end(12)
        .build();
    content.append(&text);
    content.append(&versions);
    content.append(
        &gtk::Image::builder()
            .icon_name("go-next-symbolic")
            .accessible_role(gtk::AccessibleRole::Presentation)
            .css_classes(["dim-label"])
            .build(),
    );
    gtk::ListBoxRow::builder().child(&content).build()
}

/// A dialog that lists each update held back, with the rule that holds it.
fn present_held(held: &[Held], parent: &impl IsA<gtk::Widget>) {
    let lines: Vec<String> = held
        .iter()
        .map(|each| match &each.reason {
            IgnoreReason::Package { pattern } => tr!(
                "gui-held-package",
                name = each.name.as_str(),
                from = each.from.as_str(),
                to = each.to.as_str(),
                pattern = printable(pattern)
            ),
            // The group is named only when the pattern does not already name it.
            IgnoreReason::Group { group, pattern } if group == pattern => tr!(
                "gui-held-group",
                name = each.name.as_str(),
                from = each.from.as_str(),
                to = each.to.as_str(),
                pattern = printable(pattern)
            ),
            IgnoreReason::Group { group, pattern } => tr!(
                "gui-held-group-via",
                name = each.name.as_str(),
                from = each.from.as_str(),
                to = each.to.as_str(),
                group = printable(group),
                pattern = printable(pattern)
            ),
            other => tr!(
                "gui-held-other",
                name = each.name.as_str(),
                from = each.from.as_str(),
                to = each.to.as_str(),
                reason = printable(&other.to_string())
            ),
        })
        .collect();
    let dialog = adw::AlertDialog::builder()
        .heading(tr!("gui-held-title", count = held.len()))
        .body(lines.join("\n"))
        .build();
    dialog.add_response("close", &tr!("gui-held-close"));
    dialog.present(Some(parent));
}

/// The updates of `system`: [`piko_db::local::LocalDatabase::check_updates_ignoring`] over the
/// repositories in priority order, each update under the repository its new version comes
/// from.
fn find(system: &System) -> Found {
    let updates = match system.local.check_updates_ignoring(system.databases(), &system.ignores) {
        Ok(updates) => updates,
        Err(error) => return Found::Failed(i18n::localized(&error)),
    };
    let mut groups: Vec<Group> = system
        .repositories
        .iter()
        .map(|repository| Group { repository: repository.name.clone(), updates: Vec::new() })
        .collect();
    let mut installed = (0_u64, 0_u64);
    for update in &updates.available {
        let (old, new) = (update.installed(), update.available());
        // The repository that holds the very package the check chose.
        let index = system.repositories.iter().position(|repository| {
            repository.database.as_ref().is_ok_and(|database| {
                database.get(new.name()).is_some_and(|each| std::ptr::eq(each, new))
            })
        });
        let Some(group) = index.and_then(|index| groups.get_mut(index)) else { continue };
        let before = old.eager().map(|eager| eager.installed_size()).unwrap_or_default();
        installed =
            (installed.0.saturating_add(before), installed.1.saturating_add(new.installed_size()));
        group.updates.push(Update {
            name: old.name().to_string(),
            description: new.desc().map(|desc| printable(desc.description())).unwrap_or_default(),
            from: old.version().to_string(),
            to: new.version().to_string(),
            download: new.compressed_size(),
        });
    }
    groups.retain(|group| !group.updates.is_empty());
    let held = updates
        .ignored
        .iter()
        .map(|(update, reason)| Held {
            name: update.installed().name().to_string(),
            from: update.installed().version().to_string(),
            to: update.available().version().to_string(),
            reason: reason.clone(),
        })
        .collect();
    Found::Updates { groups, held, installed }
}

#[cfg(test)]
#[expect(
    clippy::panic,
    clippy::unwrap_used,
    reason = "a failing assertion in a test should abort it loudly"
)]
mod tests {
    use super::*;

    #[test]
    fn the_summary_says_whether_the_disk_use_grows_or_shrinks() {
        let plain = |text: String| text.replace(['\u{2068}', '\u{2069}'], "");
        assert_eq!(
            plain(summary(2048, (1024, 3072))),
            "2.00 KiB to download · 2.00 KiB more on the disk"
        );
        assert_eq!(plain(summary(0, (3072, 1024))), "0 B to download · 2.00 KiB freed on the disk");
    }

    #[test]
    #[ignore = "reads the system of this machine"]
    fn each_update_is_under_the_repository_of_its_new_version() {
        let system = System::load().unwrap();
        let Found::Updates { groups, .. } = find(&system) else {
            panic!("the updates cannot be found")
        };
        for group in groups {
            let first = system
                .repositories
                .iter()
                .find(|repository| repository.name == group.repository)
                .and_then(|repository| repository.database.as_ref().ok())
                .unwrap();
            for update in &group.updates {
                assert!(system.local.get_str(&update.name).is_some());
                assert_eq!(first.get_str(&update.name).unwrap().version().to_string(), update.to);
            }
        }
    }
}
