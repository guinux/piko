//! The `.pacnew` screen: the `.pacnew` and `.pacsave` files the packages left, the comparison
//! of one with the installed file, and its resolution.
//!
//! The service lists the files, sends the bytes of a pair, and resolves it (`ListPending`,
//! `ReadPending`, `MergePending`, `ResolvePending`). The list asks polkit for an action an active
//! session gets with no password; a read and a resolution ask for the merge action, which needs one.
//! So the screen lists the files once it is shown, and reads a file only once the user selects it.
//! The comparison and the merge are `piko_txn::merge::merge_lines`, run here: the service never
//! starts a program for a caller. A merge goes with the bytes it was made from, so the service refuses
//! it when a file changed since.

use std::ops::ControlFlow;

use piko_db::{printable, printable_lines};
use piko_dbus::{PendingContents, PendingEntry, WireMessage, decode_message, resolution, verdict};
use piko_txn::merge::{
    Block, Context, MAX_DIFFERENCES, Merged, Pair, Side, Tally, as_text, merge_lines,
};
use relm4::adw::prelude::*;
use relm4::{Component, ComponentParts, ComponentSender, adw, gtk};

use crate::accessible;
use crate::i18n::{self, tr};
use crate::listing::Listing;
use crate::service;
use crate::states::States;
use crate::transaction::client::Failure;
use crate::transaction::pages::failure_text;
use crate::widgets::{boxed_list, clear};

/// The width of the list of files, in pixels, beside the comparison.
const LIST_WIDTH: i32 = 340;

/// The widest the comparison grows, in pixels.
const CONTENT_WIDTH: i32 = 900;

/// One pending file, as the service listed it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Entry {
    /// The pending file, absolute: the name the service knows it by.
    pacfile: String,
    /// The installed file it belongs to, absolute.
    target: String,
    /// `pacnew`, `pacsave` or `pacsave.N`.
    kind: String,
    /// The installed package that lists the file.
    package: String,
    /// The version of that package.
    version: String,
    /// One of `piko_dbus::verdict`.
    verdict: String,
}

impl Entry {
    fn from_entry(entry: PendingEntry) -> Self {
        let PendingEntry { pacfile, target, kind, package, version, verdict } = entry;
        Self { pacfile, target, kind, package, version, verdict }
    }

    /// Whether the file is a `.pacsave`, the copy the user had, rather than a `.pacnew`.
    fn is_pacsave(&self) -> bool {
        self.kind.starts_with("pacsave")
    }
}

/// The resolutions the service accepts for a pending file.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Offers {
    /// Delete the pending file.
    remove: bool,
    /// Move the pending file over the installed one.
    overwrite: bool,
    /// Write merged contents over the installed file.
    merge: bool,
}

/// The resolutions `piko merge` offers for `entry`, which are the ones the service accepts: none
/// for a pair that cannot be read, removal for any other, and the other two only for a pair that
/// differs, of a kind with a current version to merge with. A protected file differs too, under a
/// verdict of its own, so it gets removal alone.
pub(crate) fn offers(entry: &Entry) -> Offers {
    if entry.verdict == verdict::UNREADABLE {
        return Offers::default();
    }
    let mergeable = entry.kind == "pacnew" || entry.kind == "pacsave";
    let both = mergeable && entry.verdict == verdict::DIFFERS;
    Offers { remove: true, overwrite: both, merge: both }
}

/// The resolutions the screen offers for `entry` once `comparison` is known: those of
/// [`offers`], with no merge for a pair that is not text or has too many differences to show.
fn offered(entry: &Entry, comparison: &Comparison) -> Offers {
    let mut offered = offers(entry);
    offered.merge &= mergeable(comparison).is_some();
    offered
}

/// The comparison a merge can be built from: a pair of text that `Merged::reviewable` allows.
fn mergeable(comparison: &Comparison) -> Option<&Merged> {
    match comparison {
        Comparison::Read { merged: Some(merged), .. } if merged.reviewable() => Some(merged),
        _ => None,
    }
}

/// The resolution the screen recommends for `entry`: removal for a file identical to the
/// installed one, and the merge when a base tells each change from a conflict. Otherwise none:
/// the user must read the differences.
fn recommended(entry: &Entry, comparison: &Comparison) -> Option<&'static str> {
    if entry.verdict == verdict::IDENTICAL {
        return Some(resolution::REMOVE);
    }
    let three_way = mergeable(comparison).is_some_and(|merged| merged.three_way);
    (three_way && offered(entry, comparison).merge).then_some(resolution::MERGE)
}

/// The side of each conflict, once the user chose one for each.
fn sides(choices: &[Option<Side>]) -> Option<Vec<Side>> {
    choices.iter().copied().collect()
}

/// Whether the resolution `chosen` can be applied: a merge needs a side for each conflict.
fn can_apply(chosen: Option<&str>, choices: &[Option<Side>]) -> bool {
    match chosen {
        None => false,
        Some(resolution::MERGE) => sides(choices).is_some(),
        Some(_) => true,
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// What the screen knows of the pair it shows.
#[derive(Clone, Debug)]
pub(crate) enum Comparison {
    /// The pair cannot be read: the reason.
    Failed(String),
    /// The pair was read.
    Read {
        target_found: bool,
        /// The comparison, when both files are text.
        merged: Option<Merged>,
        /// The bytes that were compared.
        pair: Pair,
    },
}

fn compare(contents: PendingContents) -> Comparison {
    let (failure, target_found, target, pacfile, base_found, base) = contents;
    if !failure.is_empty() {
        return Comparison::Failed(render(&failure));
    }
    let base = if base_found { as_text(&base) } else { None };
    let merged = match (as_text(&target), as_text(&pacfile)) {
        (Some(ours), Some(theirs)) if target_found => Some(merge_lines(base, ours, theirs)),
        _ => None,
    };
    let pair = Pair { target: target_found.then_some(target), pacfile: Some(pacfile) };
    Comparison::Read { target_found, merged, pair }
}

fn render(message: &WireMessage) -> String {
    decode_message(message)
        .map_or_else(|_| tr!("gui-transaction-unreadable"), |message| i18n::render(&message))
}

/// What became of the resolutions the user asked for together.
#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct Resolutions {
    /// The pending files the service tried to resolve, absolute: each can have changed.
    tried: Vec<String>,
    /// Why each one that failed failed. A dismissed authentication dialog is the user's choice,
    /// and has nothing to say.
    failures: Vec<String>,
}

impl Resolutions {
    /// Takes in the answer for `pacfile`. `Break` when the service did not take the request: it
    /// would answer the next one the same way, after another password dialog.
    fn take(&mut self, pacfile: String, answer: Result<WireMessage, Failure>) -> ControlFlow<()> {
        let failure = match answer {
            Ok(message) => {
                self.tried.push(pacfile);
                if !message.is_empty() {
                    self.failures.push(render(&message));
                }
                return ControlFlow::Continue(());
            }
            Err(failure) => failure,
        };
        match failure {
            Failure::Dismissed => {}
            Failure::Busy
            | Failure::Stopping
            | Failure::NotAuthorized
            | Failure::Unavailable(_) => self.failures.push(failure_text(&failure)),
            // The service can have resolved the file before it stopped answering.
            Failure::Stopped | Failure::File(..) | Failure::Other(_) => {
                self.tried.push(pacfile);
                self.failures.push(failure_text(&failure));
            }
        }
        ControlFlow::Break(())
    }
}

/// Where the file shown is in `entries`, when the service still lists it as it was. Its
/// comparison and the sides chosen then stay. The service refuses a merge made from other bytes
/// than those of the two files, so an old comparison cannot be written. A file whose comparison
/// failed does not stay: the user can then select it again, which reads it again.
fn kept(
    shown: Option<&Entry>,
    comparison: Option<&Comparison>,
    entries: &[Entry],
) -> Option<usize> {
    if matches!(comparison, Some(Comparison::Failed(_))) {
        return None;
    }
    let shown = shown?;
    entries.iter().position(|entry| entry == shown)
}

#[derive(Debug)]
pub(crate) struct Merge {
    listing: Listing,
    entries: Vec<Entry>,
    /// The file to read and show once the list comes, absolute.
    wanted: Option<String>,
    /// The file shown.
    selected: Option<usize>,
    /// The number of the last read. An answer of an older one is dropped.
    read: u64,
    comparison: Option<Comparison>,
    /// The side chosen for each conflict, in order: none until the user chooses one.
    choices: Vec<Option<Side>>,
    /// The resolution the user chose for the file shown: one of `piko_dbus::resolution`.
    chosen: Option<&'static str>,
    resolving: bool,
}

#[derive(Debug)]
pub(crate) enum MergeInput {
    /// The screen is shown: list the files the first time, after a change and after a failure.
    Shown,
    /// The system was read again: a transaction can have left a file. `shown` when this screen
    /// shows.
    Reload { shown: bool },
    /// List the files again, and show this one, absolute, once listed.
    Reveal(String),
    /// Show the file at this index.
    Open(usize),
    /// Take this side for the conflict at this index.
    Choose(usize, Side),
    /// Choose how to resolve the file shown: one of `piko_dbus::resolution`.
    Pick(&'static str),
    /// Apply the resolution chosen for the file shown.
    Apply,
    /// Remove every pending file identical to its installed file.
    RemoveIdentical,
}

/// What a worker task reports.
#[derive(Debug)]
pub(crate) enum MergeCommand {
    /// The files of the request of this number.
    Listed(u64, Result<(Vec<PendingEntry>, Vec<WireMessage>), Failure>),
    /// The files of the quiet request of this number, if the service listed them with no
    /// password.
    ListedQuietly(u64, Option<(Vec<PendingEntry>, Vec<WireMessage>)>),
    /// The pair of the read of this number, read.
    Read(u64, Result<PendingContents, Failure>),
    /// The pair of the read of this number, compared.
    Compared(u64, Comparison),
    /// The resolutions are done.
    Resolved(Resolutions),
    /// The number of pending files, for the quiet request of this number, if the service listed
    /// them with no password.
    Counted(u64, Option<usize>),
}

#[derive(Debug)]
pub(crate) struct MergeWidgets {
    states: States,
    /// The banner that offers to remove the identical files.
    banner: adw::Banner,
    list: gtk::ListBox,
    detail: gtk::Box,
    /// The problems met while listing.
    problems: gtk::Box,
    /// The bar under the comparison: what the chosen resolution needs, and its button.
    bar: gtk::ActionBar,
    /// What the chosen resolution still needs.
    bar_status: gtk::Label,
    /// The button that applies the chosen resolution.
    bar_button: gtk::Button,
    /// The choice of the merge, which choosing a side of a conflict selects.
    merge_check: Option<gtk::CheckButton>,
    /// The file the merge writes, as the sides chosen make it.
    preview: Option<gtk::Box>,
}

impl Component for Merge {
    type Input = MergeInput;
    /// The number of pending files, each time it is known.
    type Output = usize;
    type Init = ();
    type Root = gtk::Box;
    type Widgets = MergeWidgets;
    type CommandOutput = MergeCommand;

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
            .button_label(tr!("gui-merge-remove-identical"))
            .revealed(false)
            .build();
        let input = sender.input_sender().clone();
        banner.connect_button_clicked(move |_| input.emit(MergeInput::RemoveIdentical));

        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::Single)
            .css_classes(["navigation-sidebar"])
            .build();
        let input = sender.input_sender().clone();
        list.connect_row_selected(move |_, row| {
            if let Some(index) = row.and_then(|row| usize::try_from(row.index()).ok()) {
                input.emit(MergeInput::Open(index));
            }
        });
        let problems = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .margin_start(12)
            .margin_end(12)
            .margin_bottom(12)
            .build();
        let side = gtk::Box::builder().orientation(gtk::Orientation::Vertical).build();
        side.append(&list);
        side.append(&problems);
        let list_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&side)
            .build();

        let detail = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(20)
            .margin_top(20)
            .margin_bottom(32)
            .margin_start(24)
            .margin_end(24)
            .build();
        let clamp = adw::Clamp::builder().maximum_size(CONTENT_WIDTH).child(&detail).build();
        let detail_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&clamp)
            .build();
        let bar_status = gtk::Label::builder()
            .xalign(0.0)
            .margin_start(6)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["dim-label"])
            .build();
        let bar_button = gtk::Button::builder().css_classes(["pill"]).build();
        let input = sender.input_sender().clone();
        bar_button.connect_clicked(move |_| input.emit(MergeInput::Apply));
        let bar = gtk::ActionBar::builder().revealed(false).build();
        bar.pack_start(&bar_status);
        bar.pack_end(&bar_button);
        let detail_side = gtk::Box::new(gtk::Orientation::Vertical, 0);
        detail_side.append(&detail_scroll);
        detail_side.append(&bar);
        let paned = gtk::Paned::builder()
            .orientation(gtk::Orientation::Horizontal)
            .start_child(&list_scroll)
            .end_child(&detail_side)
            .shrink_start_child(false)
            .shrink_end_child(false)
            .position(LIST_WIDTH)
            .vexpand(true)
            .build();
        let states = States::new(&paned, "document-edit-symbolic");
        root.append(&banner);
        root.append(states.widget());
        let model = Self {
            listing: Listing::default(),
            entries: Vec::new(),
            wanted: None,
            selected: None,
            read: 0,
            comparison: None,
            choices: Vec::new(),
            chosen: None,
            resolving: false,
        };
        let widgets = MergeWidgets {
            states,
            banner,
            list,
            detail,
            problems,
            bar,
            bar_status,
            bar_button,
            merge_check: None,
            preview: None,
        };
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
            MergeInput::Shown => {
                if let Some(number) = self.listing.shown() {
                    list(number, widgets, &sender);
                }
            }
            MergeInput::Reload { shown } => {
                if let Some(number) = self.listing.changed() {
                    if shown {
                        list_quietly(number, &sender);
                    } else {
                        count(number, &sender);
                    }
                }
            }
            // The list is asked for again even when it is not stale: the transaction that left
            // the file can end before the window reads the system again.
            MergeInput::Reveal(pacfile) => {
                self.wanted = Some(pacfile);
                list(self.listing.ask(), widgets, &sender);
            }
            MergeInput::Open(index) => {
                if self.selected != Some(index) {
                    self.open(widgets, index, &sender);
                }
            }
            MergeInput::Choose(index, side) => {
                if let Some(choice) = self.choices.get_mut(index) {
                    *choice = Some(side);
                }
                // A side of a conflict is a choice for the merge. Selecting its row sends
                // `Pick`, which shows the decision.
                match &widgets.merge_check {
                    Some(check) if !check.is_active() => check.set_active(true),
                    _ => self.show_decision(widgets),
                }
            }
            MergeInput::Pick(chosen) => {
                self.chosen = Some(chosen);
                self.show_decision(widgets);
            }
            MergeInput::Apply => {
                if let Some(chosen) = self.chosen
                    && can_apply(Some(chosen), &self.choices)
                {
                    self.resolve(widgets, chosen, &sender);
                }
            }
            MergeInput::RemoveIdentical => {
                let identical: Vec<String> = self
                    .entries
                    .iter()
                    .filter(|entry| entry.verdict == verdict::IDENTICAL)
                    .map(|entry| entry.pacfile.clone())
                    .collect();
                self.start_resolving(widgets);
                sender.oneshot_command(async move {
                    let mut resolutions = Resolutions::default();
                    for pacfile in identical {
                        let answer =
                            service::resolve_pending(pacfile.clone(), resolution::REMOVE).await;
                        if resolutions.take(pacfile, answer).is_break() {
                            break;
                        }
                    }
                    MergeCommand::Resolved(resolutions)
                });
            }
        }
    }

    fn update_cmd_with_view(
        &mut self,
        widgets: &mut Self::Widgets,
        command: Self::CommandOutput,
        sender: ComponentSender<Self>,
        root: &Self::Root,
    ) {
        match command {
            MergeCommand::Listed(number, listed) if self.listing.is_last(number) => {
                if let Some(number) = self.listing.answered(listed.is_ok()) {
                    list_quietly(number, &sender);
                }
                match listed {
                    Ok((entries, problems)) => {
                        let wanted = self.wanted.take();
                        self.listed(widgets, entries, &problems, wanted, &sender);
                    }
                    Err(failure) => {
                        widgets.banner.set_revealed(false);
                        widgets
                            .states
                            .error(&tr!("gui-merge-unavailable"), &failure_text(&failure));
                    }
                }
            }
            MergeCommand::ListedQuietly(number, Some((entries, problems)))
                if self.listing.is_last(number) =>
            {
                self.listing.answered(true);
                self.listed(widgets, entries, &problems, None, &sender);
            }
            MergeCommand::Counted(number, Some(count)) if self.listing.is_last(number) => {
                // The sidebar is gone only when the window is.
                let _ = sender.output(count);
            }
            MergeCommand::Read(read, contents) if read == self.read => match contents {
                Ok(contents) => {
                    sender.spawn_oneshot_command(move || {
                        MergeCommand::Compared(read, compare(contents))
                    });
                }
                Err(failure) => {
                    self.comparison = Some(Comparison::Failed(failure_text(&failure)));
                    self.show(widgets, &sender);
                }
            },
            MergeCommand::Compared(read, comparison) if read == self.read => {
                self.choices = match &comparison {
                    Comparison::Read { merged: Some(merged), .. } => {
                        vec![None; merged.conflicts()]
                    }
                    _ => Vec::new(),
                };
                self.comparison = Some(comparison);
                self.show(widgets, &sender);
            }
            MergeCommand::Resolved(Resolutions { tried, failures }) => {
                self.resolving = false;
                widgets.detail.set_sensitive(true);
                widgets.bar.set_sensitive(true);
                widgets.banner.set_sensitive(true);
                if !failures.is_empty() {
                    let dialog = adw::AlertDialog::builder()
                        .heading(tr!("gui-merge-failed"))
                        .body(failures.join("\n"))
                        .build();
                    dialog.add_response("close", &tr!("gui-end-close"));
                    dialog.present(Some(root));
                }
                // A request the service did not take changed nothing: the comparison and the
                // sides chosen stay.
                if !tried.is_empty() {
                    let shown = self.selected.and_then(|index| self.entries.get(index));
                    self.wanted = shown
                        .map(|entry| entry.pacfile.clone())
                        .filter(|file| tried.contains(file));
                    list(self.listing.ask(), widgets, &sender);
                }
            }
            _ => {}
        }
    }
}

/// Asks the service for the pending files.
fn list(number: u64, widgets: &MergeWidgets, sender: &ComponentSender<Merge>) {
    widgets.states.loading();
    sender.oneshot_command(
        async move { MergeCommand::Listed(number, service::list_pending().await) },
    );
}

/// Asks the service for the pending files again, if it lists them with no password.
fn list_quietly(number: u64, sender: &ComponentSender<Merge>) {
    sender.oneshot_command(async move {
        MergeCommand::ListedQuietly(number, service::list_pending_quietly().await)
    });
}

/// Counts the pending files for the sidebar, if the service lists them with no password. The
/// list itself is asked for only when the screen is shown.
fn count(number: u64, sender: &ComponentSender<Merge>) {
    sender.oneshot_command(async move {
        let listed = service::list_pending_quietly().await;
        MergeCommand::Counted(number, listed.map(|(entries, _)| entries.len()))
    });
}

impl Merge {
    /// Shows the pending files the service listed. `wanted` is a file to read again and show.
    fn listed(
        &mut self,
        widgets: &MergeWidgets,
        entries: Vec<PendingEntry>,
        problems: &[WireMessage],
        wanted: Option<String>,
        sender: &ComponentSender<Self>,
    ) {
        let entries: Vec<Entry> = entries.into_iter().map(Entry::from_entry).collect();
        let shown = self.selected.and_then(|index| self.entries.get(index));
        let index = match &wanted {
            Some(pacfile) => entries.iter().position(|entry| entry.pacfile == *pacfile),
            None => kept(shown, self.comparison.as_ref(), &entries),
        };
        self.entries = entries;
        self.selected = if wanted.is_none() { index } else { None };
        if self.selected.is_none() {
            // The answer to a read under way is for a file that shows no more.
            self.read = self.read.wrapping_add(1);
            self.comparison = None;
        }
        // The sidebar is gone only when the window is.
        let _ = sender.output(self.entries.len());
        clear(&widgets.problems);
        for problem in problems {
            let label = gtk::Label::builder()
                .label(render(problem))
                .xalign(0.0)
                .wrap(true)
                .css_classes(["warning", "caption"])
                .build();
            widgets.problems.append(&label);
        }
        while let Some(row) = widgets.list.row_at_index(0) {
            widgets.list.remove(&row);
        }
        for entry in &self.entries {
            widgets.list.append(&entry_row(entry));
        }
        let identical =
            self.entries.iter().filter(|entry| entry.verdict == verdict::IDENTICAL).count();
        widgets.banner.set_title(&tr!("gui-merge-identical", count = identical));
        widgets.banner.set_revealed(identical > 0);
        if self.entries.is_empty() {
            widgets.bar.set_revealed(false);
            widgets.states.empty(&tr!("gui-merge-none"), Some(&tr!("gui-merge-none-detail")));
            return;
        }
        widgets.states.content();
        // Reading a file asks for a password, so no file is opened until the user selects one.
        // A file the end of a transaction asked for opens: the user chose it there. So does the
        // file of a resolution that failed: its password was just given.
        let row = index.and_then(|index| widgets.list.row_at_index(i32::try_from(index).ok()?));
        match row {
            // Selecting the row opens it, through the list's signal, unless it shows already.
            Some(row) => widgets.list.select_row(Some(&row)),
            None => {
                clear(&widgets.detail);
                widgets.bar.set_revealed(false);
                let status = adw::StatusPage::builder()
                    .icon_name("document-edit-symbolic")
                    .title(tr!("gui-merge-choose"))
                    .description(gtk::glib::markup_escape_text(&tr!("gui-merge-choose-detail")))
                    .vexpand(true)
                    .build();
                widgets.detail.append(&status);
            }
        }
    }

    fn open(&mut self, widgets: &mut MergeWidgets, index: usize, sender: &ComponentSender<Self>) {
        let Some(entry) = self.entries.get(index) else { return };
        self.selected = Some(index);
        self.comparison = None;
        self.choices.clear();
        self.chosen = None;
        widgets.bar.set_revealed(false);
        self.read = self.read.wrapping_add(1);
        let read = self.read;
        clear(&widgets.detail);
        widgets.detail.append(&heading(entry, None));
        widgets.detail.append(&adw::Spinner::builder().height_request(32).build());
        let pacfile = entry.pacfile.clone();
        if entry.verdict == verdict::UNREADABLE {
            self.comparison = Some(Comparison::Failed(tr!("gui-merge-unreadable")));
            self.show(widgets, sender);
            return;
        }
        sender.oneshot_command(async move {
            MergeCommand::Read(read, service::read_pending(pacfile).await)
        });
    }

    /// Shows the comparison of the file shown: what it is, the resolutions to choose from, then
    /// the differences, and the file a merge writes.
    fn show(&self, widgets: &mut MergeWidgets, sender: &ComponentSender<Self>) {
        clear(&widgets.detail);
        widgets.merge_check = None;
        widgets.preview = None;
        widgets.bar.set_revealed(false);
        let Some(entry) = self.selected.and_then(|index| self.entries.get(index)) else { return };
        let Some(comparison) = &self.comparison else { return };
        widgets.detail.append(&heading(entry, Some(comparison)));
        let offers = offered(entry, comparison);
        if offers != Offers::default() {
            let (options, merge_check) =
                options(entry, comparison, offers, self.chosen, sender.input_sender());
            widgets.detail.append(&options);
            widgets.merge_check = merge_check;
        }
        if let Comparison::Read { merged: Some(merged), .. } = comparison {
            let blocks = merged.differences();
            if blocks > MAX_DIFFERENCES {
                let text = if entry.verdict == verdict::PROTECTED {
                    tr!("gui-merge-too-many-protected", count = blocks)
                } else {
                    tr!("gui-merge-too-many", count = blocks)
                };
                widgets.detail.append(&note(&text));
            } else {
                let choices = offers.merge.then_some(self.choices.as_slice());
                append_comparison(&widgets.detail, entry, merged, choices, sender);
                if offers.merge {
                    let preview = gtk::Box::new(gtk::Orientation::Vertical, 0);
                    let scroll = gtk::ScrolledWindow::builder()
                        .vscrollbar_policy(gtk::PolicyType::Never)
                        .child(&preview)
                        .build();
                    let expander = gtk::Expander::builder()
                        .label(tr!("gui-merge-preview"))
                        .child(&card(&scroll))
                        .build();
                    widgets.detail.append(&expander);
                    widgets.preview = Some(preview);
                }
            }
        }
        widgets.bar.set_revealed(offers != Offers::default());
        self.show_decision(widgets);
    }

    /// Shows what the chosen resolution needs in the bar, and the file the merge writes.
    fn show_decision(&self, widgets: &MergeWidgets) {
        let entry = self.selected.and_then(|index| self.entries.get(index));
        let merged = self.comparison.as_ref().and_then(mergeable);
        let total = self.choices.len();
        let decided = self.choices.iter().flatten().count();
        if let (Some(preview), Some(merged)) = (&widgets.preview, merged) {
            clear(preview);
            match sides(&self.choices).and_then(|sides| preview_runs(merged, &sides)) {
                Some(runs) => append_preview(preview, &runs),
                None => {
                    let left = total.saturating_sub(decided);
                    preview.append(&note(&tr!("gui-merge-preview-pending", count = left)));
                }
            }
        }
        let three_way = merged.is_some_and(|merged| merged.three_way);
        let status = match self.chosen {
            None => tr!("gui-merge-bar-choose"),
            Some(resolution::MERGE) if total == 0 => tr!("gui-merge-bar-no-conflict"),
            Some(resolution::MERGE) if three_way => {
                tr!("gui-merge-bar-conflicts", decided = decided, total = total)
            }
            Some(resolution::MERGE) => {
                tr!("gui-merge-bar-differences", decided = decided, total = total)
            }
            Some(_) => String::new(),
        };
        widgets.bar_status.set_label(&status);
        let label = match (self.chosen, entry) {
            (Some(chosen), Some(entry)) => option_title(entry, chosen),
            _ => tr!("gui-merge-apply"),
        };
        widgets.bar_button.set_label(&label);
        widgets.bar_button.set_sensitive(can_apply(self.chosen, &self.choices));
        let destructive = self.chosen == Some(resolution::OVERWRITE);
        widgets.bar_button.set_css_classes(if destructive {
            &["pill", "destructive-action"]
        } else {
            &["pill", "suggested-action"]
        });
    }

    fn resolve(
        &mut self,
        widgets: &MergeWidgets,
        chosen: &'static str,
        sender: &ComponentSender<Self>,
    ) {
        if self.resolving {
            return;
        }
        let Some(entry) = self.selected.and_then(|index| self.entries.get(index)) else { return };
        let merge = if chosen == resolution::MERGE {
            let Some(Comparison::Read { merged: Some(merged), pair, .. }) = &self.comparison else {
                return;
            };
            let Some(sides) = sides(&self.choices) else { return };
            let Some(contents) = merged.resolve(&sides) else { return };
            Some((pair.clone(), contents.into_bytes()))
        } else {
            None
        };
        let pacfile = entry.pacfile.clone();
        self.start_resolving(widgets);
        sender.oneshot_command(async move {
            let answer = match merge {
                Some((pair, merged)) => service::merge_pending(pacfile.clone(), pair, merged).await,
                None => service::resolve_pending(pacfile.clone(), chosen).await,
            };
            let mut resolutions = Resolutions::default();
            let _ = resolutions.take(pacfile, answer);
            MergeCommand::Resolved(resolutions)
        });
    }

    fn start_resolving(&mut self, widgets: &MergeWidgets) {
        self.resolving = true;
        widgets.detail.set_sensitive(false);
        widgets.bar.set_sensitive(false);
        widgets.banner.set_sensitive(false);
    }
}

fn entry_row(entry: &Entry) -> gtk::ListBoxRow {
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .margin_top(6)
        .margin_bottom(6)
        .build();
    content.append(
        &gtk::Label::builder()
            .label(printable(&entry.pacfile))
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .css_classes(["monospace"])
            .build(),
    );
    let meta = gtk::Box::builder().spacing(8).build();
    let (text, style) = tag(entry);
    meta.append(&gtk::Label::builder().label(text).css_classes(["badge", style]).build());
    meta.append(
        &gtk::Label::builder()
            .label(format!("{} {}", printable(&entry.package), printable(&entry.version)))
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["dim-label", "caption"])
            .build(),
    );
    content.append(&meta);
    gtk::ListBoxRow::builder().child(&content).build()
}

/// The tag of a file in the list: how it compares, and its style class.
fn tag(entry: &Entry) -> (String, &'static str) {
    match entry.verdict.as_str() {
        verdict::IDENTICAL => (tr!("gui-merge-tag-removable"), "success"),
        verdict::TARGET_MISSING => (tr!("gui-merge-tag-missing"), "neutral"),
        verdict::UNREADABLE => (tr!("gui-merge-tag-unreadable"), "error"),
        _ => (tr!("gui-merge-tag-review"), "warning"),
    }
}

/// The title of the comparison, and what it says about the pair.
fn heading(entry: &Entry, comparison: Option<&Comparison>) -> gtk::Box {
    let heading = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(4).build();
    heading.append(
        &gtk::Label::builder()
            .label(printable(&entry.target))
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .selectable(true)
            .css_classes(["title-3", "monospace"])
            .build(),
    );
    let package = printable(&entry.package);
    let version = printable(&entry.version);
    let detail = match comparison {
        None => String::new(),
        Some(Comparison::Failed(reason)) => reason.clone(),
        Some(Comparison::Read { target_found: false, .. }) => tr!("gui-merge-detail-missing"),
        Some(Comparison::Read { .. }) if entry.verdict == verdict::PROTECTED => {
            tr!("gui-merge-detail-protected")
        }
        Some(Comparison::Read { merged: None, .. }) => tr!("gui-merge-detail-binary"),
        Some(Comparison::Read { .. }) if entry.verdict == verdict::IDENTICAL => {
            tr!("gui-merge-detail-identical")
        }
        Some(Comparison::Read { .. }) => {
            let file = printable(file_name(&entry.pacfile));
            if entry.is_pacsave() {
                tr!("gui-merge-detail-pacsave", file = file, package = package, version = version)
            } else {
                tr!("gui-merge-detail-pacnew", file = file, package = package, version = version)
            }
        }
    };
    if !detail.is_empty() {
        heading.append(
            &gtk::Label::builder()
                .label(detail)
                .xalign(0.0)
                .wrap(true)
                .css_classes(["dim-label"])
                .build(),
        );
    }
    heading
}

/// The tiles that count the blocks of `tally`: the conflicts and the changes of each side for
/// a three-way merge, the differences for a two-way one.
fn tiles(tally: Tally, three_way: bool) -> gtk::Box {
    let Tally { conflicts, theirs, ours, .. } = tally;
    let tiles = gtk::Box::builder().spacing(10).homogeneous(true).build();
    if three_way {
        tiles.append(&tile(
            &conflicts.to_string(),
            &tr!("gui-merge-tally-conflicts", count = conflicts),
            "error",
        ));
        tiles.append(&tile(
            &theirs.to_string(),
            &tr!("gui-merge-tally-theirs", count = theirs),
            "accent",
        ));
        tiles.append(&tile(
            &ours.to_string(),
            &tr!("gui-merge-tally-ours", count = ours),
            "success",
        ));
    } else {
        tiles.append(&tile(
            &conflicts.to_string(),
            &tr!("gui-merge-tally-differences", count = conflicts),
            "warning",
        ));
    }
    tiles
}

/// The tiles that count the blocks, then each conflict, then the changes merged on their own.
///
/// `choices` is the side chosen for each conflict, or `None` when no merge is offered: the
/// conflicts then show the two sides with nothing to choose.
fn append_comparison(
    container: &gtk::Box,
    entry: &Entry,
    merged: &Merged,
    choices: Option<&[Option<Side>]>,
    sender: &ComponentSender<Merge>,
) {
    let tally = merged.tally();
    if tally == Tally::default() {
        return;
    }
    let conflicts = tally.conflicts;
    container.append(&tiles(tally, merged.three_way));

    let (ours_label, theirs_label) = if entry.is_pacsave() {
        (tr!("gui-merge-side-installed"), tr!("gui-merge-side-saved"))
    } else {
        (tr!("gui-merge-side-ours"), tr!("gui-merge-side-theirs"))
    };
    let lines = merged.first_lines();
    let mut conflict = 0_usize;
    if conflicts > 0 && choices.is_some() {
        let heading = gtk::Label::builder()
            .label(tr!("gui-merge-conflicts-heading"))
            .xalign(0.0)
            .wrap(true)
            .css_classes(["heading"])
            .build();
        container.append(&heading);
    }
    let changes = boxed_list();
    for (index, (block, line)) in merged.blocks.iter().zip(lines).enumerate() {
        match block {
            Block::Conflict { base, ours, theirs } => {
                let shown = Conflict {
                    index: conflict,
                    line,
                    context: merged.context(index),
                    base: merged.three_way.then_some(base),
                    ours: (ours, &ours_label),
                    theirs: (theirs, &theirs_label),
                };
                let card = conflict_card(
                    &shown,
                    choices.map_or(Choice::Fixed, |choices| {
                        Choice::Open(choices.get(conflict).copied().flatten())
                    }),
                    sender.input_sender(),
                );
                container.append(&card);
                conflict = conflict.saturating_add(1);
            }
            Block::Theirs { base, theirs } => {
                changes.append(&change_row(
                    &tr!("gui-merge-from-package"),
                    "accent",
                    line,
                    base,
                    theirs,
                ));
            }
            Block::Ours { base, ours } => {
                changes.append(&change_row(
                    &tr!("gui-merge-from-you"),
                    "success",
                    line,
                    base,
                    ours,
                ));
            }
            Block::Both { base, lines } => {
                changes.append(&change_row(
                    &tr!("gui-merge-from-both"),
                    "neutral",
                    line,
                    base,
                    lines,
                ));
            }
            _ => {}
        }
    }
    if changes.first_child().is_some() {
        let heading = gtk::Label::builder()
            .label(tr!("gui-merge-merged"))
            .xalign(0.0)
            .css_classes(["heading"])
            .build();
        container.append(&heading);
        container.append(&changes);
    }
}

/// Whether the user chooses a side of a conflict, and the side chosen.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Choice {
    /// No merge is offered: the sides have no check button.
    Fixed,
    /// The user chooses a side: the side chosen so far, if any.
    Open(Option<Side>),
}

/// One conflict, as its card shows it.
struct Conflict<'a> {
    /// Its position among the conflicts.
    index: usize,
    /// The line it starts at in the installed file.
    line: usize,
    /// The lines around it.
    context: Context<'a>,
    /// The lines of the original version, when there is one.
    base: Option<&'a str>,
    /// The lines of the installed file, and the name of that side.
    ours: (&'a str, &'a str),
    /// The lines of the pending file, and the name of that side.
    theirs: (&'a str, &'a str),
}

/// A conflict between the lines around it: the original version, the two sides, and the side
/// `choice` says the user chose.
fn conflict_card(
    conflict: &Conflict<'_>,
    choice: Choice,
    input: &relm4::Sender<MergeInput>,
) -> gtk::Box {
    let &Conflict { index, line, context, base, ours, theirs } = conflict;
    let card =
        gtk::Box::builder().orientation(gtk::Orientation::Vertical).css_classes(["card"]).build();
    let header = gtk::Box::builder()
        .spacing(10)
        .margin_top(10)
        .margin_bottom(10)
        .margin_start(14)
        .margin_end(14)
        .build();
    header.append(
        &gtk::Label::builder()
            .label(tr!("gui-merge-conflict"))
            .css_classes(["badge", "error"])
            .build(),
    );
    header.append(
        &gtk::Label::builder()
            .label(tr!("gui-merge-line", line = line))
            .css_classes(["heading"])
            .build(),
    );
    card.append(&header);
    if !context.before.is_empty() {
        let row = conflict_row();
        row.append(&code(context.before, Some("dim-label")));
        card.append(&row);
    }
    if let Some(base) = base {
        card.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        let row = conflict_row();
        row.append(&code(base, Some("dim-label")));
        row.append(&side_label(&tr!("gui-merge-side-base")));
        card.append(&row);
    }
    let mut group: Option<gtk::CheckButton> = None;
    for (side, (lines, label)) in [(Side::Ours, ours), (Side::Theirs, theirs)] {
        card.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        let row = conflict_row();
        if let Choice::Open(chosen) = choice {
            let check = gtk::CheckButton::builder()
                .active(chosen == Some(side))
                .valign(gtk::Align::Center)
                .build();
            accessible::label(&check, &tr!("gui-merge-choose-side", line = line, side = label));
            check.set_group(group.as_ref());
            group.get_or_insert_with(|| check.clone());
            let input = input.clone();
            check.connect_toggled(move |check| {
                if check.is_active() {
                    input.emit(MergeInput::Choose(index, side));
                }
            });
            row.append(&check);
        }
        row.append(&code(lines, None));
        row.append(&side_label(label));
        card.append(&row);
    }
    if !context.after.is_empty() {
        card.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        let row = conflict_row();
        row.append(&code(context.after, Some("dim-label")));
        card.append(&row);
    }
    card
}

/// An empty row of the card of a conflict.
fn conflict_row() -> gtk::Box {
    gtk::Box::builder()
        .spacing(12)
        .margin_top(8)
        .margin_bottom(8)
        .margin_start(14)
        .margin_end(14)
        .build()
}

/// The name of the version a row of a conflict shows.
fn side_label(label: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(label)
        .valign(gtk::Align::Center)
        .css_classes(["dim-label", "caption"])
        .build()
}

/// The side whose change a run of lines of the merged file holds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Origin {
    /// The two files share the lines.
    Shared,
    /// The installed file.
    Ours,
    /// The pending file.
    Theirs,
    /// Both files made the same change.
    Both,
}

/// One run of lines of the merged file.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Run<'a> {
    /// The line it starts at in the merged file, counting from 1.
    first: usize,
    lines: &'a str,
    origin: Origin,
}

/// The merged file, one run for each block that leaves lines in it. `None` when `sides` does
/// not hold one side for each conflict.
fn preview_runs<'a>(merged: &'a Merged, sides: &[Side]) -> Option<Vec<Run<'a>>> {
    let resolved = merged.resolved_blocks(sides)?;
    let mut sides = sides.iter();
    let mut first = 1_usize;
    let mut runs = Vec::with_capacity(resolved.len());
    for (block, lines) in merged.blocks.iter().zip(resolved) {
        let origin = match block {
            Block::Ours { .. } => Origin::Ours,
            Block::Theirs { .. } => Origin::Theirs,
            Block::Both { .. } => Origin::Both,
            Block::Conflict { .. } => match sides.next()? {
                Side::Ours => Origin::Ours,
                Side::Theirs => Origin::Theirs,
            },
            _ => Origin::Shared,
        };
        if lines.is_empty() {
            continue;
        }
        runs.push(Run { first, lines, origin });
        first = first.saturating_add(lines.lines().count());
    }
    Some(runs)
}

/// Shows the merged file: the number of each line, and a background on the lines a side changed,
/// in the color of the badge that names the side.
///
/// A run is one row, so the number of widgets follows the differences, not the lines. No line
/// wraps, which keeps each number beside its line.
fn append_preview(container: &gtk::Box, runs: &[Run<'_>]) {
    let last = runs.last().map_or(1, |run| run.first.saturating_add(run.lines.lines().count()));
    let digits = i32::try_from(last.to_string().len()).unwrap_or(i32::MAX);
    for run in runs {
        let numbers: Vec<String> =
            (run.first..).zip(run.lines.lines()).map(|(number, _)| number.to_string()).collect();
        let row = gtk::Box::builder().spacing(12).css_classes(["merged-lines"]).build();
        let (style, source) = match run.origin {
            Origin::Shared => (None, None),
            Origin::Ours => (Some("success"), Some(tr!("gui-merge-from-you"))),
            Origin::Theirs => (Some("accent"), Some(tr!("gui-merge-from-package"))),
            Origin::Both => (Some("neutral"), Some(tr!("gui-merge-from-both"))),
        };
        if let Some(style) = style {
            row.add_css_class(style);
        }
        row.set_tooltip_text(source.as_deref());
        row.append(
            &gtk::Label::builder()
                .label(numbers.join("\n"))
                .xalign(1.0)
                .justify(gtk::Justification::Right)
                .width_chars(digits)
                .css_classes(["monospace", "dim-label"])
                .build(),
        );
        let lines = code(run.lines, None);
        lines.set_wrap(false);
        row.append(&lines);
        container.append(&row);
    }
}

/// A change the merge takes on its own: the lines before, and the lines after.
fn change_row(source: &str, style: &str, line: usize, before: &str, after: &str) -> gtk::Box {
    let row = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(8)
        .margin_top(10)
        .margin_bottom(10)
        .margin_start(14)
        .margin_end(14)
        .build();
    let header = gtk::Box::builder().spacing(10).build();
    header.append(&gtk::Label::builder().label(source).css_classes(["badge", style]).build());
    header.append(
        &gtk::Label::builder()
            .label(tr!("gui-merge-line", line = line))
            .css_classes(["heading"])
            .build(),
    );
    row.append(&header);
    let lines = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .css_classes(["card", "tile"])
        .build();
    if !before.is_empty() {
        lines.append(&code(before, Some("dim-label")));
    }
    if !after.is_empty() {
        lines.append(&code(after, Some("success")));
    }
    row.append(&lines);
    row
}

/// Lines of a file, in a monospace label, with no line end at the end.
fn code(lines: &str, style: Option<&str>) -> gtk::Label {
    let text = lines.strip_suffix('\n').unwrap_or(lines);
    let label = gtk::Label::builder()
        .label(if text.is_empty() { tr!("gui-merge-no-line") } else { printable_lines(text) })
        .xalign(0.0)
        .hexpand(true)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .selectable(true)
        .css_classes(["monospace"])
        .build();
    if text.is_empty() {
        label.add_css_class("dim-label");
    }
    if let Some(style) = style {
        label.add_css_class(style);
    }
    label
}

fn tile(value: &str, label: &str, style: &str) -> gtk::Box {
    let tile = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .css_classes(["card", "tile"])
        .build();
    tile.append(
        &gtk::Label::builder().label(value).xalign(0.0).css_classes(["title-2", style]).build(),
    );
    tile.append(
        &gtk::Label::builder()
            .label(label)
            .xalign(0.0)
            .wrap(true)
            .css_classes(["dim-label", "caption"])
            .build(),
    );
    tile
}

/// The title of the resolution `chosen` for `entry`, as its choice and the button of the bar
/// name it.
fn option_title(entry: &Entry, chosen: &str) -> String {
    match chosen {
        resolution::MERGE => tr!("gui-merge-option-merge"),
        resolution::OVERWRITE if entry.is_pacsave() => tr!("gui-merge-restore-pacsave"),
        resolution::OVERWRITE => tr!("gui-merge-take"),
        _ if entry.is_pacsave() => tr!("gui-merge-remove-pacsave"),
        _ if entry.verdict == verdict::TARGET_MISSING => tr!("gui-merge-remove-pending"),
        _ => tr!("gui-merge-keep"),
    }
}

/// What the resolution `chosen` does to the files of `entry`.
fn option_subtitle(entry: &Entry, comparison: &Comparison, chosen: &str) -> String {
    let file = printable(file_name(&entry.pacfile));
    match chosen {
        resolution::MERGE => match mergeable(comparison) {
            Some(merged) if merged.three_way => {
                let Tally { conflicts, theirs, ours, .. } = merged.tally();
                let changes = tr!("gui-merge-option-merge-changes", ours = ours, theirs = theirs);
                let conflicts = tr!("gui-merge-option-conflicts", count = conflicts);
                format!("{changes} {conflicts}")
            }
            _ => tr!("gui-merge-option-merge-differences"),
        },
        resolution::OVERWRITE if entry.is_pacsave() => tr!("gui-merge-option-restore"),
        resolution::OVERWRITE => tr!("gui-merge-option-take"),
        _ => tr!("gui-merge-option-remove", file = file),
    }
}

/// The resolutions `offers` allows, one row each to choose from, with the one
/// [`recommended`] marked. The check button of the merge, if offered, comes back too.
fn options(
    entry: &Entry,
    comparison: &Comparison,
    offers: Offers,
    chosen: Option<&'static str>,
    input: &relm4::Sender<MergeInput>,
) -> (gtk::Box, Option<gtk::CheckButton>) {
    let section = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(8).build();
    section.append(
        &gtk::Label::builder()
            .label(tr!("gui-merge-options"))
            .xalign(0.0)
            .css_classes(["heading"])
            .build(),
    );
    let list = boxed_list();
    let recommended = recommended(entry, comparison);
    let mut group: Option<gtk::CheckButton> = None;
    let mut merge_check = None;
    for (resolution, offered) in [
        (resolution::MERGE, offers.merge),
        (resolution::REMOVE, offers.remove),
        (resolution::OVERWRITE, offers.overwrite),
    ] {
        if !offered {
            continue;
        }
        let check = gtk::CheckButton::builder()
            .active(chosen == Some(resolution))
            .valign(gtk::Align::Center)
            .build();
        check.set_group(group.as_ref());
        group.get_or_insert_with(|| check.clone());
        let sender = input.clone();
        check.connect_toggled(move |check| {
            if check.is_active() {
                sender.emit(MergeInput::Pick(resolution));
            }
        });
        let row = adw::ActionRow::builder()
            .use_markup(false)
            .title(option_title(entry, resolution))
            .subtitle(option_subtitle(entry, comparison, resolution))
            .activatable_widget(&check)
            .build();
        row.add_prefix(&check);
        if recommended == Some(resolution) {
            row.add_suffix(
                &gtk::Label::builder()
                    .label(tr!("gui-merge-recommended"))
                    .valign(gtk::Align::Center)
                    .css_classes(["badge", "success"])
                    .build(),
            );
        }
        list.append(&row);
        if resolution == resolution::MERGE {
            merge_check = Some(check);
        }
    }
    section.append(&list);
    (section, merge_check)
}

/// `child` in a card, with the padding of a tile.
fn card(child: &impl IsA<gtk::Widget>) -> gtk::Box {
    let card = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .margin_top(8)
        .css_classes(["card", "tile"])
        .build();
    card.append(child);
    card
}

/// A sentence in small dim text.
fn note(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .wrap(true)
        .css_classes(["dim-label", "caption"])
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(kind: &str, verdict: &str) -> Entry {
        Entry {
            pacfile: format!("/etc/f.{kind}"),
            target: "/etc/f".to_owned(),
            kind: kind.to_owned(),
            package: "p".to_owned(),
            version: "1-1".to_owned(),
            verdict: verdict.to_owned(),
        }
    }

    /// The screen offers what the service accepts: nothing for an unreadable pair, removal for
    /// any other, and a merge only for a pair that differs, of a kind that has a current
    /// version.
    #[test]
    fn each_file_offers_the_resolutions_the_service_accepts() {
        let all = Offers { remove: true, overwrite: true, merge: true };
        let remove = Offers { remove: true, overwrite: false, merge: false };
        assert_eq!(offers(&entry("pacnew", verdict::DIFFERS)), all);
        assert_eq!(offers(&entry("pacsave", verdict::DIFFERS)), all);
        assert_eq!(offers(&entry("pacsave.2", verdict::DIFFERS)), remove);
        assert_eq!(offers(&entry("pacnew", verdict::PROTECTED)), remove);
        assert_eq!(offers(&entry("pacsave", verdict::PROTECTED)), remove);
        assert_eq!(offers(&entry("pacnew", verdict::IDENTICAL)), remove);
        assert_eq!(offers(&entry("pacnew", verdict::TARGET_MISSING)), remove);
        assert_eq!(offers(&entry("pacnew", verdict::UNREADABLE)), Offers::default());
    }

    /// Nothing is chosen for the user: no resolution, and no side of a conflict. A merge is
    /// applied only once each conflict has its side.
    #[test]
    fn a_merge_waits_for_a_side_for_each_conflict() {
        assert!(!can_apply(None, &[]));
        assert!(can_apply(Some(resolution::REMOVE), &[None]));
        assert!(can_apply(Some(resolution::OVERWRITE), &[None]));
        assert!(!can_apply(Some(resolution::MERGE), &[Some(Side::Ours), None]));
        assert!(can_apply(Some(resolution::MERGE), &[Some(Side::Ours), Some(Side::Theirs)]));
        assert!(can_apply(Some(resolution::MERGE), &[]));
        assert_eq!(sides(&[Some(Side::Theirs)]), Some(vec![Side::Theirs]));
        assert_eq!(sides(&[Some(Side::Theirs), None]), None);
    }

    /// A dismissed password dialog, or a service that is busy, ends a removal of several files:
    /// the next file would ask again. A file the service could not resolve does not.
    #[test]
    fn a_request_the_service_does_not_take_ends_the_resolutions() {
        let file = |name: &str| format!("/etc/{name}.pacnew");
        let refused = piko_dbus::encode_message(&piko_i18n::Message::new("txn-error-other"));
        let mut resolutions = Resolutions::default();
        assert!(resolutions.take(file("a"), Ok(WireMessage::new())).is_continue());
        assert!(resolutions.take(file("b"), Ok(refused)).is_continue());
        assert_eq!(resolutions.failures.len(), 1);
        assert!(resolutions.take(file("c"), Err(Failure::Dismissed)).is_break());
        assert_eq!(resolutions.tried, [file("a"), file("b")]);
        assert_eq!(resolutions.failures.len(), 1);

        let after = |failure| {
            let mut resolutions = Resolutions::default();
            assert!(resolutions.take(file("a"), Err(failure)).is_break());
            (resolutions.tried.len(), resolutions.failures.len())
        };
        assert_eq!(after(Failure::Dismissed), (0, 0));
        assert_eq!(after(Failure::Busy), (0, 1));
        assert_eq!(after(Failure::NotAuthorized), (0, 1));
        // The service can have resolved the file before it stopped.
        assert_eq!(after(Failure::Stopped), (1, 1));
    }

    #[test]
    fn the_file_shown_keeps_its_choices_while_the_service_lists_it_unchanged() {
        let other = Entry { pacfile: "/etc/a.pacnew".to_owned(), ..entry("pacnew", "") };
        let shown = entry("pacnew", verdict::DIFFERS);
        let pair = Pair { target: None, pacfile: None };
        let read = Comparison::Read { target_found: true, merged: None, pair };
        let entries = [other, shown.clone()];
        assert_eq!(kept(Some(&shown), Some(&read), &entries), Some(1));
        // The pair is still being read.
        assert_eq!(kept(Some(&shown), None, &entries), Some(1));
        let updated = Entry { version: "2-1".to_owned(), ..shown.clone() };
        assert_eq!(kept(Some(&updated), Some(&read), &entries), None);
        let failed = Comparison::Failed(String::new());
        assert_eq!(kept(Some(&shown), Some(&failed), &entries), None);
        assert_eq!(kept(None, None, &entries), None);
    }

    /// The preview numbers the lines of the merged file, not those of the installed one, and a
    /// conflict takes the color of the side chosen for it.
    #[test]
    fn the_preview_numbers_the_merged_lines_and_names_the_side_of_each() {
        let merged = merge_lines(
            Some("a\nb\nc\nd\ne\nf\ng\n"),
            "a\nc\nd\ne\nF\ng\n",
            "a\nb\nc\nD\nD\ne\nX\ng\n",
        );
        let run = |first, lines, origin| Run { first, lines, origin };
        assert_eq!(
            preview_runs(&merged, &[Side::Theirs]),
            Some(vec![
                run(1, "a\n", Origin::Shared),
                run(2, "c\n", Origin::Shared),
                run(3, "D\nD\n", Origin::Theirs),
                run(5, "e\n", Origin::Shared),
                run(6, "X\n", Origin::Theirs),
                run(7, "g\n", Origin::Shared),
            ])
        );
        assert_eq!(preview_runs(&merged, &[]), None);
    }

    /// The screen recommends removing an identical file, and the merge only when a base tells
    /// each change from a conflict.
    #[test]
    fn the_recommendation_follows_what_the_pair_allows() {
        let read = |base: Option<&str>| Comparison::Read {
            target_found: true,
            merged: Some(merge_lines(base, "a\nB\n", "a\nC\n")),
            pair: Pair { target: None, pacfile: None },
        };
        let differs = entry("pacnew", verdict::DIFFERS);
        assert_eq!(recommended(&differs, &read(Some("a\nb\n"))), Some(resolution::MERGE));
        assert_eq!(recommended(&differs, &read(None)), None);
        let pair = Pair { target: None, pacfile: None };
        let binary = Comparison::Read { target_found: true, merged: None, pair };
        assert_eq!(recommended(&differs, &binary), None);
        assert!(!offered(&differs, &binary).merge);
        let protected = entry("pacnew", verdict::PROTECTED);
        assert_eq!(recommended(&protected, &read(Some("a\nb\n"))), None);
        let identical = entry("pacnew", verdict::IDENTICAL);
        assert_eq!(recommended(&identical, &read(None)), Some(resolution::REMOVE));
    }
}
