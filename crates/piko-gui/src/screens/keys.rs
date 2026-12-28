//! The keys screen: the keys of the signature keyring, grouped by where their trust comes from,
//! beside the details of one.
//!
//! The service lists the keys and decides the origin of each (`ListKeys`). The screen only
//! groups them by that origin and shows them. It changes nothing in the keyring: `piko key`
//! does that.

use piko_db::printable;
use piko_dbus::{KeyEntry, KeyList, decode_message, origin, trust};
use piko_txn::history::LocalZone;
use relm4::adw::prelude::*;
use relm4::{Component, ComponentParts, ComponentSender, adw, gtk};

use crate::accessible;
use crate::i18n::{self, tr};
use crate::listing::Listing;
use crate::service;
use crate::side_pane::PinnedPane;
use crate::states::States;
use crate::transaction::client::Failure;
use crate::transaction::pages::failure_text;
use crate::widgets::{boxed_list, clear};

/// How many keys a group lists before its "show the others" row.
const VISIBLE_ROWS: usize = 5;

/// The width of the list, in pixels, beside the details.
const LIST_WIDTH: i32 = 560;

/// One key, as the service described it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Key {
    /// The full fingerprint.
    fingerprint: String,
    /// The user IDs, the primary one first.
    user_ids: Vec<String>,
    /// One of `piko_dbus::origin`.
    origin: String,
    /// The distribution keyring a vendor key comes from.
    keyring: String,
    /// One of `piko_dbus::trust`: how valid GnuPG holds the key.
    validity: String,
    /// One of `piko_dbus::trust`: how much the key's own certifications count.
    owner_trust: String,
    /// The algorithm of the primary key.
    algorithm: String,
    /// When the key was created, in seconds since the epoch, or 0.
    created: i64,
    /// When the key expires, in seconds since the epoch, or 0 when it never does.
    expires: i64,
    disabled: bool,
    revoked: bool,
    expired: bool,
}

impl Key {
    fn from_entry(entry: KeyEntry) -> Self {
        let KeyEntry {
            fingerprint,
            user_ids,
            origin,
            keyring,
            validity,
            owner_trust,
            algorithm,
            created,
            expires,
            disabled,
            revoked,
            expired,
        } = entry;
        Self {
            fingerprint,
            user_ids,
            origin,
            keyring,
            validity,
            owner_trust,
            algorithm,
            created,
            expires,
            disabled,
            revoked,
            expired,
        }
    }

    /// The name and the address of the primary user ID: `Name <mail>` split in two.
    fn name_and_email(&self) -> (String, String) {
        let Some(user_id) = self.user_ids.first() else {
            return (short_fingerprint(&self.fingerprint), String::new());
        };
        match user_id.rsplit_once(" <") {
            Some((name, email)) if email.ends_with('>') => {
                (printable(name), printable(email.strip_suffix('>').unwrap_or(email)))
            }
            _ => (printable(user_id), String::new()),
        }
    }

    /// Whether GnuPG holds the key valid enough to verify a package signature.
    fn is_valid(&self) -> bool {
        matches!(self.validity.as_str(), trust::FULL | trust::ULTIMATE)
    }
}

/// A group of keys of one origin.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Group {
    /// One of `piko_dbus::origin`.
    origin: String,
    /// The distribution keyring of a group of vendor keys.
    keyring: String,
    /// The indices of its keys in the listing.
    keys: Vec<usize>,
}

/// The keys grouped by origin: the keys the user added, the master keys of each distribution
/// keyring, the keyring's own key, then the others. A group with no key is left out.
pub(crate) fn groups(keys: &[Key]) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    let order = |group: &Group| match group.origin.as_str() {
        origin::ADDED => 0,
        origin::VENDOR => 1,
        origin::LOCAL => 2,
        _ => 3,
    };
    for (index, key) in keys.iter().enumerate() {
        let known = [origin::ADDED, origin::VENDOR, origin::LOCAL].contains(&key.origin.as_str());
        let origin = if known { key.origin.as_str() } else { origin::OTHER };
        let keyring = if origin == origin::VENDOR { key.keyring.as_str() } else { "" };
        match groups.iter_mut().find(|group| group.origin == origin && group.keyring == keyring) {
            Some(group) => group.keys.push(index),
            None => groups.push(Group {
                origin: origin.to_owned(),
                keyring: keyring.to_owned(),
                keys: vec![index],
            }),
        }
    }
    groups.sort_by_key(|group| (order(group), group.keyring.clone()));
    groups
}

/// What the status of the keyring says: whether it has its own key, how many master keys it
/// trusts, and how many other keys are valid.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Status {
    /// Whether the keyring holds its own key.
    ready: bool,
    /// The master keys of the distribution keyrings.
    vendors: usize,
    /// The keys of no other origin that are valid.
    valid_others: usize,
}

pub(crate) fn status(keys: &[Key]) -> Status {
    Status {
        ready: keys.iter().any(|key| key.origin == origin::LOCAL),
        vendors: keys.iter().filter(|key| key.origin == origin::VENDOR).count(),
        valid_others: keys
            .iter()
            .filter(|key| key.origin == origin::OTHER && key.is_valid())
            .count(),
    }
}

/// The badge of a key's row: its text and its style class.
fn badge(key: &Key) -> (String, &'static str) {
    if key.revoked {
        return (tr!("gui-keys-revoked"), "error");
    }
    if key.expired {
        return (tr!("gui-keys-expired"), "error");
    }
    if key.disabled {
        return (tr!("gui-keys-disabled"), "neutral");
    }
    match key.origin.as_str() {
        origin::LOCAL => (trust_text(&key.owner_trust), "purple"),
        origin::ADDED => (tr!("gui-keys-signed-locally"), "accent"),
        origin::VENDOR if key.is_valid() => (tr!("gui-keys-full-trust"), "success"),
        _ if key.is_valid() => (tr!("gui-keys-valid"), "success"),
        _ if key.validity == trust::MARGINAL => (trust_text(&key.validity), "warning"),
        _ => (tr!("gui-keys-not-valid"), "neutral"),
    }
}

/// A trust level, as a word.
fn trust_text(level: &str) -> String {
    match level {
        trust::ULTIMATE => tr!("gui-keys-trust-ultimate"),
        trust::FULL => tr!("gui-keys-trust-full"),
        trust::MARGINAL => tr!("gui-keys-trust-marginal"),
        trust::NEVER => tr!("gui-keys-trust-never"),
        trust::UNDEFINED => tr!("gui-keys-trust-undefined"),
        _ => tr!("gui-keys-trust-unknown"),
    }
}

/// A fingerprint in groups of four digits, as `gpg --fingerprint` prints it.
pub(crate) fn grouped_fingerprint(fingerprint: &str) -> String {
    let digits: Vec<char> = fingerprint.chars().collect();
    digits.chunks(4).map(|chunk| chunk.iter().collect::<String>()).collect::<Vec<_>>().join(" ")
}

/// The first and the last group of four digits of a fingerprint.
fn short_fingerprint(fingerprint: &str) -> String {
    let grouped = grouped_fingerprint(fingerprint);
    match (grouped.split(' ').next(), grouped.rsplit(' ').next()) {
        (Some(first), Some(last)) if first != last => format!("{first} … {last}"),
        _ => grouped,
    }
}

#[derive(Debug)]
pub(crate) struct Keys {
    listing: Listing,
    /// The keys of the last listing.
    keys: Vec<Key>,
    /// The groups of those keys.
    groups: Vec<Group>,
    /// The groups that list all their keys.
    expanded: Vec<usize>,
    /// The key whose details show.
    selected: Option<usize>,
    /// The time zone a date is shown in.
    zone: LocalZone,
}

#[derive(Debug)]
pub(crate) enum KeysInput {
    /// The screen is shown: list the keys the first time, after a change and after a failure.
    Shown,
    /// The system was read again: a transaction can have changed the keyring. `shown` when this
    /// screen shows.
    Reload { shown: bool },
    /// Show the details of the key at this index.
    Select(usize),
    /// List every key of the group at this index.
    Expand(usize),
}

/// What a worker task reports.
#[derive(Debug)]
pub(crate) enum KeysCommand {
    /// The keys of the request of this number.
    Listed(u64, Result<KeyList, Failure>),
    /// The keys of the quiet request of this number, if the service listed them with no
    /// password.
    ListedQuietly(u64, Option<KeyList>),
}

#[derive(Debug)]
pub(crate) struct KeysWidgets {
    states: States,
    /// The list of the keys beside the details of one.
    pane: PinnedPane,
    page: adw::PreferencesPage,
    shown_groups: Vec<adw::PreferencesGroup>,
    details: gtk::Box,
}

impl Component for Keys {
    type Input = KeysInput;
    type Output = ();
    type Init = ();
    type Root = gtk::Box;
    type Widgets = KeysWidgets;
    type CommandOutput = KeysCommand;

    fn init_root() -> Self::Root {
        gtk::Box::new(gtk::Orientation::Vertical, 0)
    }

    fn init(
        _init: Self::Init,
        root: Self::Root,
        _sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let page = adw::PreferencesPage::new();
        let details = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(20)
            .margin_top(20)
            .margin_bottom(32)
            .margin_start(24)
            .margin_end(24)
            .build();
        let aside = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&details)
            .width_request(300)
            .build();
        let pane = PinnedPane::new(&page, &aside, LIST_WIDTH);
        let states = States::new(pane.widget(), "channel-secure-symbolic");
        root.append(states.widget());
        let model = Self {
            listing: Listing::default(),
            keys: Vec::new(),
            groups: Vec::new(),
            expanded: Vec::new(),
            selected: None,
            zone: LocalZone::capture(),
        };
        let widgets = KeysWidgets { states, pane, page, shown_groups: Vec::new(), details };
        ComponentParts { model, widgets }
    }

    fn update_with_view(
        &mut self,
        widgets: &mut Self::Widgets,
        input: Self::Input,
        sender: ComponentSender<Self>,
        _root: &Self::Root,
    ) {
        match input {
            KeysInput::Shown => {
                if let Some(number) = self.listing.shown() {
                    widgets.states.loading();
                    sender.oneshot_command(async move {
                        KeysCommand::Listed(number, service::list_keys().await)
                    });
                }
            }
            KeysInput::Reload { shown } => {
                if let Some(number) = self.listing.changed()
                    && shown
                {
                    list_quietly(number, &sender);
                }
            }
            KeysInput::Select(index) => {
                self.selected = Some(index);
                self.show_details(widgets);
                widgets.pane.open();
            }
            KeysInput::Expand(group) => {
                self.expanded.push(group);
                self.fill(widgets, &sender);
            }
        }
    }

    fn update_cmd_with_view(
        &mut self,
        widgets: &mut Self::Widgets,
        command: Self::CommandOutput,
        sender: ComponentSender<Self>,
        _root: &Self::Root,
    ) {
        let (number, listed) = match command {
            KeysCommand::Listed(number, listed) => (number, listed),
            KeysCommand::ListedQuietly(number, Some(listed)) => (number, Ok(listed)),
            KeysCommand::ListedQuietly(_, None) => return,
        };
        if !self.listing.is_last(number) {
            return;
        }
        let readable = matches!(&listed, Ok((error, ..)) if error.is_empty());
        if let Some(number) = self.listing.answered(readable) {
            list_quietly(number, &sender);
        }
        let (error, home, entries, problems) = match listed {
            Ok(listed) => listed,
            Err(failure) => {
                widgets.states.error(&tr!("gui-keys-unavailable"), &failure_text(&failure));
                return;
            }
        };
        if !error.is_empty() {
            let reason = decode_message(&error).map_or_else(
                |_| tr!("gui-transaction-unreadable"),
                |message| i18n::render(&message),
            );
            widgets.states.error(&tr!("gui-keys-unreadable", path = printable(&home)), &reason);
            return;
        }
        self.keys = entries.into_iter().map(Key::from_entry).collect();
        self.groups = groups(&self.keys);
        self.expanded.clear();
        let problems: Vec<String> = problems
            .iter()
            .map(|problem| {
                decode_message(problem).map_or_else(
                    |_| tr!("gui-transaction-unreadable"),
                    |message| i18n::render(&message),
                )
            })
            .collect();
        // The key shown before stays shown, when the keyring still holds it.
        let selected =
            self.selected.and_then(|index| self.keys.get(index)).map(|key| key.fingerprint.clone());
        self.selected = selected
            .and_then(|fingerprint| self.keys.iter().position(|key| key.fingerprint == fingerprint))
            .or_else(|| self.groups.first().and_then(|group| group.keys.first().copied()));
        self.fill_with(widgets, &sender, &home, &problems);
        self.show_details(widgets);
        if self.keys.is_empty() {
            widgets.states.empty(&tr!("gui-keys-none"), Some(&tr!("gui-keys-none-detail")));
        } else {
            widgets.states.content();
        }
    }
}

impl Keys {
    /// Builds the groups again, with the status and the problems of the last listing.
    fn fill(&self, widgets: &mut KeysWidgets, sender: &ComponentSender<Self>) {
        let status_group = widgets.shown_groups.first().cloned();
        for group in widgets.shown_groups.drain(..).skip(1) {
            widgets.page.remove(&group);
        }
        if let Some(status_group) = status_group {
            widgets.shown_groups.push(status_group);
        }
        self.add_groups(widgets, sender);
    }

    /// Builds the page: the status of the keyring, its problems, then each group.
    fn fill_with(
        &self,
        widgets: &mut KeysWidgets,
        sender: &ComponentSender<Self>,
        home: &str,
        problems: &[String],
    ) {
        for group in widgets.shown_groups.drain(..) {
            widgets.page.remove(&group);
        }
        let status_group = adw::PreferencesGroup::new();
        status_group.add(&status_card(status(&self.keys), home));
        for problem in problems {
            let row = adw::ActionRow::builder().use_markup(false).title(problem).build();
            row.add_prefix(&accessible::icon("dialog-warning-symbolic"));
            row.add_css_class("warning");
            status_group.add(&row);
        }
        widgets.page.add(&status_group);
        widgets.shown_groups.push(status_group);
        self.add_groups(widgets, sender);
    }

    fn add_groups(&self, widgets: &mut KeysWidgets, sender: &ComponentSender<Self>) {
        for (index, group) in self.groups.iter().enumerate() {
            let (title, description) = group_title(group);
            // A group reads its texts as markup, and the name of a keyring is the name of a file.
            let widget = adw::PreferencesGroup::builder()
                .title(gtk::glib::markup_escape_text(&title))
                .description(gtk::glib::markup_escape_text(&description))
                .build();
            widget.set_header_suffix(Some(
                &gtk::Label::builder()
                    .label(tr!("gui-keys-count", count = group.keys.len()))
                    .css_classes(["dim-label"])
                    .build(),
            ));
            let expanded = self.expanded.contains(&index);
            let shown = if expanded { group.keys.len() } else { VISIBLE_ROWS };
            for &key_index in group.keys.iter().take(shown) {
                let Some(key) = self.keys.get(key_index) else { continue };
                widget.add(&key_row(key, key_index, sender));
            }
            let hidden = group.keys.len().saturating_sub(shown);
            if hidden > 0 {
                let more =
                    adw::ButtonRow::builder().title(tr!("gui-keys-more", count = hidden)).build();
                let input = sender.input_sender().clone();
                more.connect_activated(move |_| input.emit(KeysInput::Expand(index)));
                widget.add(&more);
            }
            widgets.page.add(&widget);
            widgets.shown_groups.push(widget);
        }
    }

    fn show_details(&self, widgets: &KeysWidgets) {
        clear(&widgets.details);
        let Some(key) = self.selected.and_then(|index| self.keys.get(index)) else { return };
        let (name, email) = key.name_and_email();
        let heading =
            gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(4).build();
        heading.append(
            &gtk::Label::builder()
                .label(name)
                .xalign(0.0)
                .wrap(true)
                .css_classes(["title-2"])
                .build(),
        );
        let origin = origin_text(key);
        let subtitle = if email.is_empty() { origin } else { format!("{email} · {origin}") };
        heading.append(
            &gtk::Label::builder()
                .label(subtitle)
                .xalign(0.0)
                .wrap(true)
                .css_classes(["dim-label"])
                .build(),
        );
        widgets.details.append(&heading);

        let fingerprint =
            gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).build();
        fingerprint.append(
            &gtk::Label::builder()
                .label(tr!("gui-keys-fingerprint"))
                .xalign(0.0)
                .css_classes(["dim-label", "caption"])
                .build(),
        );
        let code = gtk::Label::builder()
            .label(grouped_fingerprint(&printable(&key.fingerprint)))
            .xalign(0.0)
            .wrap(true)
            .selectable(true)
            .css_classes(["monospace", "card", "tile"])
            .build();
        fingerprint.append(&code);
        widgets.details.append(&fingerprint);

        let facts = boxed_list();
        for (label, value) in self.facts(key) {
            let row = adw::ActionRow::builder().use_markup(false).title(label).build();
            row.add_suffix(&gtk::Label::builder().label(value).wrap(true).xalign(1.0).build());
            facts.append(&row);
        }
        widgets.details.append(&facts);
    }

    fn facts(&self, key: &Key) -> Vec<(String, String)> {
        let date = |seconds: i64| piko_txn::history::render_timestamp(seconds, self.zone);
        let mut facts = vec![
            (tr!("gui-keys-validity"), trust_text(&key.validity)),
            (tr!("gui-keys-owner-trust"), trust_text(&key.owner_trust)),
            (tr!("gui-keys-algorithm"), printable(&key.algorithm)),
        ];
        if key.created > 0 {
            facts.push((tr!("gui-keys-created"), date(key.created)));
        }
        let expires = if key.expires > 0 { date(key.expires) } else { tr!("gui-keys-never") };
        facts.push((tr!("gui-keys-expires"), expires));
        let (state, _) = badge(key);
        if key.revoked || key.expired || key.disabled {
            facts.push((tr!("gui-keys-state"), state));
        }
        for other in key.user_ids.iter().skip(1) {
            facts.push((tr!("gui-keys-identity"), printable(other)));
        }
        facts
    }
}

/// Asks the service for the keys again, if it lists them with no password.
fn list_quietly(number: u64, sender: &ComponentSender<Keys>) {
    sender.oneshot_command(async move {
        KeysCommand::ListedQuietly(number, service::list_keys_quietly().await)
    });
}

fn status_card(status: Status, home: &str) -> gtk::Box {
    let card = gtk::Box::builder().spacing(14).css_classes(["card", "tile"]).build();
    let (icon, style, title, detail) = if status.ready {
        (
            "object-select-symbolic",
            "success",
            tr!("gui-keys-ready"),
            tr!("gui-keys-ready-detail", vendors = status.vendors, valid = status.valid_others),
        )
    } else {
        (
            "dialog-warning-symbolic",
            "warning",
            tr!("gui-keys-not-ready"),
            tr!("gui-keys-not-ready-detail"),
        )
    };
    let image = gtk::Image::builder()
        .icon_name(icon)
        .accessible_role(gtk::AccessibleRole::Presentation)
        .pixel_size(22)
        .css_classes([style])
        .build();
    card.append(&image);
    let text = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(2).build();
    text.append(
        &gtk::Label::builder().label(title).xalign(0.0).css_classes(["heading", style]).build(),
    );
    text.append(&gtk::Label::builder().label(detail).xalign(0.0).wrap(true).build());
    text.append(
        &gtk::Label::builder()
            .label(printable(home))
            .xalign(0.0)
            .selectable(true)
            .css_classes(["dim-label", "caption", "monospace"])
            .build(),
    );
    card.append(&text);
    card
}

fn group_title(group: &Group) -> (String, String) {
    match group.origin.as_str() {
        origin::ADDED => (tr!("gui-keys-group-added"), tr!("gui-keys-group-added-detail")),
        origin::VENDOR => (
            tr!("gui-keys-group-vendor", keyring = printable(&group.keyring)),
            tr!("gui-keys-group-vendor-detail", keyring = printable(&group.keyring)),
        ),
        origin::LOCAL => (tr!("gui-keys-group-local"), tr!("gui-keys-group-local-detail")),
        _ => (tr!("gui-keys-group-other"), tr!("gui-keys-group-other-detail")),
    }
}

/// Where the trust of `key` comes from, as a phrase.
fn origin_text(key: &Key) -> String {
    match key.origin.as_str() {
        origin::LOCAL => tr!("gui-keys-origin-local"),
        origin::VENDOR => tr!("gui-keys-origin-vendor", keyring = printable(&key.keyring)),
        origin::ADDED => tr!("gui-keys-origin-added"),
        _ => tr!("gui-keys-origin-other"),
    }
}

/// The row of one key, which shows its details when it is activated.
fn key_row(key: &Key, index: usize, sender: &ComponentSender<Keys>) -> adw::ActionRow {
    let (name, _) = key.name_and_email();
    let row = adw::ActionRow::builder()
        .use_markup(false)
        .title(name)
        .subtitle(format!(
            "{} · {}",
            short_fingerprint(&printable(&key.fingerprint)),
            printable(&key.algorithm)
        ))
        .activatable(true)
        .build();
    let (text, style) = badge(key);
    row.add_suffix(
        &gtk::Label::builder()
            .label(text)
            .valign(gtk::Align::Center)
            .css_classes(["badge", style])
            .build(),
    );
    let input = sender.input_sender().clone();
    row.connect_activated(move |_| input.emit(KeysInput::Select(index)));
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(fingerprint: &str, origin: &str, keyring: &str, validity: &str) -> Key {
        Key {
            fingerprint: fingerprint.to_owned(),
            user_ids: vec![format!("{fingerprint} <{fingerprint}@example.org>")],
            origin: origin.to_owned(),
            keyring: keyring.to_owned(),
            validity: validity.to_owned(),
            owner_trust: trust::UNKNOWN.to_owned(),
            algorithm: "ed25519".to_owned(),
            created: 0,
            expires: 0,
            disabled: false,
            revoked: false,
            expired: false,
        }
    }

    /// The keys the user added come first, then the master keys of each keyring, the local
    /// key, and the others; an origin this version does not know joins the others.
    #[test]
    fn the_keys_are_grouped_by_origin_in_the_order_of_the_screen() {
        let keys = [
            key("A", origin::OTHER, "", trust::FULL),
            key("B", origin::LOCAL, "", trust::ULTIMATE),
            key("C", origin::VENDOR, "manjaro", trust::FULL),
            key("D", origin::VENDOR, "archlinux", trust::FULL),
            key("E", origin::ADDED, "", trust::FULL),
            key("F", "future", "", trust::UNKNOWN),
        ];
        let groups = groups(&keys);
        let shape: Vec<(&str, &str, &[usize])> = groups
            .iter()
            .map(|group| (group.origin.as_str(), group.keyring.as_str(), group.keys.as_slice()))
            .collect();
        assert_eq!(
            shape,
            [
                (origin::ADDED, "", &[4][..]),
                (origin::VENDOR, "archlinux", &[3][..]),
                (origin::VENDOR, "manjaro", &[2][..]),
                (origin::LOCAL, "", &[1][..]),
                (origin::OTHER, "", &[0, 5][..]),
            ]
        );
        assert_eq!(status(&keys), Status { ready: true, vendors: 2, valid_others: 1 });
    }

    #[test]
    fn a_fingerprint_is_shown_in_groups_of_four() {
        let fingerprint = "A1B2C3D4E5F60718293A4B5C6D7E8F901A2B3C4D";
        assert_eq!(
            grouped_fingerprint(fingerprint),
            "A1B2 C3D4 E5F6 0718 293A 4B5C 6D7E 8F90 1A2B 3C4D"
        );
        assert_eq!(short_fingerprint(fingerprint), "A1B2 … 3C4D");
    }

    #[test]
    fn a_user_id_is_split_into_its_name_and_its_address() {
        let mut each = key("A", origin::ADDED, "", trust::FULL);
        each.user_ids = vec!["Pacman Keyring Master Key <pacman@localhost>".to_owned()];
        assert_eq!(
            each.name_and_email(),
            ("Pacman Keyring Master Key".to_owned(), "pacman@localhost".to_owned())
        );
        each.user_ids = vec!["No address".to_owned()];
        assert_eq!(each.name_and_email(), ("No address".to_owned(), String::new()));
    }
}
