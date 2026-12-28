//! The transaction dialog: one transaction of the piko service, from its request to its end.
//!
//! Any screen asks for a transaction with [`ask`]. The window presents the dialog, which calls
//! the service, then follows the steps of the transaction: a question for each choice the plan
//! needs, the plan to review, the progress of the commit, and the end. An update of the system
//! whose plan is exactly the updates the updates screen listed skips the review. The service plans with no password, and asks polkit for
//! the change when the user applies the plan: a refusal shows the plan again. An update that
//! refreshes the databases first asks before the refresh instead, once for both. It holds one
//! transaction at a time, as the service runs one at a time.
//!
//! The dialog closes as the transaction allows. Before the transaction runs on its own, closing
//! it cancels the transaction. While it runs on its own, the dialog cannot close: closing it
//! asks whether to close the window, and let the transaction end in the background. At the
//! end, closing it leaves the end page.
//!
//! The component holds the content of the dialog, and the window puts it in a new [`dialog`] each
//! time it shows. libadwaita leaves the content of a dialog without input when the dialog closes
//! under an alert or during its opening, so a dialog that closed must not be presented again.
//!
//! The dialog decides nothing about packages. It shows what the service sends, and what the
//! databases of the window say about each package of the plan.

pub(crate) mod client;
pub(crate) mod pages;
pub(crate) mod plan;
mod progress;

use std::sync::Arc;
use std::time::Instant;

use piko_db::printable;
use piko_dbus::{TransactionProxy, WireMessage};
use piko_i18n::{Arg, Message};
use relm4::adw::prelude::*;
use relm4::{Component, ComponentParts, ComponentSender, MessageBroker, Sender, adw, gtk};

use crate::i18n::{self, tr};
use crate::selection;
use crate::service;
use crate::system::{Loaded, System};
use crate::transaction::client::{Conflict, Details, Event, Failure, Options, Planned, Request};
use crate::transaction::pages::{Ending, Outcome, Pages};
use crate::transaction::plan::Summary;
use crate::transaction::progress::Tracker;

/// The inputs of the transaction dialog, open to every screen of the window.
pub(crate) static REQUESTS: MessageBroker<TransactionInput> = MessageBroker::new();

/// Asks for `request`: the transaction dialog shows it, and calls the service.
pub(crate) fn ask(request: Request) {
    // The dialog lives as long as the window, and nothing is left to ask once it is gone.
    let _ = REQUESTS.sender().send(TransactionInput::Request(request));
}

/// A new dialog around `content`, the root of the component whose inputs are `input`.
pub(crate) fn dialog(content: &adw::Bin, input: &Sender<TransactionInput>) -> adw::Dialog {
    // The dialog never closes on its own: `Dismiss` decides, and the window closes it.
    let dialog = adw::Dialog::builder()
        .title(tr!("gui-transaction-title"))
        .content_width(820)
        .content_height(720)
        .can_close(false)
        .child(content)
        .build();
    let input = input.clone();
    dialog.connect_close_attempt(move |_| input.emit(TransactionInput::Dismiss));
    dialog
}

/// The identifier of the message the local database's lock refusal carries.
const LOCKED: &str = "dbw-error-database-locked";

/// The identifier of the remedy that lets one package be removed. The cascade offer says the
/// same for every such package, so the end page drops it when it shows the offer.
const ALLOW_REMOVAL: &str = "solve-remedy-allow-removal";

/// The identifier of the note that says what no undo brings back. The plan shows it at its top
/// (`gui-plan-undo-scope`), so the notes leave it out.
const UNDO_LIMITS: &str = "txn-undo-limits";

/// The identifier of the note that names, by its date, the transaction an undo takes.
const UNDO_SUBJECT: &str = "txn-undo-subject";

/// The identifier of the refusal that names the packages that would lose a library. The plan of
/// the retry shows it again.
const BROKEN_LINKS: &str = "txn-error-broken-links";

/// The identifier of the remedy that names the command `piko update`.
const UPDATE: &str = "txn-remedy-update";

/// The identifier of the remedy that names the command `piko refresh`.
const REFRESH: &str = "txn-remedy-refresh";

#[derive(Debug)]
pub(crate) struct TransactionDialog {
    /// The system, once it is read.
    system: Option<Arc<System>>,
    /// The number of the last request. An event of an older one is dropped.
    generation: u64,
    /// The transaction that runs.
    run: Option<Run>,
    /// The last request, which the lock dialog tries again, and its options.
    last: Option<(Request, Options)>,
    /// The packages whose optional dependencies the end page lists, once the system is read
    /// again.
    optional_for: Vec<String>,
    /// The patterns that release the paths the last refusal named, when it can be tried again
    /// with them.
    released: Vec<String>,
    /// Whether the last refusal can be tried again with `cascade`.
    cascade: bool,
    /// Whether the last refusal can be tried again with `allow-broken-links`.
    broken_links: bool,
    /// The packages that lose a library, as the refusal named them, while the last request goes on
    /// with `allow-broken-links`. Each plan of that request shows it.
    accepted: Option<String>,
    /// The request to plan once the transaction that runs ends: the user changed an option of
    /// its plan, or asked for another request after closing the dialog.
    replan: Option<(Request, Options)>,
    /// The dialog that waits for an answer to the transaction that runs.
    prompt: Option<pages::Prompt>,
}

/// One transaction, from its request to its end.
#[derive(Debug)]
struct Run {
    request: Request,
    /// The transaction object, once the service created it.
    proxy: Option<TransactionProxy<'static>>,
    /// Whether the user cancelled. Before the transaction object exists, it is cancelled as
    /// soon as it does.
    cancelled: bool,
    /// Whether the user closed the dialog, which cancelled the transaction. Its end shows no
    /// page.
    dismissed: bool,
    /// Each notice, with its level, rendered.
    notices: Vec<(String, String)>,
    /// Whether a notice calls for a review of the plan of an update.
    review: bool,
    /// The lock path a refusal names, when the local database is locked.
    locked: Option<String>,
    /// What the service said about each step of the plan, until the plan comes.
    details: Option<Details>,
    planned: Option<Planned>,
    /// The plan in groups.
    summary: Summary,
    /// Whether the plan of an update of the system shows for review because it is not the list of
    /// updates the user saw.
    differs: bool,
    /// How far the commit is.
    tracker: Tracker,
    committed: Option<Instant>,
    /// What each database of a refresh became: its file name and one of
    /// `piko_dbus::refreshed`.
    refreshed: Vec<(String, String)>,
    /// Each scriptlet that failed: its package, its function and what it printed.
    failed_scriptlets: Vec<(String, String, Vec<String>)>,
    /// The package and the function of the scriptlet whose output the log shows last.
    output_of: Option<(String, String)>,
    /// The paths that refused the commit, and how many there are.
    conflicts: (Vec<Conflict>, u64),
    /// The options the service said can make the same request succeed.
    retry: Vec<String>,
    /// The `.pacnew` and `.pacsave` files the commit left.
    left: Vec<String>,
    /// The installed packages that call for a restart.
    restart: Vec<String>,
    /// The services that still run a file the commit replaced.
    stale: Vec<String>,
    /// The rendered refusal that names the packages that would lose a library.
    broken: Option<String>,
    /// The rendered remedies that the cascade offer replaces.
    cascade_remedies: Vec<String>,
    /// The state of the review page's switch that removes the dependencies nothing else needs,
    /// or `None` for a request with no such switch.
    recursive: Option<bool>,
}

impl Run {
    fn new(request: Request, options: &Options) -> Self {
        Self {
            recursive: plan::recursive_switch(&request, options),
            request,
            proxy: None,
            cancelled: false,
            dismissed: false,
            notices: Vec::new(),
            review: false,
            locked: None,
            details: None,
            planned: None,
            summary: Summary::default(),
            differs: false,
            tracker: Tracker::default(),
            committed: None,
            refreshed: Vec::new(),
            failed_scriptlets: Vec::new(),
            output_of: None,
            conflicts: (Vec::new(), 0),
            retry: Vec::new(),
            left: Vec::new(),
            restart: Vec::new(),
            stale: Vec::new(),
            broken: None,
            cascade_remedies: Vec::new(),
        }
    }

    /// Whether the transaction runs to its end with no more answer from the user: its commit
    /// started, or it refreshes the repositories. The dialog cannot close then.
    fn unattended(&self) -> bool {
        self.committed.is_some()
            || (matches!(self.request, Request::Refresh { .. }) && self.proxy.is_some())
    }
}

#[derive(Debug)]
pub(crate) enum TransactionInput {
    /// The system is read, or could not be.
    Loaded(Loaded),
    /// Start a transaction.
    Request(Request),
    /// Run the plan.
    Apply,
    /// Run the plan, although it removes packages `HoldPkg` covers.
    ApplyHeld,
    Cancel,
    /// Answer a question with the indices of the chosen choices.
    Answer(u32, Vec<u32>),
    /// Ask again for the last request.
    Retry,
    /// Ask again for the last request, with a pattern that releases each path that refused it.
    Overwrite,
    /// Ask again for the last removal, with the packages that need a target.
    Cascade,
    /// Ask again for the last request, although packages lose a library they need.
    BreakLinks,
    /// Plan the removal again, with or without the dependencies nothing else needs.
    Recursive(bool),
    /// Leave the end of the transaction.
    Close,
    /// The user closes the dialog: leave the end, cancel the transaction that waits for an
    /// answer, or ask whether to close the window while the transaction runs on its own.
    Dismiss,
    /// The user asks to hide the window while the transaction runs on its own.
    Background,
    /// The window presented the dialog.
    Presented,
    History,
    /// Show this pending file, absolute, on the `.pacnew` screen.
    ShowPending(String),
    /// Restart these services, which the user chose on the end page.
    RestartServices(Vec<String>),
    /// Copy what the service said about the transaction.
    CopyReport,
}

/// Where the restart of the services that the end page names is.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Restart {
    Running,
    Done,
    /// Some services did not start again: why, and what `systemctl` printed.
    Failed(String),
    /// Nothing was restarted, and the user can ask again: why, or `None` when the user dismissed
    /// the authentication dialog.
    Refused(Option<String>),
}

impl Restart {
    /// The state that the answer of the service gives.
    fn of(answer: Result<(WireMessage, Vec<String>), Failure>) -> Self {
        let (problem, output) = match answer {
            Ok(answer) => answer,
            Err(Failure::Dismissed) => return Self::Refused(None),
            Err(failure) => return Self::Refused(Some(pages::failure_text(&failure))),
        };
        if problem.is_empty() {
            return Self::Done;
        }
        let problem = piko_dbus::decode_message(&problem)
            .map_or_else(|_| tr!("gui-transaction-unreadable"), |message| i18n::render(&message));
        let output = output.iter().map(|line| printable(line).to_string());
        Self::Failed(std::iter::once(problem).chain(output).collect::<Vec<_>>().join("\n"))
    }
}

#[derive(Debug)]
pub(crate) enum TransactionOutput {
    /// A transaction started: present the dialog.
    Started,
    /// The transaction now runs to its end with no more answer from the user: its commit
    /// started, or it refreshes the repositories.
    Unattended,
    /// The transaction ended. `changed` when the system may have changed, so the window reads
    /// it again.
    Ended {
        changed: bool,
        /// What the end page says, when it shows one. A dialog shows instead for a lock, and
        /// nothing for a plan the user replaced.
        ending: Option<Ending>,
    },
    /// Close the dialog.
    Leave,
    /// Close the dialog, and say that another transaction holds the system: the service, or the
    /// lock file at this path.
    Locked(Option<String>),
    /// The user tried to close the dialog while the transaction runs on its own: ask whether
    /// to close the window, and let the transaction end in the background. Closing the window
    /// while the dialog shows comes here too.
    Away,
    /// The user asked to hide the window while the transaction runs on its own: hide it with
    /// no question, and let the transaction end in the background.
    Hide,
    /// Close the dialog, and show the transaction history.
    History,
    /// Close the dialog, and show this pending file on the `.pacnew` screen.
    ShowPending(String),
}

/// What a worker task reports.
#[derive(Debug)]
pub(crate) enum Command {
    /// An event of the transaction of this request number.
    Event(u64, Event),
    /// A call to the transaction of this request number failed.
    Call(u64, Failure),
    /// What `Commit` answered, for the transaction of this request number: polkit allowed the
    /// change, or not.
    Committed(u64, Result<(), Failure>),
    /// What the restart of the services did, asked from the end page of this request number.
    Restarted(u64, Restart),
}

impl Component for TransactionDialog {
    type Input = TransactionInput;
    type Output = TransactionOutput;
    type Init = ();
    type Root = adw::Bin;
    type Widgets = Pages;
    type CommandOutput = Command;

    fn init_root() -> Self::Root {
        adw::Bin::new()
    }

    fn init(
        _init: Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let pages = Pages::new(sender.input_sender());
        root.set_child(Some(pages.widget()));
        let model = Self {
            system: None,
            generation: 0,
            run: None,
            last: None,
            optional_for: Vec::new(),
            released: Vec::new(),
            cascade: false,
            broken_links: false,
            accepted: None,
            replan: None,
            prompt: None,
        };
        ComponentParts { model, widgets: pages }
    }

    fn update_with_view(
        &mut self,
        pages: &mut Self::Widgets,
        input: Self::Input,
        sender: ComponentSender<Self>,
        root: &Self::Root,
    ) {
        match input {
            TransactionInput::Loaded(Ok(system)) => {
                if !self.optional_for.is_empty() {
                    pages.optional(&system, &std::mem::take(&mut self.optional_for));
                }
                self.system = Some(system);
            }
            TransactionInput::Loaded(Err(_)) => self.system = None,
            TransactionInput::Request(request) => {
                match &self.run {
                    None => self.start(pages, request, Options::default(), &sender),
                    // The dialog was closed, and the transaction is being cancelled: the
                    // request starts at its end.
                    Some(run) if run.dismissed => {
                        pages.cancelling(&pages::title(&request));
                        self.replan = Some((request, Options::default()));
                    }
                    // One transaction at a time: a second request shows the first.
                    Some(_) => {}
                }
                let _ = sender.output(TransactionOutput::Started);
            }
            TransactionInput::Apply => {
                let held = self
                    .run
                    .as_ref()
                    .and_then(|run| run.planned.as_ref())
                    .map(|plan| plan.held.clone());
                match held {
                    Some(held) if !held.is_empty() => {
                        self.prompt = Some(pages::confirm_held(&held, root, sender.input_sender()));
                    }
                    Some(_) => self.commit(pages, &sender),
                    None => {}
                }
            }
            TransactionInput::ApplyHeld => self.commit(pages, &sender),
            TransactionInput::Cancel => self.cancel(pages, &sender),
            TransactionInput::Answer(id, choices) => {
                self.call(&sender, move |proxy| async move { proxy.answer(id, &choices).await });
            }
            TransactionInput::Retry => {
                if let Some((request, options)) = self.last.clone()
                    && self.run.is_none()
                {
                    self.start(pages, request, options, &sender);
                    // The lock dialog asks once the transaction dialog closed.
                    let _ = sender.output(TransactionOutput::Started);
                }
            }
            TransactionInput::Overwrite => {
                if let Some((request, mut options)) = self.last.clone()
                    && self.run.is_none()
                {
                    options.overwrite.append(&mut self.released);
                    self.start(pages, request, options, &sender);
                }
            }
            TransactionInput::Cascade => {
                if let Some((request, options)) = self.last.clone()
                    && self.run.is_none()
                    && self.cascade
                {
                    self.start(pages, request, Options { cascade: true, ..options }, &sender);
                }
            }
            TransactionInput::BreakLinks => {
                if let Some((request, options)) = self.last.clone()
                    && self.run.is_none()
                    && self.broken_links
                {
                    let options = Options { allow_broken_links: true, ..options };
                    self.start(pages, request, options, &sender);
                }
            }
            TransactionInput::Recursive(recursive) => self.replan(pages, recursive, &sender),
            TransactionInput::Close => {
                pages.idle();
                let _ = sender.output(TransactionOutput::Leave);
            }
            TransactionInput::Dismiss => self.dismiss(pages, &sender),
            TransactionInput::Background => {
                if self.run.as_ref().is_some_and(Run::unattended) {
                    let _ = sender.output(TransactionOutput::Hide);
                }
            }
            TransactionInput::Presented => pages.keep_focus(),
            TransactionInput::History => {
                pages.idle();
                let _ = sender.output(TransactionOutput::History);
            }
            TransactionInput::ShowPending(path) => {
                pages.idle();
                let _ = sender.output(TransactionOutput::ShowPending(path));
            }
            TransactionInput::RestartServices(services) => {
                self.restart_services(pages, services, &sender);
            }
            TransactionInput::CopyReport => pages.copy_report(root),
        }
        pages.set_unattended(self.run.as_ref().is_some_and(Run::unattended));
    }

    fn update_cmd_with_view(
        &mut self,
        pages: &mut Self::Widgets,
        command: Self::CommandOutput,
        sender: ComponentSender<Self>,
        root: &Self::Root,
    ) {
        match command {
            Command::Event(generation, event) if generation == self.generation => {
                self.event(pages, event, &sender, root);
            }
            Command::Committed(generation, result) if generation == self.generation => {
                self.committed(pages, result, &sender);
            }
            Command::Restarted(generation, state) if generation == self.generation => {
                pages.restarting(&state);
            }
            Command::Call(generation, failure) if generation == self.generation => {
                // A call that fails leaves the transaction where it is; its signals still come.
                if let Some(run) = &mut self.run {
                    run.review = true;
                    run.notices.push((
                        piko_dbus::level::WARNING.to_owned(),
                        pages::failure_text(&failure),
                    ));
                }
            }
            _ => {}
        }
        pages.set_unattended(self.run.as_ref().is_some_and(Run::unattended));
    }
}

impl TransactionDialog {
    fn start(
        &mut self,
        pages: &Pages,
        request: Request,
        options: Options,
        sender: &ComponentSender<Self>,
    ) {
        self.generation = self.generation.wrapping_add(1);
        self.last = Some((request.clone(), options.clone()));
        self.released.clear();
        self.cascade = false;
        self.broken_links = false;
        if !options.allow_broken_links {
            self.accepted = None;
        }
        self.replan = None;
        self.optional_for.clear();
        self.run = Some(Run::new(request.clone(), &options));
        pages.clear_log();
        pages.waiting(&pages::title(&request), true);
        let generation = self.generation;
        sender.command(move |out, shutdown| {
            shutdown
                .register(client::run(request, options, move |event| {
                    let _ = out.send(Command::Event(generation, event));
                }))
                .drop_on_shutdown()
        });
    }

    /// Asks the service to run the plan. It asks polkit for the change first, so the dialog
    /// waits for the authorization.
    fn commit(&self, pages: &Pages, sender: &ComponentSender<Self>) {
        let Some(run) = &self.run else { return };
        let Some(proxy) = run.proxy.clone() else { return };
        pages.waiting(&pages::title(&run.request), true);
        let generation = self.generation;
        sender.command(move |out, _| async move {
            let result = proxy.commit().await.map_err(client::failure);
            let _ = out.send(Command::Committed(generation, result));
        });
    }

    /// Asks the service to restart `services`. It asks polkit first. The user can close the dialog
    /// meanwhile: the service goes on.
    fn restart_services(
        &self,
        pages: &Pages,
        services: Vec<String>,
        sender: &ComponentSender<Self>,
    ) {
        pages.restarting(&Restart::Running);
        let generation = self.generation;
        sender.command(move |out, _| async move {
            let answer = service::restart_services(services).await;
            let _ = out.send(Command::Restarted(generation, Restart::of(answer)));
        });
    }

    /// Takes in what `Commit` answered: the progress of the commit, or the plan again with why
    /// it did not start.
    fn committed(
        &mut self,
        pages: &Pages,
        result: Result<(), Failure>,
        sender: &ComponentSender<Self>,
    ) {
        let Some(run) = &mut self.run else { return };
        // A cancelled transaction ends with its own signal.
        if run.cancelled {
            return;
        }
        match result {
            Ok(()) => {
                let download = run.planned.as_ref().map_or(0, |plan| plan.download);
                run.tracker = Tracker::new(download);
                run.committed = Some(Instant::now());
                let _ = sender.output(TransactionOutput::Unattended);
                pages.progress(
                    &pages::title(&run.request),
                    &run.summary,
                    &run.tracker,
                    run.planned.as_ref(),
                );
            }
            Err(failure) => {
                // The warning shows on this plan alone: it is not a notice of the transaction,
                // which the end page and its report list. A dismissed authentication dialog is
                // the user's choice, and shows the plan with no warning.
                let warning = match failure {
                    Failure::Dismissed => None,
                    Failure::NotAuthorized => Some(tr!("gui-commit-not-authorized")),
                    other => Some(pages::failure_text(&other)),
                };
                self.review(pages, warning);
            }
        }
    }

    /// Shows the plan for review, with `warning` on this page alone.
    fn review(&self, pages: &Pages, warning: Option<String>) {
        let Some(run) = &self.run else { return };
        let Some(planned) = &run.planned else { return };
        let notices: Vec<_> = self
            .accepted
            .clone()
            .into_iter()
            .map(|text| (piko_dbus::level::WARNING.to_owned(), text))
            .chain(run.notices.iter().cloned())
            .chain(warning.map(|text| (piko_dbus::level::WARNING.to_owned(), text)))
            .collect();
        pages.plan(&run.request, planned, &run.summary, &notices, run.differs, run.recursive);
    }

    /// Plans the removal again with `recursive`: the plan that waits is cancelled, and the
    /// service plans the new request once it ends. One transaction runs at a time.
    fn replan(&mut self, pages: &Pages, recursive: bool, sender: &ComponentSender<Self>) {
        let Some(run) = &mut self.run else { return };
        let Some((request, options)) = self.last.clone() else { return };
        if run.planned.is_none() || run.cancelled || options.recursive == recursive {
            return;
        }
        run.cancelled = true;
        pages.waiting(&pages::title(&request), false);
        pages.planning();
        self.replan = Some((request, Options { recursive, ..options }));
        self.call(sender, |proxy| async move { proxy.cancel().await });
    }

    fn cancel(&mut self, pages: &Pages, sender: &ComponentSender<Self>) {
        let Some(run) = &mut self.run else { return };
        // Once a transaction is cancelled, only its end is shown.
        run.cancelled = true;
        pages.cancelling(&tr!("gui-transaction-cancelling"));
        // Nothing is called while the service has not answered the request: the transaction is
        // cancelled as soon as it exists.
        self.call(sender, |proxy| async move { proxy.cancel().await });
    }

    /// Closes the dialog, as the transaction allows. A transaction that waits for an answer is
    /// cancelled. One that runs on its own keeps the dialog, and the window asks whether to
    /// close itself.
    fn dismiss(&mut self, pages: &Pages, sender: &ComponentSender<Self>) {
        let Some(run) = &mut self.run else {
            pages.idle();
            let _ = sender.output(TransactionOutput::Leave);
            return;
        };
        if run.unattended() {
            let _ = sender.output(TransactionOutput::Away);
            return;
        }
        run.dismissed = true;
        // A plan the switch asked for is not wanted any more.
        self.replan = None;
        if !run.cancelled {
            self.cancel(pages, sender);
        }
        let _ = sender.output(TransactionOutput::Leave);
    }

    /// Calls the transaction object with `call`, on a worker task.
    fn call<F, Fut>(&self, sender: &ComponentSender<Self>, call: F)
    where
        F: FnOnce(TransactionProxy<'static>) -> Fut + Send + 'static,
        Fut: Future<Output = zbus::Result<()>> + Send,
    {
        let Some(proxy) = self.run.as_ref().and_then(|run| run.proxy.clone()) else { return };
        let generation = self.generation;
        sender.command(move |out, _| async move {
            if let Err(error) = call(proxy).await {
                let _ = out.send(Command::Call(generation, client::failure(error)));
            }
        });
    }

    /// Takes in the plan of the transaction: applies it at once when the user saw it already,
    /// or shows it.
    fn planned(&mut self, pages: &Pages, planned: Planned, sender: &ComponentSender<Self>) {
        let Some(run) = &mut self.run else { return };
        // The service sent the plan before it read the cancel.
        if run.cancelled {
            return;
        }
        let as_listed =
            plan::applies_at_once(&run.request, run.details.as_ref(), run.review, &planned.held);
        let at_once =
            self.last.as_ref().is_some_and(|(_, asked)| plan::skips_review(as_listed, asked));
        run.differs = matches!(run.request, Request::Upgrade { .. }) && !as_listed;
        run.summary = match run.details.take() {
            Some(details) => plan::summarize(&details),
            None => plan::summarize_steps(&planned.steps),
        };
        run.planned = Some(planned);
        if at_once {
            self.commit(pages, sender);
        } else {
            self.review(pages, None);
        }
    }

    fn event(
        &mut self,
        pages: &Pages,
        event: Event,
        sender: &ComponentSender<Self>,
        root: &adw::Bin,
    ) {
        let Some(run) = &mut self.run else { return };
        match event {
            Event::Opened(proxy) => {
                let cancelled = run.cancelled;
                let refresh = matches!(run.request, Request::Refresh { .. });
                run.proxy = Some(proxy);
                if cancelled {
                    self.call(sender, |proxy| async move { proxy.cancel().await });
                } else if refresh {
                    pages.refresh(self.system.as_deref());
                    let _ = sender.output(TransactionOutput::Unattended);
                } else {
                    pages.waiting(&pages::title(&run.request), true);
                    pages.planning();
                }
            }
            // The service asked before it read the cancel, which is the answer.
            Event::Question(_) if run.cancelled => {}
            Event::Question(question) => {
                self.prompt = Some(pages::ask(&question, root, sender.input_sender()));
            }
            Event::Notice(level, message) => {
                if let Some(message) = &message {
                    run.locked = run.locked.take().or_else(|| lock_path(message));
                }
                let text =
                    message.as_ref().map_or_else(|| tr!("gui-transaction-unreadable"), notice_text);
                match message.as_ref().map(Message::id) {
                    Some(ALLOW_REMOVAL) if level == piko_dbus::level::REMEDY => {
                        run.cascade_remedies.push(text.clone());
                    }
                    Some(BROKEN_LINKS) => run.broken = Some(text.clone()),
                    _ => {}
                }
                pages.log(&text);
                run.review |= plan::calls_for_review(&level, message.as_ref());
                if message.as_ref().map(Message::id) != Some(UNDO_LIMITS) {
                    run.notices.push((level, text));
                }
            }
            Event::PlanDetails(details) => run.details = Some(details),
            Event::FileConflicts(conflicts, total) => run.conflicts = (conflicts, total),
            Event::RetryWith(options) => run.retry = options,
            Event::PendingLeft(paths) => run.left = paths,
            Event::RestartAdvised(packages) => run.restart = packages,
            Event::ServicesStale(services) => run.stale = services,
            Event::Planned(planned) => self.planned(pages, planned, sender),
            Event::Progress(progress) => {
                if matches!(run.request, Request::Refresh { .. }) {
                    pages.refresh_progress(&progress);
                } else if run.planned.is_none() && progress.phase == piko_dbus::phase::COPY {
                    if !run.cancelled {
                        pages.copying(&progress);
                    }
                } else if run.planned.is_some() {
                    // Before the plan, an upgrade that refreshes first downloads databases. The
                    // stages count the packages alone.
                    if progress.phase == piko_dbus::phase::HOOKS && !progress.subject.is_empty() {
                        pages.log_hook(&progress);
                        run.output_of = None;
                    }
                    let before = run.tracker.current();
                    run.tracker.apply(&progress);
                    pages.update_progress(&run.summary, &run.tracker, run.planned.as_ref(), before);
                }
            }
            Event::ScriptletLine(package, kind, line) => {
                let source = Some((package, kind));
                if run.output_of != source {
                    if let Some((package, kind)) = &source {
                        pages.log_scriptlet(package, kind);
                    }
                    run.output_of = source;
                }
                pages.log_output(&line);
            }
            Event::HookLine(line) => pages.log_output(&line),
            Event::Scriptlet(scriptlet) => {
                if !scriptlet.succeeded {
                    pages.log_scriptlet_failed(&scriptlet);
                    run.failed_scriptlets.push((
                        scriptlet.package,
                        scriptlet.kind,
                        scriptlet.lines,
                    ));
                }
            }
            Event::Refreshed(file, result) => {
                pages.refreshed(&file, &result);
                run.refreshed.push((file, result));
            }
            Event::Finished(outcome) => self.finish(pages, &outcome, sender),
            Event::Failed(failure) => self.fail(pages, &failure, sender),
        }
    }

    /// Closes the dialog that waits for an answer, once the transaction ended.
    fn withdraw_prompt(&mut self) {
        if let Some(prompt) = self.prompt.take() {
            prompt.withdraw();
        }
    }

    fn finish(&mut self, pages: &Pages, outcome: &str, sender: &ComponentSender<Self>) {
        let Some(mut run) = self.run.take() else { return };
        self.withdraw_prompt();
        let changed = matches!(
            outcome,
            piko_dbus::outcome::COMMITTED
                | piko_dbus::outcome::CANCELLED
                | piko_dbus::outcome::PART_WAY
                | piko_dbus::outcome::INCOMPLETE
        ) || !run.refreshed.is_empty();
        // The targets of a transaction that did its work are marked no more. Neither a reinstall,
        // nor a virtual package or a group, shows as done in the databases.
        if outcome == piko_dbus::outcome::COMMITTED
            && let Request::Install(targets) | Request::Remove(targets) = &run.request
        {
            selection::unmark_all(targets);
        }
        if let Some((request, options)) = self.replan.take()
            && (outcome == piko_dbus::outcome::DECLINED || run.dismissed)
        {
            if run.dismissed {
                let _ = sender.output(TransactionOutput::Ended { changed, ending: None });
            }
            self.start(pages, request, options, sender);
            return;
        }
        if run.dismissed {
            let _ = sender.output(TransactionOutput::Ended { changed, ending: None });
            pages.idle();
            return;
        }
        run.tracker.finish();
        // The service also declines when it had no answer in time, and when it is asked to stop:
        // the end page then says so.
        if outcome == piko_dbus::outcome::DECLINED && run.cancelled {
            let _ = sender.output(TransactionOutput::Ended { changed, ending: None });
            pages.idle();
            let _ = sender.output(TransactionOutput::Leave);
            return;
        }
        if outcome == piko_dbus::outcome::REFUSED
            && let Some(path) = &run.locked
        {
            let _ = sender.output(TransactionOutput::Ended { changed, ending: None });
            pages.idle();
            let _ = sender.output(TransactionOutput::Locked(Some(path.clone())));
            return;
        }
        if outcome == piko_dbus::outcome::COMMITTED
            && let Request::Install(targets) = &run.request
        {
            self.optional_for.clone_from(targets);
        }
        let duration = run.committed.map(|start| start.elapsed());
        self.released = if outcome == piko_dbus::outcome::REFUSED {
            plan::released(&run.request, &run.conflicts.0, run.conflicts.1)
        } else {
            Vec::new()
        };
        self.cascade = outcome == piko_dbus::outcome::REFUSED
            && self
                .last
                .as_ref()
                .is_some_and(|(_, asked)| plan::cascades(&run.request, asked, &run.retry));
        self.broken_links = outcome == piko_dbus::outcome::REFUSED
            && self
                .last
                .as_ref()
                .is_some_and(|(_, asked)| plan::breaks_links(&run.request, asked, &run.retry));
        if self.broken_links {
            self.accepted = run.broken.take();
        }
        if self.cascade {
            run.notices.retain(|(level, text)| {
                level != piko_dbus::level::REMEDY || !run.cascade_remedies.contains(text)
            });
        }
        let ending = pages.end(&Outcome {
            outcome,
            request: &run.request,
            summary: &run.summary,
            planned: run.planned.as_ref(),
            hooks: run.tracker.hooks,
            notices: &run.notices,
            refreshed: &run.refreshed,
            failed_scriptlets: &run.failed_scriptlets,
            duration,
            conflicts: (&run.conflicts.0, run.conflicts.1),
            overwrite: !self.released.is_empty(),
            cascade: self.cascade,
            broken_links: self.broken_links,
            left: &run.left,
            restart: &run.restart,
            stale: &run.stale,
        });
        let _ = sender.output(TransactionOutput::Ended { changed, ending: Some(ending) });
    }

    /// Ends the transaction because the service could not be asked, or stopped answering.
    fn fail(&mut self, pages: &Pages, failure: &Failure, sender: &ComponentSender<Self>) {
        let queued = self.replan.take();
        let Some(run) = self.run.take() else { return };
        self.withdraw_prompt();
        // A service that stops in the middle of its work leaves what it did.
        let changed = run.unattended();
        if run.dismissed {
            let _ = sender.output(TransactionOutput::Ended { changed, ending: None });
            match queued {
                Some((request, options)) => self.start(pages, request, options, sender),
                None => pages.idle(),
            }
            return;
        }
        // A dismissed authentication dialog of a request is the user's choice: nothing to show.
        // So is a cancel before the commit: the service can end the transaction before its
        // `Start` comes, which then fails.
        let given_up = run.cancelled && queued.is_none() && run.committed.is_none();
        if *failure == Failure::Dismissed || given_up {
            let _ = sender.output(TransactionOutput::Ended { changed, ending: None });
            pages.idle();
            let _ = sender.output(TransactionOutput::Leave);
            return;
        }
        if *failure == Failure::Busy {
            let _ = sender.output(TransactionOutput::Ended { changed: false, ending: None });
            pages.idle();
            let _ = sender.output(TransactionOutput::Locked(None));
            return;
        }
        let ending = pages.failed(failure, &run.notices, &run.refreshed, &run.failed_scriptlets);
        let _ = sender.output(TransactionOutput::Ended { changed, ending: Some(ending) });
    }
}

/// What `message` says in the window: the remedy that names a command names the screen or the
/// action that does the same, and any other message is rendered as it is.
fn notice_text(message: &Message) -> String {
    match message.id() {
        UPDATE => tr!("gui-remedy-update", screen = tr!("gui-screen-updates")),
        REFRESH => tr!("gui-remedy-refresh", action = tr!("gui-refresh")),
        UNDO_SUBJECT => undo_subject(message).unwrap_or_else(|| i18n::render(message)),
        _ => i18n::render(message),
    }
}

/// The note that names the transaction an undo takes, with its date written as in the history
/// screen. The service sends the date as the log spells it.
fn undo_subject(message: &Message) -> Option<String> {
    let when = message.args().iter().find_map(|(name, value)| match value {
        Arg::Text(when) if name == "when" => Some(when),
        _ => None,
    })?;
    let started = piko_txn::history::parse_timestamp(when)?;
    let started = gtk::glib::DateTime::from_unix_local(started).ok()?;
    let date = started.format("%-d %B %Y").ok()?;
    let time = started.format("%H:%M").ok()?;
    Some(tr!("gui-undo-subject", date = date.to_string(), time = time.to_string()))
}

/// The lock path `message` names when it is the local database's lock refusal, or a message
/// that quotes it.
fn lock_path(message: &Message) -> Option<String> {
    if message.id() == LOCKED {
        return message.args().iter().find_map(|(name, value)| match value {
            Arg::Text(path) if name == "path" => Some(path.clone()),
            _ => None,
        });
    }
    message.args().iter().find_map(|(_, value)| match value {
        Arg::Message(nested) => lock_path(nested),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lock_refusal_is_found_inside_the_message_that_quotes_it() {
        let locked = Message::new(LOCKED).arg("path", "/var/lib/pacman/db.lck");
        assert_eq!(lock_path(&locked).as_deref(), Some("/var/lib/pacman/db.lck"));
        let quoted = Message::new("txn-error-lock").arg("reason", locked);
        assert_eq!(lock_path(&quoted).as_deref(), Some("/var/lib/pacman/db.lck"));
        assert_eq!(lock_path(&Message::new("txn-error-other")), None);
    }

    #[test]
    fn a_remedy_names_the_screen_or_the_action_and_no_command() {
        for (id, named) in [(UPDATE, "“Updates”"), (REFRESH, "“Refresh the repositories”")]
        {
            let text = notice_text(&Message::new(id)).replace(['\u{2068}', '\u{2069}'], "");
            assert!(text.contains(named), "{text}");
            assert!(!text.contains("piko"), "{text}");
        }
        let other = Message::new("txn-remedy-unfinished");
        assert_eq!(notice_text(&other), i18n::render(&other));
    }

    /// The history screen writes its dates this way, and the log format is not for a window.
    #[test]
    fn the_undone_transaction_is_named_by_a_date_a_user_reads() {
        let text = |when: &str| {
            notice_text(&Message::new(UNDO_SUBJECT).arg("when", when))
                .replace(['\u{2068}', '\u{2069}'], "")
        };
        let read = text("2026-12-15T12:00:00+0000");
        assert!(read.contains("December 2026 at ") && !read.contains("2026-12"), "{read}");
        assert!(text("1798480285").contains("1798480285"), "an unknown spelling is shown as it is");
    }

    /// The user can ask again only when nothing was restarted: a service that did not start again
    /// is not among the ones that run old versions.
    #[test]
    fn the_answer_to_a_restart_says_what_did_not_start_again() {
        let failed = Message::new("txn-services-not-restarted").arg("outcome", "failed");
        let lines = vec!["Job for sshd.service failed.\u{1b}[2J".to_owned()];
        let shown = Restart::of(Ok((piko_dbus::encode_message(&failed), lines)));
        let text = if let Restart::Failed(text) = shown { text } else { String::new() };
        assert_eq!(text.lines().count(), 2, "{text}");
        assert!(text.contains("Job for sshd.service failed."), "{text}");
        assert!(!text.contains('\u{1b}'), "{text}");

        assert_eq!(Restart::of(Ok((WireMessage::new(), Vec::new()))), Restart::Done);
        assert_eq!(Restart::of(Err(Failure::Dismissed)), Restart::Refused(None));
        assert!(matches!(Restart::of(Err(Failure::Busy)), Restart::Refused(Some(_))));
    }
}
