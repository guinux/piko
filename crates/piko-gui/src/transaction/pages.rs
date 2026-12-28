//! The pages of the transaction dialog, and the dialogs it presents: the plan to review, the progress of the
//! commit or of a refresh, the end, a question of the service, and the lock.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use piko_db::printable;
use relm4::adw::prelude::*;
use relm4::{Sender, adw, gtk};

use crate::accessible;
use crate::details::{Satisfied, optionals};
use crate::i18n::{self, tr};
use crate::system::System;
use crate::transaction::client::{
    Conflict, Failure, Planned, Progress, Question, Request, Scriptlet,
};
use crate::transaction::plan::{Change, Line, Reason, Summary};
use crate::transaction::progress::{Stage, State, Tracker};
use crate::transaction::{Restart, TransactionInput, ask as ask_for};
use crate::widgets::{boxed_list, clear};

/// The widest the content of a page grows, in pixels.
const CONTENT_WIDTH: i32 = 880;

/// How many packages a group of the plan lists before its "show the others" row.
const VISIBLE_ROWS: usize = 8;

/// How many paths of a refusal the end page lists before its "show the others" row.
const VISIBLE_CONFLICTS: usize = 3;

/// The names of the pages in the stack.
mod page {
    /// The service is asked, or plans.
    pub(super) const WAITING: &str = "waiting";
    /// The plan to review.
    pub(super) const PLAN: &str = "plan";
    /// The commit runs.
    pub(super) const PROGRESS: &str = "progress";
    /// The databases are refreshed.
    pub(super) const REFRESH: &str = "refresh";
    /// The end of the transaction.
    pub(super) const END: &str = "end";
}

/// The row of one stage of the commit.
#[derive(Debug)]
struct StageRow {
    stage: Stage,
    /// The row, whose subtitle says where the stage is.
    row: adw::ActionRow,
    /// The icon of a stage that is not running.
    icon: gtk::Image,
    /// The spinner of the stage that runs.
    spinner: adw::Spinner,
}

/// The rows of the end page that restart the services.
#[derive(Debug)]
struct ServicesRow {
    /// The row, whose title and subtitle say where the restart is.
    row: adw::ActionRow,
    icon: gtk::Image,
    button: gtk::Button,
    /// The spinner that takes the place of the button while the services restart.
    spinner: adw::Spinner,
    /// The name of the service when there is one, which the row then shows. Empty for several: each
    /// has a row of its own.
    name: String,
    /// The rows that choose among several services.
    choices: Vec<adw::ActionRow>,
}

/// The row of one database of a refresh.
#[derive(Debug)]
struct DatabaseRow {
    /// The name of the repository.
    name: String,
    /// What happens to it.
    state: gtk::Label,
    /// Shown while it is downloaded.
    spinner: adw::Spinner,
}

/// How a transaction ended, with what the end page shows of it.
#[derive(Debug)]
pub(crate) struct Outcome<'a> {
    /// One of `piko_dbus::outcome`.
    pub(crate) outcome: &'a str,
    pub(crate) request: &'a Request,
    pub(crate) summary: &'a Summary,
    /// The plan, if the service sent one.
    pub(crate) planned: Option<&'a Planned>,
    pub(crate) hooks: u64,
    pub(crate) notices: &'a [(String, String)],
    pub(crate) refreshed: &'a [(String, String)],
    pub(crate) failed_scriptlets: &'a [(String, String, Vec<String>)],
    pub(crate) duration: Option<Duration>,
    pub(crate) conflicts: (&'a [Conflict], u64),
    /// Whether the request can be tried again with a pattern for each of those paths.
    pub(crate) overwrite: bool,
    /// Whether the removal can be planned again with the packages that need a target.
    pub(crate) cascade: bool,
    /// Whether the request can be tried again although packages lose a library they need.
    pub(crate) broken_links: bool,
    pub(crate) left: &'a [String],
    pub(crate) restart: &'a [String],
    pub(crate) stale: &'a [String],
}

/// What the end page says of a transaction, in the words a notification uses.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Ending {
    /// The title of the end page.
    pub(crate) heading: String,
    /// The sentence under it, or what replaces it in a notification: the reason of a refusal, and
    /// a pointer to the history when that sentence speaks of the messages of the end page. It can
    /// be empty.
    pub(crate) body: String,
    /// Whether the transaction did what the user asked.
    pub(crate) succeeded: bool,
}

#[derive(Debug)]
pub(crate) struct Pages {
    /// The pages under their header bar.
    view: adw::ToolbarView,
    /// The header bar, whose close button shows while the dialog can close.
    header: adw::HeaderBar,
    /// The pages, one visible at a time.
    stack: gtk::Stack,
    /// The page shown while the service is asked.
    waiting: adw::StatusPage,
    /// The cancel button of that page.
    waiting_cancel: gtk::Button,
    /// The content of the plan page, built for each plan.
    plan: gtk::Box,
    /// The button that runs the plan.
    apply: gtk::Button,
    /// What the commit does now.
    progress_title: gtk::Label,
    /// The numbers of what it does.
    progress_detail: gtk::Label,
    /// The share of the stage that runs.
    bar: gtk::ProgressBar,
    /// The row of the plan, done before the commit.
    resolved: adw::ActionRow,
    stages: Vec<StageRow>,
    log: gtk::TextBuffer,
    /// The cancel button of the commit.
    progress_cancel: gtk::Button,
    /// Why the commit can no longer be cancelled.
    cancel_note: gtk::Label,
    /// The buttons that hide the window while the transaction runs on its own: on the
    /// progress page, and on the refresh page.
    background: [gtk::Button; 2],
    databases: gtk::ListBox,
    database_rows: RefCell<Vec<DatabaseRow>>,
    /// The content of the end page, built for each end.
    end: gtk::Box,
    /// Where the end page lists the optional dependencies of what it installed.
    optional_box: RefCell<Option<gtk::Box>>,
    /// The row that restarts the services, when the end page has one.
    services_row: RefCell<Option<ServicesRow>>,
    /// What the service said about the transaction, as the report button copies it.
    report: RefCell<String>,
    input: Sender<TransactionInput>,
}

impl Pages {
    /// The pages, on the waiting one. Each button sends its input to `input`.
    pub(crate) fn new(input: &Sender<TransactionInput>) -> Self {
        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .vexpand(true)
            .build();

        let waiting_cancel = pill(&tr!("gui-transaction-cancel"), &[]);
        let sent = input.clone();
        waiting_cancel.connect_clicked(move |_| sent.emit(TransactionInput::Cancel));
        let waiting = adw::StatusPage::builder().child(&waiting_cancel).build();
        waiting.set_paintable(Some(&adw::SpinnerPaintable::new(Some(&waiting))));
        stack.add_named(&waiting, Some(page::WAITING));

        let (plan_page, plan, apply) = plan_page(input);
        stack.add_named(&plan_page, Some(page::PLAN));

        let progress_title =
            gtk::Label::builder().xalign(0.0).wrap(true).css_classes(["title-2"]).build();
        let progress_detail =
            gtk::Label::builder().xalign(0.0).css_classes(["dim-label", "numeric"]).build();
        let progress_bar = gtk::ProgressBar::new();
        let steps = boxed_list();
        let resolved =
            adw::ActionRow::builder().use_markup(false).title(tr!("gui-stage-resolve")).build();
        resolved.add_prefix(&state_icon(State::Done));
        steps.append(&resolved);
        let mut stages = Vec::with_capacity(Stage::ALL.len());
        for stage in Stage::ALL {
            let row = adw::ActionRow::builder().use_markup(false).title(stage_title(stage)).build();
            let icon = state_icon(State::Pending);
            let spinner = adw::Spinner::builder().visible(false).build();
            row.add_prefix(&icon);
            row.add_prefix(&spinner);
            steps.append(&row);
            stages.push(StageRow { stage, row, icon, spinner });
        }
        let log = gtk::TextBuffer::new(None);
        let expander = log_expander(&log);
        let progress_cancel = gtk::Button::builder().label(tr!("gui-transaction-cancel")).build();
        let sent = input.clone();
        progress_cancel.connect_clicked(move |_| sent.emit(TransactionInput::Cancel));
        let cancel_note = gtk::Label::builder()
            .label(tr!("gui-progress-no-cancel"))
            .xalign(0.0)
            .wrap(true)
            .hexpand(true)
            .visible(false)
            .css_classes(["dim-label", "caption"])
            .build();
        let progress_background = background_button(input);
        let cancel_row = gtk::Box::builder().spacing(12).build();
        cancel_row.append(&progress_cancel);
        cancel_row.append(&progress_background);
        cancel_row.append(&cancel_note);
        let heading =
            gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(4).build();
        heading.append(&progress_title);
        heading.append(&progress_detail);
        let progress = column();
        progress.append(&heading);
        progress.append(&progress_bar);
        let steps_section = section(&tr!("gui-progress-steps"), None);
        steps_section.append(&steps);
        progress.append(&steps_section);
        progress.append(&expander);
        progress.append(&cancel_row);
        stack.add_named(&scrolled(&progress), Some(page::PROGRESS));

        let (refresh, databases, refresh_background) = refresh_page(input);
        stack.add_named(&scrolled(&refresh), Some(page::REFRESH));

        let end = column();
        stack.add_named(&scrolled(&end), Some(page::END));
        stack.set_visible_child_name(page::WAITING);

        let header = adw::HeaderBar::new();
        let view = adw::ToolbarView::builder().content(&stack).build();
        view.add_top_bar(&header);

        Self {
            view,
            header,
            stack,
            waiting,
            waiting_cancel,
            plan,
            apply,
            progress_title,
            progress_detail,
            bar: progress_bar,
            resolved,
            stages,
            log,
            progress_cancel,
            cancel_note,
            background: [progress_background, refresh_background],
            databases,
            database_rows: RefCell::new(Vec::new()),
            end,
            optional_box: RefCell::new(None),
            services_row: RefCell::new(None),
            report: RefCell::new(String::new()),
            input: input.clone(),
        }
    }

    /// The pages under their header bar, to put in the dialog.
    pub(crate) const fn widget(&self) -> &adw::ToolbarView {
        &self.view
    }

    /// Forgets the end page, once the dialog closes.
    pub(crate) fn idle(&self) {
        self.optional_box.replace(None);
    }

    /// Shows the close button of the header bar while the transaction waits for the user, and
    /// the buttons that hide the window while it runs on its own.
    pub(crate) fn set_unattended(&self, unattended: bool) {
        self.header.set_show_end_title_buttons(!unattended);
        for button in &self.background {
            button.set_visible(unattended);
        }
    }

    /// Shows the page `name`, and keeps the focus in the dialog.
    fn show(&self, name: &str) {
        self.stack.set_visible_child_name(name);
        self.keep_focus();
    }

    /// Gives the focus to the first widget of the dialog when no widget of it has the focus.
    /// A page that hides the focused widget leaves the window with no focus, and Escape then
    /// never reaches the dialog.
    pub(crate) fn keep_focus(&self) {
        let Some(root) = self.view.root() else { return };
        if !root.focus().is_some_and(|focus| focus.is_ancestor(&self.view)) {
            self.view.child_focus(gtk::DirectionType::TabForward);
        }
    }

    /// Shows a spinner under `title`, while the service is asked. `cancellable` when the user
    /// may still stop it.
    pub(crate) fn waiting(&self, title: &str, cancellable: bool) {
        self.waiting.set_title(title);
        self.waiting.set_description(Some(&tr!("gui-transaction-authorizing")));
        self.waiting_cancel.set_visible(cancellable);
        self.show(page::WAITING);
    }

    /// Shows a spinner under `title`, while the service cancels a transaction. It asks for no
    /// authorization, and nothing can stop it.
    pub(crate) fn cancelling(&self, title: &str) {
        self.waiting(title, false);
        self.waiting.set_description(None);
    }

    /// Says that the service plans the transaction.
    pub(crate) fn planning(&self) {
        self.waiting.set_description(Some(&tr!("gui-transaction-planning")));
    }

    /// Says how far the copy of the package files is, before the plan.
    pub(crate) fn copying(&self, progress: &Progress) {
        let description = tr!(
            "gui-transaction-copying",
            done = i18n::size(progress.done),
            total = i18n::size(progress.total)
        );
        self.waiting.set_description(Some(&description));
    }

    /// Shows `planned`, in the groups of `summary`, with the warnings of `notices`.
    /// `differs` says that the plan of an update shows because it is not the list of updates the
    /// user saw. `recursive` is the state of the switch that plans a removal again
    /// with the dependencies nothing else needs, and `None` shows no switch.
    pub(crate) fn plan(
        &self,
        request: &Request,
        planned: &Planned,
        summary: &Summary,
        notices: &[(String, String)],
        differs: bool,
        recursive: Option<bool>,
    ) {
        clear(&self.plan);
        let counts = (
            summary.install.len(),
            summary.upgrade.len(),
            summary.reinstall.len(),
            summary.remove.len(),
            summary.downgrade.len(),
        );
        self.plan.append(&heading_box(
            &title(request),
            &tr!(
                "gui-plan-summary",
                install = counts.0,
                upgrade = counts.1,
                downgrade = counts.4,
                reinstall = counts.2,
                remove = counts.3
            ),
        ));
        if differs {
            self.plan.append(&information(&tr!("gui-plan-upgrade-review")));
        }
        if matches!(request, Request::Undo) {
            self.plan.append(&information(&tr!("gui-plan-undo-scope")));
        }

        let tiles = adw::WrapBox::builder().child_spacing(12).line_spacing(12).build();
        for (count, label) in [
            (counts.0, tr!("gui-plan-tile-install")),
            (counts.1, tr!("gui-plan-tile-upgrade")),
            (counts.4, tr!("gui-plan-tile-downgrade")),
            (counts.2, tr!("gui-plan-tile-reinstall")),
            (counts.3, tr!("gui-plan-tile-remove")),
        ] {
            if count > 0 {
                tiles.append(&tile(&label, &count.to_string()));
            }
        }
        if planned.download > 0 {
            tiles.append(&tile(&tr!("gui-plan-tile-download"), &i18n::size(planned.download)));
        }
        if let Some(change) = summary.disk {
            tiles.append(&tile(&tr!("gui-plan-tile-disk"), &disk(change)));
        }
        self.plan.append(&tiles);

        if let Some(active) = recursive {
            let list = boxed_list();
            let row = adw::SwitchRow::builder()
                .use_markup(false)
                .title(tr!("gui-plan-recursive"))
                .active(active)
                .build();
            // Connected after the state is set, so only the user's change plans again.
            let input = self.input.clone();
            row.connect_active_notify(move |row| {
                input.emit(TransactionInput::Recursive(row.is_active()));
            });
            list.append(&row);
            self.plan.append(&list);
        }

        let warnings = rows_of(notices, piko_dbus::level::WARNING, "dialog-warning-symbolic");
        if let Some(list) = warnings {
            let warnings = section(&tr!("gui-plan-warnings"), None);
            warnings.append(&list);
            self.plan.append(&warnings);
        }
        let notes = rows_of(notices, piko_dbus::level::NOTE, "dialog-information-symbolic");
        if let Some(list) = notes {
            let notes = section(&tr!("gui-plan-notes"), None);
            notes.append(&list);
            self.plan.append(&notes);
        }
        if !planned.held.is_empty() {
            let list = boxed_list();
            let row = adw::ActionRow::builder()
                .use_markup(false)
                .title(tr!("gui-plan-held-title", count = planned.held.len()))
                .subtitle(
                    planned.held.iter().map(|name| printable(name)).collect::<Vec<_>>().join(", "),
                )
                .css_classes(["warning"])
                .build();
            row.add_prefix(&accessible::icon("dialog-warning-symbolic"));
            list.append(&row);
            self.plan.append(&list);
        }

        for (heading, lines) in [
            (tr!("gui-plan-install"), &summary.install),
            (tr!("gui-plan-upgrade"), &summary.upgrade),
            (tr!("gui-plan-downgrade"), &summary.downgrade),
            (tr!("gui-plan-reinstall"), &summary.reinstall),
            (tr!("gui-plan-remove"), &summary.remove),
        ] {
            if !lines.is_empty() {
                self.plan.append(&group(&heading, lines));
            }
        }

        let (label, style) = match request {
            Request::Remove(_) => (tr!("gui-plan-remove-apply"), "destructive-action"),
            Request::Upgrade { .. } => (tr!("gui-plan-upgrade-apply"), "suggested-action"),
            Request::Undo => (undo_label(summary), "suggested-action"),
            _ => (tr!("gui-plan-install-apply"), "suggested-action"),
        };
        self.apply.set_label(&label);
        self.apply.set_css_classes(&["pill", style]);
        self.show(page::PLAN);
    }

    /// Shows the commit of `planned`, at its start.
    pub(crate) fn progress(
        &self,
        title: &str,
        summary: &Summary,
        tracker: &Tracker,
        planned: Option<&Planned>,
    ) {
        self.log(title);
        let steps = planned.map_or(0, |plan| plan.steps.len());
        self.resolved.set_subtitle(&tr!("gui-stage-resolve-detail", count = steps));
        self.progress_cancel.set_sensitive(true);
        self.cancel_note.set_visible(false);
        self.update_progress(summary, tracker, planned, None);
        self.show(page::PROGRESS);
    }

    /// Shows where the commit is. `before` is the stage that ran before the last signal.
    pub(crate) fn update_progress(
        &self,
        summary: &Summary,
        tracker: &Tracker,
        planned: Option<&Planned>,
        before: Option<Stage>,
    ) {
        let current = tracker.current();
        let heading = match current {
            Some(Stage::Commit) if tracker.syncing > 0 => {
                tr!("gui-progress-syncing", count = tracker.syncing)
            }
            Some(Stage::Commit) => step_title(summary, &tracker.subject),
            Some(stage) => progress_title(stage),
            None => tr!("gui-progress-starting"),
        };
        self.progress_title.set_label(&heading);
        if current == Some(Stage::Commit) || (current.is_some() && current != before) {
            self.log(&heading);
        }
        self.progress_detail.set_label(&progress_detail(tracker));
        match tracker.percent().and_then(|percent| u32::try_from(percent).ok()) {
            Some(percent) => self.bar.set_fraction(f64::from(percent) / 100.0),
            None if current.is_some() => self.bar.pulse(),
            None => self.bar.set_fraction(0.0),
        }
        let download = planned.map_or(0, |plan| plan.download);
        for each in &self.stages {
            let state = tracker.state(each.stage);
            each.icon.set_visible(state != State::Running);
            each.spinner.set_visible(state == State::Running);
            set_state_icon(&each.icon, state);
            each.row.set_subtitle(&stage_detail(each.stage, state, tracker, download));
        }
        // Once the commit writes to the disk, a stop leaves the system part way.
        let writing = current.is_some_and(|stage| stage >= Stage::Commit);
        self.progress_cancel.set_sensitive(!writing);
        self.cancel_note.set_visible(writing);
    }

    /// Empties the log, for a new request.
    pub(crate) fn clear_log(&self) {
        self.log.set_text("");
    }

    /// Adds a line to the log, with the time of the day.
    pub(crate) fn log(&self, text: &str) {
        let time = gtk::glib::DateTime::now_local()
            .and_then(|now| now.format("%H:%M:%S"))
            .map(|time| time.to_string())
            .unwrap_or_default();
        let mut end = self.log.end_iter();
        self.log.insert(&mut end, &format!("{time}  {text}\n"));
    }

    /// Adds one line a scriptlet or a hook printed to the log, under the line that names it.
    pub(crate) fn log_output(&self, line: &str) {
        let mut end = self.log.end_iter();
        self.log.insert(&mut end, &format!("          | {}\n", printable(line)));
    }

    /// Adds the heading of the output of a scriptlet to the log.
    pub(crate) fn log_scriptlet(&self, package: &str, kind: &str) {
        self.log(&tr!("gui-log-scriptlet", package = printable(package), kind = printable(kind)));
    }

    pub(crate) fn log_scriptlet_failed(&self, scriptlet: &Scriptlet) {
        self.log(&tr!(
            "gui-log-scriptlet-failed",
            package = printable(&scriptlet.package),
            kind = printable(&scriptlet.kind)
        ));
    }

    /// Adds the heading of a hook to the log: its position in its phase and its description.
    pub(crate) fn log_hook(&self, progress: &Progress) {
        self.log(&tr!(
            "gui-log-hook",
            index = progress.done.saturating_add(1),
            total = progress.total,
            hook = printable(&progress.subject)
        ));
    }

    /// Shows a refresh of the databases of `system`, at its start.
    pub(crate) fn refresh(&self, system: Option<&System>) {
        self.databases.remove_all();
        self.database_rows.borrow_mut().clear();
        for repository in system.map(|system| system.repositories.as_slice()).unwrap_or_default() {
            self.database_row(&repository.name);
        }
        self.show(page::REFRESH);
    }

    /// Adds the row of the repository `name`.
    fn database_row(&self, name: &str) {
        let state = gtk::Label::builder()
            .label(tr!("gui-refresh-waiting"))
            .css_classes(["dim-label"])
            .wrap(true)
            .justify(gtk::Justification::Right)
            .build();
        let spinner = adw::Spinner::builder().visible(false).build();
        let row = adw::ActionRow::builder().use_markup(false).title(printable(name)).build();
        row.add_suffix(&state);
        row.add_suffix(&spinner);
        self.databases.append(&row);
        self.database_rows.borrow_mut().push(DatabaseRow { name: name.to_owned(), state, spinner });
    }

    /// Runs `change` on the row of the database `file`, which it adds if it has none.
    fn with_database(&self, file: &str, change: impl Fn(&DatabaseRow)) {
        let name = repository_of(file);
        if !self.database_rows.borrow().iter().any(|row| row.name == name) {
            self.database_row(name);
        }
        if let Some(row) = self.database_rows.borrow().iter().find(|row| row.name == name) {
            change(row);
        }
    }

    /// Shows a download of a refresh.
    pub(crate) fn refresh_progress(&self, progress: &Progress) {
        if progress.phase != piko_dbus::phase::DOWNLOAD || progress.subject.is_empty() {
            return;
        }
        let downloading = progress.done == 0;
        let text = if downloading && progress.total > 0 {
            tr!("gui-refresh-downloading-size", size = i18n::size(progress.total))
        } else if downloading {
            tr!("gui-refresh-downloading")
        } else {
            tr!("gui-refresh-checking")
        };
        self.with_database(&progress.subject, |row| {
            row.state.set_label(&text);
            row.state.set_css_classes(&["accent"]);
            row.spinner.set_visible(true);
        });
    }

    /// Shows what a database of a refresh became.
    pub(crate) fn refreshed(&self, file: &str, result: &str) {
        let (text, style) = refreshed_text(result);
        self.with_database(file, |row| {
            row.state.set_label(&text);
            row.state.set_css_classes(&[style]);
            row.spinner.set_visible(false);
        });
    }

    /// Shows the end of a transaction, and returns what it says.
    pub(crate) fn end(&self, outcome: &Outcome<'_>) -> Ending {
        clear(&self.end);
        self.optional_box.replace(None);
        self.report.replace(report(outcome.notices));
        let refresh = matches!(outcome.request, Request::Refresh { .. });
        let (icon, style, heading, detail, succeeded) = headline(outcome);
        self.end.append(&hero(icon, style, &heading, &detail));
        if !outcome.restart.is_empty() {
            self.end.append(&restart(outcome.restart));
        }
        self.services_row.replace(None);
        if !outcome.stale.is_empty() {
            self.end.append(&self.services(outcome.stale));
        }
        if !outcome.conflicts.0.is_empty() {
            self.end.append(&conflicts(outcome.conflicts.0, outcome.conflicts.1));
        }

        if let Some(facts) = facts(outcome) {
            self.end.append(&facts);
        }
        if !outcome.left.is_empty() {
            self.end.append(&self.left(outcome.left));
        }
        if !outcome.refreshed.is_empty() {
            self.end.append(&databases(outcome.refreshed));
        }
        for section in notice_sections(outcome.notices, &self.offers(outcome)) {
            self.end.append(&section);
        }
        if !outcome.failed_scriptlets.is_empty() {
            self.end.append(&scriptlets(outcome.failed_scriptlets));
        }
        if outcome.outcome == piko_dbus::outcome::COMMITTED
            && matches!(outcome.request, Request::Install(_))
        {
            let optional =
                gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(24).build();
            self.end.append(&optional);
            self.optional_box.replace(Some(optional));
        }

        self.append_log();
        let history = outcome.outcome == piko_dbus::outcome::COMMITTED && !refresh;
        let retry = outcome.outcome == piko_dbus::outcome::DECLINED;
        self.end.append(&self.end_buttons(succeeded, history, retry));
        self.show(page::END);
        let body = notification_body(outcome.outcome, detail, outcome.notices);
        Ending { body, heading, succeeded }
    }

    /// Adds the log to the end page, so the output of the scriptlets can be read there.
    fn append_log(&self) {
        if self.log.char_count() > 0 {
            self.end.append(&log_expander(&self.log));
        }
    }

    /// The buttons of the end page: to close it, and to show the history when `history` says so
    /// and the transaction succeeded. When it did not, to copy the report if there is one, and to
    /// ask for the same request when `retry` says so.
    fn end_buttons(&self, succeeded: bool, history: bool, retry: bool) -> gtk::Box {
        let buttons = gtk::Box::builder().spacing(12).build();
        if succeeded {
            let done = pill(&tr!("gui-end-done"), &["suggested-action"]);
            let sent = self.input.clone();
            done.connect_clicked(move |_| sent.emit(TransactionInput::Close));
            buttons.append(&done);
            if history {
                let history = gtk::Button::builder()
                    .label(tr!("gui-end-history"))
                    .css_classes(["flat"])
                    .build();
                let sent = self.input.clone();
                history.connect_clicked(move |_| sent.emit(TransactionInput::History));
                buttons.append(&history);
            }
        } else {
            if retry {
                let retry = pill(&tr!("gui-failed-retry"), &["suggested-action"]);
                let sent = self.input.clone();
                retry.connect_clicked(move |_| sent.emit(TransactionInput::Retry));
                buttons.append(&retry);
            }
            let close = pill(&tr!("gui-end-close"), &[]);
            let sent = self.input.clone();
            close.connect_clicked(move |_| sent.emit(TransactionInput::Close));
            buttons.append(&close);
            if !self.report.borrow().is_empty() {
                let copy =
                    gtk::Button::builder().label(tr!("gui-end-copy")).css_classes(["flat"]).build();
                let sent = self.input.clone();
                copy.connect_clicked(move |_| sent.emit(TransactionInput::CopyReport));
                buttons.append(&copy);
            }
        }
        buttons
    }

    /// The services that still run a file the commit replaced, with the button that restarts them.
    /// Several services have a check box each. All are checked, because nothing restarts before the
    /// user presses the button.
    fn services(&self, services: &[String]) -> gtk::ListBox {
        let name = match services {
            [service] => printable(service).to_string(),
            _ => String::new(),
        };
        let row = adw::ActionRow::builder()
            .use_markup(false)
            .title(tr!("gui-services-stale", count = services.len()))
            .subtitle(&name)
            .build();
        let icon = accessible::icon("view-refresh-symbolic");
        row.add_prefix(&icon);
        let button = gtk::Button::builder()
            .label(tr!("gui-services-restart"))
            .valign(gtk::Align::Center)
            .css_classes(["pill"])
            .build();
        let spinner = adw::Spinner::builder().visible(false).build();
        row.add_suffix(&spinner);
        row.add_suffix(&button);
        let list = boxed_list();
        list.append(&row);
        let chosen = Rc::new(RefCell::new(vec![true; services.len()]));
        let mut choices = Vec::new();
        if services.len() > 1 {
            for (index, service) in services.iter().enumerate() {
                let (choice, check) = check_row(service, true);
                let (chosen, button) = (Rc::clone(&chosen), button.downgrade());
                check.connect_toggled(move |check| {
                    let mut chosen = chosen.borrow_mut();
                    if let Some(chosen) = chosen.get_mut(index) {
                        *chosen = check.is_active();
                    }
                    if let Some(button) = button.upgrade() {
                        button.set_sensitive(chosen.contains(&true));
                    }
                });
                list.append(&choice);
                choices.push(choice);
            }
        }
        let (input, services) = (self.input.clone(), services.to_vec());
        button.connect_clicked(move |_| {
            let chosen = chosen.borrow();
            let chosen = services.iter().zip(chosen.iter()).filter(|(_, chosen)| **chosen);
            let chosen = chosen.map(|(service, _)| service.clone()).collect();
            input.emit(TransactionInput::RestartServices(chosen));
        });
        self.services_row.replace(Some(ServicesRow { row, icon, button, spinner, name, choices }));
        list
    }

    /// Shows where the restart of the services is, on the end page that offered it.
    pub(crate) fn restarting(&self, state: &Restart) {
        let shown = self.services_row.borrow();
        let Some(ServicesRow { row, icon, button, spinner, name, choices }) = shown.as_ref() else {
            return;
        };
        let asks = matches!(state, Restart::Refused(_));
        spinner.set_visible(*state == Restart::Running);
        button.set_visible(asks);
        // The boxes go on showing which services the restart was for.
        for choice in choices {
            choice.set_sensitive(asks);
        }
        match state {
            Restart::Running => {
                row.set_title(&tr!("gui-services-restarting"));
                row.set_subtitle(name);
            }
            Restart::Done => {
                icon.set_icon_name(Some("object-select-symbolic"));
                row.set_title(&tr!("gui-services-restarted"));
            }
            Restart::Failed(reason) => {
                icon.set_icon_name(Some("dialog-warning-symbolic"));
                row.set_title(&tr!("gui-services-failed"));
                row.set_subtitle(reason);
            }
            Restart::Refused(reason) => {
                row.set_title(&tr!("gui-services-not-restarted"));
                let lines = [reason.as_deref().unwrap_or_default(), name];
                row.set_subtitle(lines.join("\n").trim());
            }
        }
    }

    /// The configuration files the commit left to examine, each with a button that shows it on
    /// the `.pacnew` screen.
    fn left(&self, paths: &[String]) -> gtk::Box {
        let left = section(&tr!("gui-end-pending", count = paths.len()), None);
        let list = boxed_list();
        for path in paths {
            // A commit leaves a `.pacsave` when it removes the package of a file the user
            // changed, and a `.pacnew` otherwise.
            let subtitle = if path.ends_with(".pacsave") {
                tr!("gui-end-pending-pacsave")
            } else {
                tr!("gui-end-pending-pacnew")
            };
            let row = adw::ActionRow::builder()
                .use_markup(false)
                .title(printable(path))
                .subtitle(subtitle)
                .build();
            let button = gtk::Button::builder()
                .label(tr!("gui-end-pending-show"))
                .valign(gtk::Align::Center)
                .css_classes(["pill"])
                .build();
            let input = self.input.clone();
            let path = path.clone();
            button
                .connect_clicked(move |_| input.emit(TransactionInput::ShowPending(path.clone())));
            row.add_suffix(&button);
            list.append(&row);
        }
        left.append(&list);
        left
    }

    /// What the user can do about the refusal of `outcome` with one click: a row for each option
    /// that can make the same request succeed.
    fn offers(&self, outcome: &Outcome<'_>) -> Vec<adw::ActionRow> {
        let mut offers = Vec::new();
        if outcome.overwrite {
            let total = outcome.conflicts.1;
            let input = self.input.clone();
            offers.push(offer(
                &tr!("gui-conflicts-overwrite"),
                &tr!("gui-conflicts-overwrite-detail", count = total),
                &tr!("gui-conflicts-overwrite-button"),
                &["pill", "destructive-action"],
                move |button| confirm_overwrite(button, total, &input),
            ));
        }
        // The plan shows the packages for review, so the offer asks for no confirmation of its own.
        if outcome.cascade {
            let input = self.input.clone();
            offers.push(offer(
                &tr!("gui-cascade"),
                &tr!("gui-cascade-detail"),
                &tr!("gui-cascade-button"),
                &["pill"],
                move |_| input.emit(TransactionInput::Cascade),
            ));
        }
        if outcome.broken_links {
            let input = self.input.clone();
            offers.push(offer(
                &tr!("gui-broken-links"),
                &tr!("gui-broken-links-detail"),
                &tr!("gui-broken-links-button"),
                &["pill", "destructive-action"],
                move |_| input.emit(TransactionInput::BreakLinks),
            ));
        }
        offers
    }

    /// Shows why the service could not be asked, or that it stopped. `notices`, `refreshed` and
    /// `failed_scriptlets` are what it said before that, as in [`Outcome`].
    pub(crate) fn failed(
        &self,
        failure: &Failure,
        notices: &[(String, String)],
        refreshed: &[(String, String)],
        failed_scriptlets: &[(String, String, Vec<String>)],
    ) -> Ending {
        clear(&self.end);
        self.optional_box.replace(None);
        let (heading, detail) = match failure {
            Failure::NotAuthorized => {
                (tr!("gui-failed-not-authorized"), tr!("gui-failed-nothing-changed"))
            }
            Failure::Dismissed => (tr!("gui-failed-dismissed"), tr!("gui-failed-nothing-changed")),
            Failure::Busy => (tr!("gui-locked-title"), tr!("gui-locked-busy")),
            Failure::Stopping => (tr!("gui-failed-stopping"), tr!("gui-failed-stopping-detail")),
            Failure::Unavailable(reason) => (tr!("gui-failed-unavailable"), printable(reason)),
            Failure::Stopped => (tr!("gui-failed-stopped"), tr!("gui-failed-stopped-detail")),
            Failure::File(path, reason) => (
                tr!("gui-failed-file", path = printable(&path.display().to_string())),
                printable(reason),
            ),
            Failure::Other(reason) => (tr!("gui-failed-other"), printable(reason)),
        };
        self.report.replace(format!("{heading}\n{detail}\n{}", report(notices)));
        self.services_row.replace(None);
        self.end.append(&hero("dialog-error-symbolic", "error", &heading, &detail));
        if !refreshed.is_empty() {
            self.end.append(&databases(refreshed));
        }
        for section in notice_sections(notices, &[]) {
            self.end.append(&section);
        }
        if !failed_scriptlets.is_empty() {
            self.end.append(&scriptlets(failed_scriptlets));
        }
        self.append_log();
        self.end.append(&self.end_buttons(false, false, true));
        self.show(page::END);
        Ending { heading, body: detail, succeeded: false }
    }

    /// Lists, on the end page, the optional dependencies of `targets` that nothing installed
    /// satisfies.
    pub(crate) fn optional(&self, system: &System, targets: &[String]) {
        let Some(container) = self.optional_box.borrow().clone() else { return };
        for target in targets {
            let Some(package) = system.local.get_str(target) else { continue };
            let Ok(desc) = package.desc() else { continue };
            let Ok(optional) = desc.optional_depends() else { continue };
            let missing: Vec<_> = optionals(system, optional)
                .into_iter()
                .filter(|each| each.satisfied == Satisfied::No)
                .collect();
            if missing.is_empty() {
                continue;
            }
            let list = boxed_list();
            for each in missing {
                let row = adw::ActionRow::builder()
                    .use_markup(false)
                    .title(each.name.clone())
                    .subtitle(each.reason.clone())
                    .build();
                let install = gtk::Button::builder()
                    .label(tr!("gui-details-install"))
                    .valign(gtk::Align::Center)
                    .build();
                // A dependency `pacman.conf` holds back installs nothing, and the button says
                // why.
                if let Some(held) = &each.held {
                    install.set_sensitive(false);
                    install.set_tooltip_text(Some(held));
                }
                let name = each.target;
                install.connect_clicked(move |_| ask_for(Request::Install(vec![name.clone()])));
                row.add_suffix(&install);
                list.append(&row);
            }
            let section = section(&tr!("gui-end-optional", name = printable(target)), None);
            section.append(&list);
            container.append(&section);
        }
    }

    /// Copies the report of the last transaction.
    pub(crate) fn copy_report(&self, widget: &impl IsA<gtk::Widget>) {
        widget.clipboard().set_text(&self.report.borrow());
    }
}

/// A list of one row, which says `text`.
fn information(text: &str) -> gtk::ListBox {
    let list = boxed_list();
    let row = adw::ActionRow::builder().use_markup(false).title(text).build();
    row.add_prefix(&accessible::icon("dialog-information-symbolic"));
    list.append(&row);
    list
}

/// The title of `request`: "Install gimp".
pub(crate) fn title(request: &Request) -> String {
    let one = |names: &[String]| match names {
        [name] => Some(printable(name)),
        _ => None,
    };
    match request {
        Request::Install(names) => one(names).map_or_else(
            || tr!("gui-request-install", count = names.len()),
            |name| tr!("gui-request-install-one", name = name),
        ),
        Request::Remove(names) => one(names).map_or_else(
            || tr!("gui-request-remove", count = names.len()),
            |name| tr!("gui-request-remove-one", name = name),
        ),
        Request::InstallFiles(paths) => match paths.as_slice() {
            [path] => tr!("gui-request-install-one", name = file_name(path)),
            _ => tr!("gui-request-install-files", count = paths.len()),
        },
        Request::Upgrade { .. } => tr!("gui-request-upgrade"),
        Request::Undo => tr!("gui-request-undo"),
        Request::Refresh { .. } => tr!("gui-refresh-title"),
    }
}

/// The label of the button that applies the undo `summary` plans: what it does to the packages.
fn undo_label(summary: &Summary) -> String {
    let installs = summary.install.len().saturating_add(summary.reinstall.len());
    match (installs, summary.upgrade.len(), summary.downgrade.len(), summary.remove.len()) {
        (0, 1.., 0, 0) => tr!("gui-plan-undo-upgrade"),
        (0, 0, 1.., 0) => tr!("gui-plan-undo-downgrade"),
        (0, 0, 0, 1..) => tr!("gui-plan-remove-apply"),
        (1.., 0, 0, 0) => tr!("gui-plan-undo-reinstall"),
        _ => tr!("gui-plan-undo-apply"),
    }
}

/// The title of the end of a committed undo, which did `summary`.
fn undone_title(summary: &Summary) -> String {
    let versions = [&summary.install, &summary.upgrade, &summary.downgrade, &summary.reinstall]
        .iter()
        .fold(0_usize, |count, group| count.saturating_add(group.len()));
    if versions == 0 && !summary.remove.is_empty() {
        tr!("gui-end-undone-removed", count = summary.remove.len())
    } else {
        tr!("gui-end-undone", count = versions)
    }
}

/// The title of the end of a committed `request`, which did `summary`.
fn committed_title(request: &Request, summary: &Summary) -> String {
    match request {
        Request::Install(names) => match names.as_slice() {
            [name] => tr!("gui-end-installed-one", name = printable(name)),
            _ => tr!("gui-end-installed", count = names.len()),
        },
        Request::InstallFiles(paths) => tr!("gui-end-installed", count = paths.len()),
        Request::Remove(names) => match names.as_slice() {
            [name] => tr!("gui-end-removed-one", name = printable(name)),
            _ => tr!("gui-end-removed", count = names.len()),
        },
        Request::Upgrade { .. } => tr!("gui-end-upgraded"),
        Request::Undo => undone_title(summary),
        Request::Refresh { .. } => tr!("gui-end-refreshed"),
    }
}

fn file_name(path: &Path) -> String {
    printable(&path.file_name().unwrap_or(path.as_os_str()).to_string_lossy())
}

/// A warning about a call to the transaction that failed.
pub(crate) fn failure_text(failure: &Failure) -> String {
    let reason = match failure {
        Failure::Busy => tr!("gui-locked-busy"),
        Failure::Stopping => tr!("gui-failed-stopping"),
        Failure::NotAuthorized => tr!("gui-failed-not-authorized"),
        Failure::Dismissed => tr!("gui-failed-dismissed"),
        Failure::Stopped => tr!("gui-failed-stopped"),
        Failure::Unavailable(reason) | Failure::Other(reason) | Failure::File(_, reason) => {
            printable(reason)
        }
    };
    tr!("gui-call-failed", reason = reason)
}

/// A dialog that waits for an answer the transaction needs.
#[derive(Debug)]
pub(crate) struct Prompt {
    dialog: adw::AlertDialog,
    /// What sends the answer.
    answer: gtk::glib::SignalHandlerId,
}

impl Prompt {
    /// Closes the dialog, if it still shows, with no answer.
    pub(crate) fn withdraw(self) {
        // An alert that closes gives its close response, which would cancel the next transaction.
        self.dialog.disconnect(self.answer);
        if self.dialog.parent().is_some() {
            self.dialog.force_close();
        }
    }
}

/// Asks the user to confirm a plan that removes the packages `HoldPkg` covers.
pub(crate) fn confirm_held(
    held: &[String],
    parent: &impl IsA<gtk::Widget>,
    input: &Sender<TransactionInput>,
) -> Prompt {
    let names: Vec<String> = held.iter().map(|name| printable(name)).collect();
    let dialog = adw::AlertDialog::builder()
        .heading(tr!("gui-held-confirm-title", count = held.len()))
        .body(tr!("gui-held-confirm-body", names = names.join(", ")))
        .build();
    dialog.add_response("cancel", &tr!("gui-transaction-cancel"));
    dialog.add_response("apply", &tr!("gui-held-confirm-apply"));
    dialog.set_response_appearance("apply", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    let input = input.clone();
    let answer = dialog.connect_response(None, move |_, response| {
        if response == "apply" {
            input.emit(TransactionInput::ApplyHeld);
        }
    });
    dialog.present(Some(parent));
    Prompt { dialog, answer }
}

/// A row that chooses `choice` with the check box it starts with.
fn check_row(choice: &str, active: bool) -> (adw::ActionRow, gtk::CheckButton) {
    let check = gtk::CheckButton::builder().active(active).valign(gtk::Align::Center).build();
    let row = adw::ActionRow::builder()
        .use_markup(false)
        .title(printable(choice))
        .activatable_widget(&check)
        .build();
    row.add_prefix(&check);
    (row, check)
}

/// Asks `question` of the user, and sends the answer, or a cancel.
pub(crate) fn ask(
    question: &Question,
    parent: &impl IsA<gtk::Widget>,
    input: &Sender<TransactionInput>,
) -> Prompt {
    let subject = printable(&question.subject);
    let provider = question.kind == piko_dbus::question::PROVIDER;
    let (heading, body) = match question.kind.as_str() {
        piko_dbus::question::PROVIDER => {
            (tr!("gui-question-provider"), tr!("gui-question-provider-body", relation = subject))
        }
        piko_dbus::question::GROUP => {
            (tr!("gui-question-group", group = subject), tr!("gui-question-group-body"))
        }
        other => (tr!("gui-question-other", kind = printable(other)), subject),
    };
    let list = boxed_list();
    let mut buttons: Vec<gtk::CheckButton> = Vec::with_capacity(question.choices.len());
    for (index, choice) in question.choices.iter().enumerate() {
        let chosen = u32::try_from(index).is_ok_and(|index| question.defaults.contains(&index));
        let (row, button) = check_row(choice, chosen);
        if provider && let Some(first) = buttons.first() {
            button.set_group(Some(first));
        }
        list.append(&row);
        buttons.push(button);
    }
    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .max_content_height(360)
        .child(&list)
        .build();
    let dialog =
        adw::AlertDialog::builder().heading(heading).body(body).extra_child(&scrolled).build();
    dialog.add_response("cancel", &tr!("gui-question-cancel"));
    dialog.add_response("choose", &tr!("gui-question-choose"));
    dialog.set_response_appearance("choose", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("choose"));
    dialog.set_close_response("cancel");
    let input = input.clone();
    let id = question.id;
    let answer = dialog.connect_response(None, move |_, response| {
        if response == "choose" {
            let chosen = buttons
                .iter()
                .enumerate()
                .filter(|(_, button)| button.is_active())
                .filter_map(|(index, _)| u32::try_from(index).ok())
                .collect();
            input.emit(TransactionInput::Answer(id, chosen));
        } else {
            input.emit(TransactionInput::Cancel);
        }
    });
    dialog.present(Some(parent));
    Prompt { dialog, answer }
}

/// The paths that refused the commit, a few at first.
fn conflicts(conflicts: &[Conflict], total: u64) -> gtk::Box {
    let count = gtk::Label::builder()
        .label(tr!("gui-conflicts-count", count = total))
        .css_classes(["dim-label"])
        .build();
    let files = section(&tr!("gui-conflicts-title"), Some(&count));
    let list = boxed_list();
    for (index, conflict) in conflicts.iter().enumerate() {
        let row = adw::ActionRow::builder()
            .use_markup(false)
            .title(printable(&format!("/{}", conflict.path)))
            .subtitle(blocker_text(conflict))
            .css_classes(["monospace"])
            .visible(index < VISIBLE_CONFLICTS)
            .build();
        list.append(&row);
    }
    let hidden = conflicts.len().saturating_sub(VISIBLE_CONFLICTS);
    if hidden > 0 {
        let more =
            adw::ButtonRow::builder().title(tr!("gui-conflicts-more", count = hidden)).build();
        let rows = list.clone();
        more.connect_activated(move |more| {
            let mut child = rows.first_child();
            while let Some(row) = child {
                row.set_visible(true);
                child = row.next_sibling();
            }
            more.set_visible(false);
        });
        list.append(&more);
    }
    files.append(&list);
    files
}

/// A row that offers to try the request again: its button runs `retry`.
fn offer(
    title: &str,
    detail: &str,
    label: &str,
    classes: &[&str],
    retry: impl Fn(&gtk::Button) + 'static,
) -> adw::ActionRow {
    let row = adw::ActionRow::builder().use_markup(false).title(title).subtitle(detail).build();
    let button = gtk::Button::builder()
        .label(label)
        .valign(gtk::Align::Center)
        .css_classes(classes.to_vec())
        .build();
    button.connect_clicked(retry);
    row.add_suffix(&button);
    row
}

/// Asks the user to confirm that the paths of the refusal are overwritten, and then tries the
/// request again with them.
fn confirm_overwrite(parent: &gtk::Button, total: u64, input: &Sender<TransactionInput>) {
    let dialog = adw::AlertDialog::builder()
        .heading(tr!("gui-conflicts-confirm"))
        .body(tr!("gui-conflicts-confirm-detail", count = total))
        .close_response("cancel")
        .default_response("cancel")
        .build();
    dialog.add_response("cancel", &tr!("gui-question-cancel"));
    dialog.add_response("overwrite", &tr!("gui-conflicts-overwrite-button"));
    dialog.set_response_appearance("overwrite", adw::ResponseAppearance::Destructive);
    let input = input.clone();
    dialog.connect_response(Some("overwrite"), move |_, _| input.emit(TransactionInput::Overwrite));
    dialog.present(Some(parent));
}

/// What is in the way of a path of a refusal.
fn blocker_text(conflict: &Conflict) -> String {
    let other = printable(&conflict.other);
    match conflict.blocker.as_str() {
        piko_dbus::blocker::TARGET => tr!("gui-conflicts-target", package = other),
        piko_dbus::blocker::FILESYSTEM if other.is_empty() => tr!("gui-conflicts-unowned"),
        piko_dbus::blocker::FILESYSTEM => tr!("gui-conflicts-owned", package = other),
        piko_dbus::blocker::UNREACHABLE => tr!("gui-conflicts-unreachable", path = other),
        _ => String::new(),
    }
}

/// Says that another transaction holds the system: the service, or the lock file at `path`.
pub(crate) fn locked(
    path: Option<&str>,
    parent: &impl IsA<gtk::Widget>,
    input: &Sender<TransactionInput>,
) {
    let body = match path {
        Some(path) => tr!("gui-locked-file", path = printable(path)),
        None => tr!("gui-locked-busy"),
    };
    let dialog = adw::AlertDialog::builder().heading(tr!("gui-locked-title")).body(body).build();
    dialog.add_response("cancel", &tr!("gui-locked-cancel"));
    dialog.add_response("retry", &tr!("gui-failed-retry"));
    dialog.set_response_appearance("retry", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("retry"));
    dialog.set_close_response("cancel");
    let input = input.clone();
    dialog.connect_response(None, move |_, response| {
        if response == "retry" {
            input.emit(TransactionInput::Retry);
        }
    });
    dialog.present(Some(parent));
}

/// The plan page, with the column the plan fills and the button that applies it.
fn plan_page(input: &Sender<TransactionInput>) -> (gtk::Box, gtk::Box, gtk::Button) {
    let plan = column();
    let cancel = gtk::Button::builder().label(tr!("gui-transaction-cancel")).build();
    let sent = input.clone();
    cancel.connect_clicked(move |_| sent.emit(TransactionInput::Cancel));
    let apply = pill(&tr!("gui-plan-install-apply"), &["suggested-action"]);
    let sent = input.clone();
    apply.connect_clicked(move |_| sent.emit(TransactionInput::Apply));
    let bar = gtk::Box::builder()
        .spacing(12)
        .halign(gtk::Align::End)
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(24)
        .margin_end(24)
        .build();
    bar.append(&cancel);
    bar.append(&apply);
    let plan_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
    plan_page.append(&scrolled(&plan));
    plan_page.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    plan_page.append(&bar);
    (plan_page, plan, apply)
}

/// The refresh page, with the list of the databases and the button that sends the window to the
/// background.
fn refresh_page(input: &Sender<TransactionInput>) -> (gtk::Box, gtk::ListBox, gtk::Button) {
    let databases = boxed_list();
    let refresh_cancel = pill(&tr!("gui-transaction-cancel"), &[]);
    let sent = input.clone();
    refresh_cancel.connect_clicked(move |_| sent.emit(TransactionInput::Cancel));
    let refresh_background = background_button(input);
    refresh_background.add_css_class("pill");
    let refresh_buttons = gtk::Box::builder().spacing(12).halign(gtk::Align::Start).build();
    refresh_buttons.append(&refresh_cancel);
    refresh_buttons.append(&refresh_background);
    let refresh = column();
    refresh.append(&heading_box(&tr!("gui-refresh-title"), &tr!("gui-refresh-detail")));
    refresh.append(&databases);
    refresh.append(&note(&tr!("gui-refresh-note")));
    refresh.append(&refresh_buttons);
    (refresh, databases, refresh_background)
}

/// The top of the end page of `outcome`: its icon, the style class of the icon, its title, the
/// sentence under it, and whether the transaction did what the user asked.
fn headline(outcome: &Outcome<'_>) -> (&'static str, &'static str, String, String, bool) {
    let refresh = matches!(outcome.request, Request::Refresh { .. });
    match outcome.outcome {
        piko_dbus::outcome::COMMITTED if refresh => (
            "object-select-symbolic",
            "success",
            tr!("gui-end-refreshed"),
            tr!("gui-end-refreshed-detail", count = outcome.refreshed.len()),
            true,
        ),
        piko_dbus::outcome::COMMITTED => (
            "object-select-symbolic",
            "success",
            committed_title(outcome.request, outcome.summary),
            tr!(
                "gui-end-summary",
                install = outcome.summary.install.len(),
                upgrade = outcome.summary.upgrade.len(),
                downgrade = outcome.summary.downgrade.len(),
                reinstall = outcome.summary.reinstall.len(),
                remove = outcome.summary.remove.len(),
                hooks = outcome.hooks
            ),
            true,
        ),
        piko_dbus::outcome::NOTHING_TO_DO => (
            "object-select-symbolic",
            "success",
            tr!("gui-end-nothing"),
            tr!("gui-end-nothing-detail"),
            true,
        ),
        // The dialog closes with no page when the user cancels.
        piko_dbus::outcome::DECLINED => (
            "dialog-warning-symbolic",
            "warning",
            tr!("gui-end-expired"),
            tr!("gui-end-expired-detail"),
            false,
        ),
        piko_dbus::outcome::REFUSED => (
            "dialog-error-symbolic",
            "error",
            tr!("gui-end-refused"),
            tr!("gui-end-refused-detail"),
            false,
        ),
        piko_dbus::outcome::UNCHANGED => (
            "dialog-error-symbolic",
            "error",
            tr!("gui-end-unchanged"),
            tr!("gui-end-unchanged-detail"),
            false,
        ),
        piko_dbus::outcome::CANCELLED => (
            "dialog-warning-symbolic",
            "warning",
            tr!("gui-end-cancelled"),
            tr!("gui-end-cancelled-detail"),
            false,
        ),
        piko_dbus::outcome::PART_WAY => (
            "dialog-error-symbolic",
            "error",
            tr!("gui-end-part-way"),
            tr!("gui-end-part-way-detail"),
            false,
        ),
        piko_dbus::outcome::INCOMPLETE => (
            "dialog-warning-symbolic",
            "warning",
            tr!("gui-end-incomplete"),
            tr!("gui-end-incomplete-detail"),
            false,
        ),
        other => (
            "dialog-question-symbolic",
            "dim-label",
            tr!("gui-end-other", outcome = printable(other)),
            String::new(),
            false,
        ),
    }
}

/// What a commit took: its duration, its download and its change of disk use. `None` for a
/// refresh, and for a transaction that committed nothing.
fn facts(outcome: &Outcome<'_>) -> Option<gtk::ListBox> {
    let refresh = matches!(outcome.request, Request::Refresh { .. });
    let mut facts = Vec::new();
    if outcome.outcome == piko_dbus::outcome::COMMITTED && !refresh {
        if let Some(duration) = outcome.duration {
            facts.push((tr!("gui-end-duration"), duration_text(duration)));
        }
        if let Some(planned) = outcome.planned.filter(|planned| planned.download > 0) {
            facts.push((tr!("gui-end-downloaded"), i18n::size(planned.download)));
        }
        if let Some(change) = outcome.summary.disk {
            facts.push((tr!("gui-end-disk"), disk(change)));
        }
    }
    if facts.is_empty() {
        return None;
    }
    let list = boxed_list();
    for (key, value) in facts {
        let row = adw::ActionRow::builder().use_markup(false).title(key).build();
        row.add_suffix(&gtk::Label::builder().label(value).css_classes(["numeric"]).build());
        list.append(&row);
    }
    Some(list)
}

fn databases(refreshed: &[(String, String)]) -> gtk::Box {
    let list = boxed_list();
    for (file, result) in refreshed {
        let (text, style) = refreshed_text(result);
        let row = adw::ActionRow::builder()
            .use_markup(false)
            .title(printable(repository_of(file)))
            .build();
        let state = gtk::Label::builder()
            .label(text)
            .css_classes([style])
            .wrap(true)
            .justify(gtk::Justification::Right)
            .build();
        row.add_suffix(&state);
        list.append(&row);
    }
    let databases = section(&tr!("gui-end-databases"), None);
    databases.append(&list);
    databases
}

/// A section for each level of notice that `outcome` has: the errors, the facts, the remedies,
/// the warnings and the notes. `offers` are rows that follow the remedies, in the same list.
fn notice_sections(notices: &[(String, String)], offers: &[adw::ActionRow]) -> Vec<gtk::Box> {
    let mut remedies = rows_of(notices, piko_dbus::level::REMEDY, "go-next-symbolic");
    for offer in offers {
        remedies.get_or_insert_with(boxed_list).append(offer);
    }
    [
        (rows_of(notices, piko_dbus::level::ERROR, "dialog-error-symbolic"), tr!("gui-end-errors")),
        (
            rows_of(notices, piko_dbus::level::FACT, "dialog-information-symbolic"),
            tr!("gui-end-facts"),
        ),
        (remedies, tr!("gui-end-remedies")),
        (
            rows_of(notices, piko_dbus::level::WARNING, "dialog-warning-symbolic"),
            tr!("gui-end-warnings"),
        ),
        (
            rows_of(notices, piko_dbus::level::NOTE, "dialog-information-symbolic"),
            tr!("gui-end-notes"),
        ),
    ]
    .into_iter()
    .filter_map(|(list, heading)| {
        let list = list?;
        let section = section(&heading, None);
        section.append(&list);
        Some(section)
    })
    .collect()
}

fn scriptlets(failed: &[(String, String, Vec<String>)]) -> gtk::Box {
    let list = boxed_list();
    for (package, kind, lines) in failed {
        let row = adw::ActionRow::builder()
            .use_markup(false)
            .title(tr!(
                "gui-log-scriptlet-failed",
                package = printable(package),
                kind = printable(kind)
            ))
            .subtitle(lines.iter().map(|line| printable(line)).collect::<Vec<_>>().join("\n"))
            .build();
        row.add_prefix(&accessible::icon("dialog-warning-symbolic"));
        list.append(&row);
    }
    let scriptlets = section(&tr!("gui-end-scriptlets"), None);
    scriptlets.append(&list);
    scriptlets
}

/// Each notice of `level`, as rows with `icon`, or `None` when there is none.
fn rows_of(notices: &[(String, String)], level: &str, icon: &str) -> Option<gtk::ListBox> {
    let mut texts = notices.iter().filter(|(each, _)| each == level).peekable();
    texts.peek()?;
    let list = boxed_list();
    for (_, text) in texts {
        let row = adw::ActionRow::builder().use_markup(false).title(text.clone()).build();
        row.add_prefix(&accessible::icon(icon));
        list.append(&row);
    }
    Some(list)
}

/// Every notice, one per line, with its level.
fn report(notices: &[(String, String)]) -> String {
    notices.iter().map(|(level, text)| format!("{level}: {text}\n")).collect()
}

/// The heading of a group of the plan, then its packages.
fn group(heading: &str, lines: &[Line]) -> gtk::Box {
    // A total is shown only when every size is known: a partial sum reads as the whole.
    let size = lines.iter().try_fold(0_u64, |total, line| Some(total.saturating_add(line.size?)));
    let text = match size {
        Some(size) => tr!("gui-plan-group", count = lines.len(), size = i18n::size(size)),
        None => tr!("gui-plan-count", count = lines.len()),
    };
    let summary = gtk::Label::builder().label(text).css_classes(["dim-label", "caption"]).build();
    let section = section(heading, Some(&summary));
    let list = boxed_list();
    let mut hidden = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let row = line_row(line);
        if index >= VISIBLE_ROWS {
            row.set_visible(false);
            hidden.push(row.clone());
        }
        list.append(&row);
    }
    if !hidden.is_empty() {
        let label = gtk::Label::builder()
            .label(tr!("gui-plan-more", count = hidden.len()))
            .margin_top(14)
            .margin_bottom(14)
            .css_classes(["accent", "heading"])
            .build();
        let more = gtk::ListBoxRow::builder().child(&label).build();
        list.append(&more);
        list.connect_row_activated(move |list, row| {
            if row == &more {
                for each in &hidden {
                    each.set_visible(true);
                }
                list.remove(row);
            }
        });
    }
    section.append(&list);
    section
}

/// The row of one package of the plan: its name, its versions and its size.
fn line_row(line: &Line) -> gtk::ListBoxRow {
    let content = gtk::Box::builder()
        .spacing(12)
        .margin_top(10)
        .margin_bottom(10)
        .margin_start(16)
        .margin_end(16)
        .build();
    let name = gtk::Box::builder().spacing(10).hexpand(true).build();
    name.append(
        &gtk::Label::builder().label(&line.name).xalign(0.0).css_classes(["heading"]).build(),
    );
    if let Some(from) = &line.from {
        name.append(
            &gtk::Label::builder()
                .label(from)
                .css_classes(["monospace", "caption", "dim-label"])
                .build(),
        );
        name.append(
            &gtk::Label::builder().label("→").css_classes(["dim-label", "caption"]).build(),
        );
    }
    name.append(
        &gtk::Label::builder()
            .label(&line.version)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["monospace", "caption"])
            .build(),
    );
    match &line.reason {
        Some(reason) => {
            let column = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(2)
                .hexpand(true)
                .build();
            column.append(&name);
            column.append(
                &gtk::Label::builder()
                    .label(self::reason(reason))
                    .xalign(0.0)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .css_classes(["dim-label", "caption"])
                    .build(),
            );
            content.append(&column);
        }
        None => content.append(&name),
    }
    if let Some(size) = line.size {
        content.append(
            &gtk::Label::builder()
                .label(i18n::size(size))
                .css_classes(["dim-label", "caption", "numeric"])
                .build(),
        );
    }
    gtk::ListBoxRow::builder().activatable(false).child(&content).build()
}

/// Why a package is in the plan: "required by zsh".
fn reason(reason: &Reason) -> String {
    match reason {
        Reason::RequiredBy(package) => tr!("gui-plan-reason-required", package = package.as_str()),
        Reason::Replaces(package) => tr!("gui-plan-reason-replaces", package = package.as_str()),
        Reason::ReplacedBy(package) => tr!("gui-plan-reason-replaced", package = package.as_str()),
        Reason::ConflictsWith(package) => {
            tr!("gui-plan-reason-conflicts", package = package.as_str())
        }
        Reason::Needs(package) => tr!("gui-plan-reason-cascaded", package = package.as_str()),
        Reason::Unneeded => tr!("gui-plan-reason-unneeded"),
        Reason::Blocking => tr!("gui-plan-reason-blocking"),
    }
}

/// "+172 MiB" or "−3 MiB".
fn disk(change: Change) -> String {
    match change {
        Change::Grows(0) => tr!("gui-plan-disk-same"),
        Change::Grows(bytes) => tr!("gui-plan-disk-grows", size = i18n::size(bytes)),
        Change::Shrinks(bytes) => tr!("gui-plan-disk-shrinks", size = i18n::size(bytes)),
    }
}

/// The repository a database file of a refresh belongs to: `core` for `core.db`. The name of a
/// repository can have a dot in it.
fn repository_of(file: &str) -> &str {
    file.strip_suffix(".db").or_else(|| file.strip_suffix(".files")).unwrap_or(file)
}

/// The text and the style of what a database of a refresh became.
fn refreshed_text(result: &str) -> (String, &'static str) {
    match result {
        piko_dbus::refreshed::UPDATED => (tr!("gui-refresh-updated"), "success"),
        piko_dbus::refreshed::UP_TO_DATE => (tr!("gui-refresh-up-to-date"), "dim-label"),
        piko_dbus::refreshed::KEPT => (tr!("gui-refresh-kept"), "warning"),
        piko_dbus::refreshed::FAILED => (tr!("gui-refresh-failed"), "error"),
        other => (printable(other), "dim-label"),
    }
}

fn stage_title(stage: Stage) -> String {
    match stage {
        Stage::Download => tr!("gui-stage-download"),
        Stage::Verify => tr!("gui-stage-verify"),
        Stage::Conflicts => tr!("gui-stage-conflicts"),
        Stage::DiskSpace => tr!("gui-stage-disk-space"),
        Stage::Commit => tr!("gui-stage-commit"),
        Stage::Hooks => tr!("gui-stage-hooks"),
    }
}

fn stage_detail(stage: Stage, state: State, tracker: &Tracker, download: u64) -> String {
    match state {
        State::Pending => return tr!("gui-stage-pending"),
        State::Skipped if stage == Stage::Download && download == 0 => {
            return tr!("gui-stage-nothing-to-download");
        }
        State::Skipped => return tr!("gui-stage-skipped"),
        State::Running | State::Done => {}
    }
    match stage {
        Stage::Download => tr!(
            "gui-stage-download-detail",
            count = tracker.files.len(),
            size = i18n::size(tracker.bytes.1)
        ),
        Stage::Verify => {
            tr!("gui-stage-count", done = tracker.verified.0, total = tracker.verified.1)
        }
        Stage::Commit if state == State::Running && tracker.syncing > 0 => {
            tr!("gui-progress-syncing", count = tracker.syncing)
        }
        Stage::Commit => tr!(
            "gui-stage-commit-detail",
            name = printable(&tracker.subject),
            done = tracker.step.0,
            total = tracker.step.1
        ),
        Stage::Hooks => tr!("gui-stage-hooks-detail", count = tracker.hooks),
        Stage::Conflicts | Stage::DiskSpace if state == State::Done => tr!("gui-stage-passed"),
        Stage::Conflicts | Stage::DiskSpace => tr!("gui-stage-running"),
    }
}

/// The heading of the progress page while `stage` runs, apart from the commit.
fn progress_title(stage: Stage) -> String {
    match stage {
        Stage::Download => tr!("gui-progress-downloading"),
        Stage::Verify => tr!("gui-progress-verifying"),
        Stage::Conflicts => tr!("gui-progress-conflicts"),
        Stage::DiskSpace => tr!("gui-progress-disk-space"),
        Stage::Commit => tr!("gui-progress-starting"),
        Stage::Hooks => tr!("gui-progress-hooks"),
    }
}

/// The heading of the progress page while the step of `subject` runs: what it does to it.
fn step_title(summary: &Summary, subject: &str) -> String {
    let name = printable(subject);
    let has = |lines: &[Line]| lines.iter().any(|line| line.name == name);
    if has(&summary.remove) {
        tr!("gui-progress-removing", name = name)
    } else if has(&summary.upgrade) {
        tr!("gui-progress-upgrading", name = name)
    } else if has(&summary.downgrade) {
        tr!("gui-progress-downgrading", name = name)
    } else if has(&summary.reinstall) {
        tr!("gui-progress-reinstalling", name = name)
    } else {
        tr!("gui-progress-installing", name = name)
    }
}

/// The numbers under the heading of the progress page.
fn progress_detail(tracker: &Tracker) -> String {
    let percent = tracker.percent().unwrap_or_default();
    match tracker.current() {
        Some(Stage::Download) => tr!(
            "gui-progress-download-detail",
            done = i18n::size(tracker.bytes.0),
            total = i18n::size(tracker.bytes.1),
            percent = percent
        ),
        Some(Stage::Verify) => tr!(
            "gui-progress-step-detail",
            done = tracker.verified.0,
            total = tracker.verified.1,
            percent = percent
        ),
        Some(Stage::Commit) => tr!(
            "gui-progress-step-detail",
            done = tracker.step.0,
            total = tracker.step.1,
            percent = percent
        ),
        Some(Stage::Hooks) => tr!("gui-stage-hooks-detail", count = tracker.hooks),
        Some(Stage::Conflicts | Stage::DiskSpace) | None => String::new(),
    }
}

/// "38 s", or "2 min 5 s".
fn duration_text(duration: Duration) -> String {
    let seconds = duration.as_secs();
    match (seconds.checked_div(60), seconds.checked_rem(60)) {
        (Some(minutes), Some(rest)) if minutes > 0 => {
            tr!("gui-duration-minutes", minutes = minutes, seconds = rest)
        }
        _ => tr!("gui-duration-seconds", seconds = seconds),
    }
}

/// The icon of a stage in `state`. The subtitle of its row says the state, so a screen reader
/// skips the icon.
fn state_icon(state: State) -> gtk::Image {
    let icon = gtk::Image::builder().accessible_role(gtk::AccessibleRole::Presentation).build();
    set_state_icon(&icon, state);
    icon
}

fn set_state_icon(icon: &gtk::Image, state: State) {
    let (name, style) = match state {
        State::Done => ("object-select-symbolic", "success"),
        State::Running | State::Pending => ("content-loading-symbolic", "dim-label"),
        State::Skipped => ("list-remove-symbolic", "dim-label"),
    };
    icon.set_icon_name(Some(name));
    icon.set_css_classes(&[style]);
}

/// The log in `buffer`, and the output of the scriptlets, under a heading that hides it.
/// The heading is folded: the page shows the progress or the result first.
fn log_expander(buffer: &gtk::TextBuffer) -> gtk::Expander {
    let view = gtk::TextView::builder()
        .buffer(buffer)
        .editable(false)
        .cursor_visible(false)
        .monospace(true)
        .wrap_mode(gtk::WrapMode::WordChar)
        .top_margin(12)
        .bottom_margin(12)
        .left_margin(12)
        .right_margin(12)
        .build();
    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .min_content_height(180)
        .child(&view)
        .css_classes(["card"])
        .build();
    gtk::Expander::builder().label(tr!("gui-progress-log")).child(&scrolled).build()
}

/// The body of the notification of a transaction that ended with `outcome`: `detail`, the
/// sentence under the title of the end page, unless that sentence tells the user to read the
/// messages below it. A notification has no such messages, and the history keeps the changes. A
/// refusal is not in the history, so its body is the first error of `notices`.
fn notification_body(outcome: &str, detail: String, notices: &[(String, String)]) -> String {
    match outcome {
        piko_dbus::outcome::REFUSED => notices
            .iter()
            .find(|(level, _)| level == piko_dbus::level::ERROR)
            .map_or(detail, |(_, text)| text.clone()),
        piko_dbus::outcome::PART_WAY => tr!("gui-notification-see-history"),
        _ => detail,
    }
}

/// The button that hides the window while the transaction runs on its own. It shows only then.
fn background_button(input: &Sender<TransactionInput>) -> gtk::Button {
    let button =
        gtk::Button::builder().label(tr!("gui-transaction-background")).visible(false).build();
    let sent = input.clone();
    button.connect_clicked(move |_| sent.emit(TransactionInput::Background));
    button
}

/// A large icon, a title and a sentence: the top of the end page.
fn hero(icon: &str, style: &str, heading: &str, detail: &str) -> gtk::Box {
    let top = gtk::Box::builder().spacing(20).build();
    top.append(
        &gtk::Image::builder()
            .icon_name(icon)
            .accessible_role(gtk::AccessibleRole::Presentation)
            .pixel_size(48)
            .valign(gtk::Align::Start)
            .css_classes([style])
            .build(),
    );
    top.append(&heading_box(heading, detail));
    top
}

/// A title, and a sentence under it.
fn heading_box(heading: &str, detail: &str) -> gtk::Box {
    let text = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .hexpand(true)
        .valign(gtk::Align::Center)
        .build();
    text.append(
        &gtk::Label::builder()
            .label(heading)
            .xalign(0.0)
            .wrap(true)
            .css_classes(["title-1"])
            .build(),
    );
    if !detail.is_empty() {
        text.append(
            &gtk::Label::builder()
                .label(detail)
                .xalign(0.0)
                .wrap(true)
                .css_classes(["dim-label"])
                .build(),
        );
    }
    text
}

/// A card with a caption above a value.
fn tile(label: &str, value: &str) -> gtk::Box {
    let tile = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(4)
        .width_request(160)
        .css_classes(["card", "tile"])
        .build();
    tile.append(
        &gtk::Label::builder()
            .label(label)
            .xalign(0.0)
            .css_classes(["caption", "dim-label"])
            .build(),
    );
    tile.append(
        &gtk::Label::builder().label(value).xalign(0.0).css_classes(["title-2", "numeric"]).build(),
    );
    tile
}

/// A caption with an information icon.
fn note(text: &str) -> gtk::Box {
    let note = gtk::Box::builder().spacing(10).build();
    note.append(
        &gtk::Image::builder()
            .icon_name("dialog-information-symbolic")
            .accessible_role(gtk::AccessibleRole::Presentation)
            .valign(gtk::Align::Start)
            .css_classes(["dim-label"])
            .build(),
    );
    note.append(
        &gtk::Label::builder()
            .label(text)
            .xalign(0.0)
            .wrap(true)
            .hexpand(true)
            .css_classes(["dim-label", "caption"])
            .build(),
    );
    note
}

/// A heading with an optional summary at its end, above the content of a section.
fn section(heading: &str, summary: Option<&gtk::Label>) -> gtk::Box {
    let top = gtk::Box::builder().spacing(12).margin_start(4).margin_end(4).build();
    top.append(
        &gtk::Label::builder()
            .label(heading)
            .xalign(0.0)
            .hexpand(true)
            .css_classes(["heading"])
            .build(),
    );
    if let Some(summary) = summary {
        top.append(summary);
    }
    let section = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(8).build();
    section.append(&top);
    section
}

/// The advice to restart, for the installed packages the running system keeps in memory.
fn restart(packages: &[String]) -> gtk::ListBox {
    let names: Vec<String> = packages.iter().map(|name| printable(name)).collect();
    let row = adw::ActionRow::builder()
        .use_markup(false)
        .title(tr!("gui-end-restart"))
        .subtitle(tr!("gui-end-restart-detail", packages = names.join(", ")))
        .build();
    row.add_prefix(&gtk::Image::from_icon_name("system-reboot-symbolic"));
    let list = boxed_list();
    list.append(&row);
    list
}

/// A rounded button with `label`.
fn pill(label: &str, classes: &[&str]) -> gtk::Button {
    let button = gtk::Button::builder().label(label).halign(gtk::Align::Center).build();
    button.add_css_class("pill");
    for class in classes {
        button.add_css_class(class);
    }
    button
}

fn column() -> gtk::Box {
    gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(28)
        .margin_top(28)
        .margin_bottom(40)
        .margin_start(24)
        .margin_end(24)
        .build()
}

/// `child` in a column no wider than [`CONTENT_WIDTH`], in a scrolled window.
fn scrolled(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    let clamp = adw::Clamp::builder().maximum_size(CONTENT_WIDTH).child(child).build();
    gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&clamp)
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_duration_counts_minutes_from_one_minute() {
        let plain = |text: String| text.replace(['\u{2068}', '\u{2069}'], "");
        assert_eq!(plain(duration_text(Duration::from_secs(38))), "38 s");
        assert_eq!(plain(duration_text(Duration::from_secs(125))), "2 min 5 s");
    }

    #[test]
    fn the_plan_names_a_reinstall_or_a_downgrade_only_when_there_is_one() {
        let plain = |text: String| text.replace(['\u{2068}', '\u{2069}'], "");
        let summary = |reinstall: usize, downgrade: usize| {
            plain(tr!(
                "gui-plan-summary",
                install = 0_usize,
                upgrade = 1_usize,
                downgrade = downgrade,
                reinstall = reinstall,
                remove = 0_usize
            ))
        };
        assert_eq!(summary(0, 0), "Nothing to install, 1 package to update, nothing to remove.");
        assert_eq!(
            summary(2, 0),
            "Nothing to install, 1 package to update, 2 packages to reinstall, nothing to remove."
        );
        assert_eq!(
            summary(0, 1),
            "Nothing to install, 1 package to update, 1 package to downgrade, nothing to remove."
        );
        assert_eq!(plain(disk(Change::Grows(0))), "No change");
    }

    #[test]
    fn an_undo_says_what_it_does_to_the_packages() {
        let lines = |count: usize| {
            let line = crate::transaction::plan::Line {
                name: "a".to_owned(),
                version: "1-1".to_owned(),
                from: None,
                size: None,
                reason: None,
            };
            vec![line; count]
        };
        let downgrade = Summary { downgrade: lines(2), ..Summary::default() };
        let remove = Summary { remove: lines(1), ..Summary::default() };
        let install = Summary { install: lines(1), ..Summary::default() };
        let both = Summary { downgrade: lines(1), remove: lines(1), ..Summary::default() };

        let upgrade = Summary { upgrade: lines(1), ..Summary::default() };
        assert_eq!(undo_label(&upgrade), "Upgrade");
        assert_eq!(undo_label(&downgrade), "Downgrade");
        assert_eq!(undo_label(&remove), "Remove");
        assert_eq!(undo_label(&install), "Reinstall");
        assert_eq!(undo_label(&both), "Undo these changes");

        let title = |summary| committed_title(&Request::Undo, summary);
        assert_eq!(title(&downgrade), "The previous versions of the packages are installed again");
        assert_eq!(title(&both), "The previous version of the package is installed again");
        assert_eq!(title(&remove), "The added package is removed");
    }

    /// A cancelled commit ran some of its steps, and a refresh that failed changed no package.
    #[test]
    fn the_end_page_says_what_changed_as_the_outcome_does() {
        let summary = Summary::default();
        let detail = |outcome, request| {
            let (_, _, _, detail, succeeded) = headline(&Outcome {
                outcome,
                request,
                summary: &summary,
                planned: None,
                hooks: 0,
                notices: &[],
                refreshed: &[],
                failed_scriptlets: &[],
                duration: None,
                conflicts: (&[], 0),
                overwrite: false,
                cascade: false,
                broken_links: false,
                left: &[],
                restart: &[],
                stale: &[],
            });
            assert!(!succeeded, "{outcome}");
            detail
        };
        let install = Request::Install(vec!["vim".to_owned()]);
        let nothing = "Nothing changed on the system.";
        assert_eq!(detail(piko_dbus::outcome::REFUSED, &install), nothing);
        assert_eq!(detail(piko_dbus::outcome::UNCHANGED, &install), nothing);
        let cancelled = detail(piko_dbus::outcome::CANCELLED, &install);
        assert!(cancelled.contains("changes that ran before it stopped"), "{cancelled}");
        // The service gave up: the user cancelled nothing.
        let expired = detail(piko_dbus::outcome::DECLINED, &install);
        assert!(expired.contains("No package changed"), "{expired}");
        for request in [&install, &Request::Refresh { force: false }] {
            let incomplete = detail(piko_dbus::outcome::INCOMPLETE, request);
            assert!(incomplete.contains("No package changed"), "{incomplete}");
        }
    }

    #[test]
    fn a_database_belongs_to_its_repository_whose_name_can_have_a_dot() {
        for (file, repository) in [
            ("core.db", "core"),
            ("core.files", "core"),
            ("my.repo.db", "my.repo"),
            ("x.files.files", "x.files"),
        ] {
            assert_eq!(repository_of(file), repository);
        }
    }

    #[test]
    fn a_notification_points_to_the_history_instead_of_the_messages_of_the_end_page() {
        let detail = || "Nothing changed on the system.".to_owned();
        let body = |outcome| notification_body(outcome, detail(), &[]);
        let history = tr!("gui-notification-see-history");
        assert_eq!(body(piko_dbus::outcome::PART_WAY), history);
        // No history records a refresh.
        assert_eq!(body(piko_dbus::outcome::INCOMPLETE), detail());
        assert_eq!(body(piko_dbus::outcome::COMMITTED), detail());
        assert_eq!(body(piko_dbus::outcome::REFUSED), detail());
    }

    /// The end page lists the errors under a title that names none of them. A notification has no
    /// list, so it says the reason itself.
    #[test]
    fn a_notification_says_why_a_transaction_is_refused() {
        let notices = [
            (piko_dbus::level::WARNING.to_owned(), "a warning".to_owned()),
            (piko_dbus::level::ERROR.to_owned(), "the reason".to_owned()),
        ];
        let detail = "Nothing changed on the system.".to_owned();
        assert_eq!(notification_body(piko_dbus::outcome::REFUSED, detail, &notices), "the reason");
    }

    #[test]
    fn the_title_names_a_single_package() {
        let plain = |text: String| text.replace(['\u{2068}', '\u{2069}'], "");
        assert_eq!(plain(title(&Request::Install(vec!["gimp".to_owned()]))), "Install gimp");
        assert_eq!(
            plain(title(&Request::Remove(vec!["a".to_owned(), "b".to_owned()]))),
            "Remove 2 packages"
        );
    }
}
