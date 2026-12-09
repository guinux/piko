//! The installed screen: every installed package, filtered by text and by kind, beside the
//! details of the selected one.

use std::collections::HashSet;
use std::sync::Arc;

use alpm_types::PackageInstallReason;
use piko_db::printable;
use piko_db::solve::{Universe, UniverseOptions, orphans};
use relm4::adw::prelude::*;
use relm4::{Component, ComponentParts, ComponentSender, adw, gtk};

use crate::i18n::{self, tr};
use crate::package_list::{Badge, OpenOn, PackageKey, PackageList, PackageRow, Reason};
use crate::side_pane::SidePane;
use crate::states::States;
use crate::system::{Loaded, System};

/// The installed screen.
#[derive(Debug)]
pub(crate) struct Installed {
    /// The system, once it is read.
    system: Option<Arc<System>>,
    /// The installed packages.
    list: PackageList,
    /// The list beside the details of the selected package.
    pane: SidePane,
}

/// What the installed screen is asked to do.
#[derive(Debug)]
pub(crate) enum InstalledInput {
    /// The system is read, or could not be.
    Loaded(Loaded),
    /// Keep the rows that hold this text.
    Filter(String),
    /// Keep the rows of this kind.
    Reason(Reason),
    /// Show the details of a package.
    Open(PackageKey),
}

/// The installed packages, as a worker thread reads them.
#[derive(Debug)]
pub(crate) struct Found {
    /// A row for each package, in name order.
    rows: Vec<PackageRow>,
    /// Why the orphans cannot be found, when they cannot.
    orphans_unknown: Option<String>,
}

/// The widgets the screen changes.
#[derive(Debug)]
pub(crate) struct InstalledWidgets {
    /// The states of the screen.
    states: States,
    /// The kind filter, whose toggles show their counts.
    toggles: adw::ToggleGroup,
    /// Why the orphans cannot be found.
    orphans_unknown: gtk::Label,
}

/// The kinds of the filter, each with the name of its toggle.
const REASONS: [(&str, Reason); 4] = [
    ("all", Reason::All),
    ("explicit", Reason::Explicit),
    ("orphan", Reason::Orphan),
    ("foreign", Reason::Foreign),
];

impl Component for Installed {
    type Input = InstalledInput;
    type Output = ();
    type Init = ();
    type Root = gtk::Box;
    type Widgets = InstalledWidgets;
    type CommandOutput = Found;

    fn init_root() -> Self::Root {
        gtk::Box::new(gtk::Orientation::Vertical, 0)
    }

    fn init(
        _init: Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let input = sender.input_sender().clone();
        let list =
            PackageList::new(OpenOn::Select, move |key| input.emit(InstalledInput::Open(key)));

        let entry = gtk::SearchEntry::builder()
            .placeholder_text(tr!("gui-installed-filter"))
            .width_request(260)
            .build();
        let input = sender.input_sender().clone();
        entry.connect_search_changed(move |entry| {
            input.emit(InstalledInput::Filter(entry.text().to_string()));
        });
        // Enter in the field moves to the packages.
        let packages = list.view();
        entry.connect_activate(move |_| {
            packages.grab_focus();
        });
        let toggles = adw::ToggleGroup::new();
        for (name, reason) in REASONS {
            toggles.add(adw::Toggle::builder().name(name).label(label(reason, None)).build());
        }
        toggles.set_active_name(Some("all"));
        let input = sender.input_sender().clone();
        toggles.connect_active_name_notify(move |toggles| {
            let active = toggles.active_name();
            let reason = REASONS.iter().find(|(name, _)| active.as_deref() == Some(*name));
            input.emit(InstalledInput::Reason(reason.map_or(Reason::All, |(_, reason)| *reason)));
        });
        // The filters go under the field when the window is too narrow for both.
        let bar = adw::WrapBox::builder()
            .child_spacing(12)
            .line_spacing(8)
            .margin_top(12)
            .margin_bottom(12)
            .margin_start(16)
            .margin_end(16)
            .build();
        bar.append(&entry);
        bar.append(&toggles);
        let orphans_unknown = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .visible(false)
            .margin_bottom(12)
            .margin_start(16)
            .margin_end(16)
            .css_classes(["warning", "caption"])
            .build();

        let pane = SidePane::new(list.widget());
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.append(&bar);
        content.append(&orphans_unknown);
        content.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        content.append(pane.widget());
        let states = States::new(&content, "package-x-generic-symbolic");
        root.append(states.widget());
        ComponentParts {
            model: Self { system: None, list, pane },
            widgets: InstalledWidgets { states, toggles, orphans_unknown },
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
            InstalledInput::Loaded(Ok(system)) => {
                widgets.states.loading();
                self.pane.reload(&system);
                self.system = Some(Arc::clone(&system));
                sender.spawn_oneshot_command(move || find(&system));
            }
            InstalledInput::Loaded(Err(reason)) => widgets.states.unreadable(&reason),
            InstalledInput::Filter(text) => self.list.set_text(&text),
            InstalledInput::Reason(reason) => self.list.set_reason(reason),
            InstalledInput::Open(key) => {
                if let Some(system) = &self.system {
                    self.pane.show(system, key);
                }
            }
        }
    }

    fn update_cmd_with_view(
        &mut self,
        widgets: &mut Self::Widgets,
        found: Self::CommandOutput,
        _sender: ComponentSender<Self>,
        _root: &Self::Root,
    ) {
        if found.rows.is_empty() {
            widgets.states.empty(&tr!("gui-installed-none"), None);
            return;
        }
        for (name, reason) in REASONS {
            let count = found.rows.iter().filter(|row| reason.keeps(row)).count();
            if let Some(toggle) = widgets.toggles.toggle_by_name(name) {
                toggle.set_label(Some(&label(reason, Some(count))));
            }
        }
        widgets.orphans_unknown.set_visible(found.orphans_unknown.is_some());
        if let Some(reason) = &found.orphans_unknown {
            widgets
                .orphans_unknown
                .set_label(&tr!("gui-installed-orphans-unknown", reason = reason.as_str()));
        }
        self.list.set_rows(found.rows);
        widgets.states.content();
    }
}

/// The label of a toggle, with its count once the packages are read.
fn label(reason: Reason, count: Option<usize>) -> String {
    let Some(count) = count else {
        return match reason {
            Reason::All => tr!("gui-installed-all"),
            Reason::Explicit => tr!("gui-installed-explicit"),
            Reason::Orphan => tr!("gui-installed-orphan"),
            Reason::Foreign => tr!("gui-installed-foreign"),
        };
    };
    match reason {
        Reason::All => tr!("gui-installed-all-count", count = count),
        Reason::Explicit => tr!("gui-installed-explicit-count", count = count),
        Reason::Orphan => tr!("gui-installed-orphan-count", count = count),
        Reason::Foreign => tr!("gui-installed-foreign-count", count = count),
    }
}

/// The badge of a row: orphan, foreign, then the install reason.
fn badge(explicit: Option<bool>, orphan: bool, foreign: bool) -> Option<Badge> {
    if orphan {
        return Some(Badge { text: tr!("gui-badge-orphan"), style: "warning" });
    }
    if foreign {
        return Some(Badge { text: tr!("gui-badge-foreign"), style: "purple" });
    }
    match explicit? {
        true => Some(Badge { text: tr!("gui-badge-explicit"), style: "accent" }),
        false => Some(Badge { text: tr!("gui-badge-dependency"), style: "neutral" }),
    }
}

/// A row for each installed package, in name order. A package whose `desc` cannot be read keeps
/// its row, with the reason as its description.
///
/// The orphans are [`piko_db::solve::orphans`] over the installed set alone, as
/// `piko list --orphans` finds them (`pacman -Qdtt`). The foreign packages are
/// [`piko_db::local::LocalDatabase::foreign`] over the repositories that opened (`pacman -Qm`).
fn find(system: &System) -> Found {
    let (orphaned, orphans_unknown) =
        match Universe::build(&system.local, [], UniverseOptions::new()) {
            Ok(universe) => (
                orphans(&universe)
                    .into_iter()
                    .filter_map(|id| universe.get(id))
                    .map(|solvable| solvable.name().to_string())
                    .collect::<HashSet<String>>(),
                None,
            ),
            Err(error) => (HashSet::new(), Some(i18n::localized(&error))),
        };
    let foreign: HashSet<String> = system
        .local
        .foreign(system.databases())
        .into_iter()
        .map(|package| package.name().to_string())
        .collect();
    let rows = system
        .local
        .iter()
        .enumerate()
        .map(|(order, package)| {
            let name = package.name().to_string();
            let read = package.desc().and_then(|desc| Ok((desc, package.eager()?)));
            let (description, size, explicit) = match &read {
                Ok((desc, eager)) => (
                    printable(desc.description()),
                    i18n::size(eager.installed_size()),
                    Some(eager.install_reason() == PackageInstallReason::Explicit),
                ),
                Err(error) => (i18n::localized(&**error), String::new(), None),
            };
            let orphan = orphaned.contains(&name);
            let foreign = foreign.contains(&name);
            PackageRow {
                order,
                key: PackageKey::Installed(name.clone()),
                name,
                version: package.version().to_string(),
                description,
                detail: size,
                badge: badge(explicit, orphan, foreign),
                explicit,
                orphan,
                foreign,
                installed: true,
                repository: None,
                held: None,
            }
        })
        .collect();
    Found { rows, orphans_unknown }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;

    #[test]
    fn an_orphan_or_a_foreign_package_shows_that_before_its_reason() {
        let style = |explicit, orphan, foreign| badge(explicit, orphan, foreign).map(|b| b.style);
        assert_eq!(style(Some(false), true, false), Some("warning"));
        assert_eq!(style(Some(true), false, true), Some("purple"));
        assert_eq!(style(Some(true), false, false), Some("accent"));
        assert_eq!(style(Some(false), false, false), Some("neutral"));
        assert_eq!(style(None, false, false), None);
    }

    #[test]
    #[ignore = "reads the system of this machine"]
    fn each_installed_package_has_a_row_with_its_reason() {
        let system = System::load().unwrap();
        let found = find(&system);
        assert_eq!(found.orphans_unknown, None);
        let rows = found.rows;
        assert_eq!(rows.len(), system.local.iter().count());
        assert!(rows.iter().all(|row| row.explicit.is_some()), "a desc could not be read");
        assert!(rows.iter().any(|row| row.explicit == Some(true)));
        assert!(rows.iter().any(|row| row.explicit == Some(false)));
        // An orphan is installed as a dependency, by definition.
        assert!(rows.iter().filter(|row| row.orphan).all(|row| row.explicit == Some(false)));
        let foreign = system.local.foreign(system.databases()).len();
        assert_eq!(rows.iter().filter(|row| row.foreign).count(), foreign);
    }
}
