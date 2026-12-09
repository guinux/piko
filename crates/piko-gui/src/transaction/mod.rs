//! The transaction screen: one transaction of the piko service, from its request to its end.
//!
//! Any screen asks for a transaction with [`ask`]. The screen calls the service, then follows
//! the steps of the transaction: a question for each choice the plan needs, the plan to review,
//! the progress of the commit, and the end. An update of the system whose plan only updates
//! installed packages skips the review: the updates screen showed each update before the user
//! asked for it. The service plans with no password, and asks
//! polkit for the change when the user applies the plan: a refusal shows the plan again. It holds one
//! transaction at a time, as the service runs one at a time.
//!
//! The screen decides nothing about packages. It shows what the service sends, and what the
//! databases of the window say about each package of the plan.

pub(crate) mod client;
pub(crate) mod pages;
pub(crate) mod plan;
mod progress;

use std::sync::Arc;
use std::time::Instant;

use piko_dbus::TransactionProxy;
use piko_i18n::{Arg, Message};
use relm4::adw::prelude::*;
use relm4::{Component, ComponentParts, ComponentSender, MessageBroker, gtk};

use crate::i18n::{self, tr};
use crate::system::{Loaded, System};
use crate::transaction::client::{Conflict, Details, Event, Failure, Options, Planned, Request};
use crate::transaction::pages::{Outcome, Pages};
use crate::transaction::plan::Summary;
use crate::transaction::progress::Tracker;

/// The inputs of the transaction screen, open to every screen of the window.
pub(crate) static REQUESTS: MessageBroker<TransactionInput> = MessageBroker::new();

/// Asks for `request`: the transaction screen shows it, and calls the service.
pub(crate) fn ask(request: Request) {
    // The screen lives as long as the window, and nothing is left to ask once it is gone.
    let _ = REQUESTS.sender().send(TransactionInput::Request(request));
}

/// The identifier of the message the local database's lock refusal carries.
const LOCKED: &str = "dbw-error-database-locked";

/// The identifier of the remedy that lets one package be removed. The cascade offer says the
/// same for every such package, so the end page drops it when it shows the offer.
const ALLOW_REMOVAL: &str = "solve-remedy-allow-removal";

/// The transaction screen.
#[derive(Debug)]
pub(crate) struct TransactionScreen {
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
    /// The request to plan once the transaction that runs ends, because the user changed an
    /// option of its plan.
    replan: Option<(Request, Options)>,
}

/// One transaction, from its request to its end.
#[derive(Debug)]
struct Run {
    /// What the user asked for.
    request: Request,
    /// The transaction object, once the service created it.
    proxy: Option<TransactionProxy<'static>>,
    /// Whether the user cancelled. Before the transaction object exists, it is cancelled as
    /// soon as it does.
    cancelled: bool,
    /// Each notice, with its level, rendered.
    notices: Vec<(String, String)>,
    /// The lock path a refusal names, when the local database is locked.
    locked: Option<String>,
    /// What the service said about each step of the plan, until the plan comes.
    details: Option<Details>,
    /// The plan.
    planned: Option<Planned>,
    /// The plan in groups.
    summary: Summary,
    /// Whether the plan of an update of the system shows for review because it does more than
    /// update installed packages.
    beyond_updates: bool,
    /// How far the commit is.
    tracker: Tracker,
    /// When the commit started.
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
    /// The rendered remedies that the cascade offer replaces.
    cascade_remedies: Vec<String>,
    /// The state of the review page's switch that removes the dependencies nothing else needs,
    /// or `None` for a request with no such switch.
    recursive: Option<bool>,
}

impl Run {
    /// A transaction for `request` with `options`, before the service is asked.
    fn new(request: Request, options: &Options) -> Self {
        Self {
            recursive: plan::recursive_switch(&request, options),
            request,
            proxy: None,
            cancelled: false,
            notices: Vec::new(),
            locked: None,
            details: None,
            planned: None,
            summary: Summary::default(),
            beyond_updates: false,
            tracker: Tracker::default(),
            committed: None,
            refreshed: Vec::new(),
            failed_scriptlets: Vec::new(),
            output_of: None,
            conflicts: (Vec::new(), 0),
            retry: Vec::new(),
            cascade_remedies: Vec::new(),
        }
    }
}

/// What the transaction screen is asked to do.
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
    /// Stop the transaction.
    Cancel,
    /// Answer a question with the indices of the chosen choices.
    Answer(u32, Vec<u32>),
    /// Ask again for the last request.
    Retry,
    /// Ask again for the last request, with a pattern that releases each path that refused it.
    Overwrite,
    /// Ask again for the last removal, with the packages that need a target.
    Cascade,
    /// Plan the removal again, with or without the dependencies nothing else needs.
    Recursive(bool),
    /// Leave the end of the transaction.
    Close,
    /// Show the transaction history.
    History,
    /// Copy what the service said about the transaction.
    CopyReport,
}

/// What the transaction screen tells the window.
#[derive(Debug)]
pub(crate) enum TransactionOutput {
    /// A transaction started: show this screen.
    Started,
    /// The transaction ended. `changed` when the system may have changed, so the window reads
    /// it again.
    Ended {
        /// Whether the system may have changed.
        changed: bool,
    },
    /// Show the screen the user was on before the transaction.
    Leave,
    /// Show the transaction history.
    History,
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
}

impl Component for TransactionScreen {
    type Input = TransactionInput;
    type Output = TransactionOutput;
    type Init = ();
    type Root = gtk::Box;
    type Widgets = Pages;
    type CommandOutput = Command;

    fn init_root() -> Self::Root {
        gtk::Box::new(gtk::Orientation::Vertical, 0)
    }

    fn init(
        _init: Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let pages = Pages::new(sender.input_sender());
        root.append(pages.widget());
        let model = Self {
            system: None,
            generation: 0,
            run: None,
            last: None,
            optional_for: Vec::new(),
            released: Vec::new(),
            cascade: false,
            replan: None,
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
                // One transaction at a time: a second request shows the first.
                if self.run.is_none() {
                    self.start(pages, request, Options::default(), &sender);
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
                        pages::confirm_held(&held, root, sender.input_sender())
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
            TransactionInput::Recursive(recursive) => self.replan(pages, recursive, &sender),
            TransactionInput::Close => {
                pages.idle();
                let _ = sender.output(TransactionOutput::Leave);
            }
            TransactionInput::History => {
                pages.idle();
                let _ = sender.output(TransactionOutput::History);
            }
            TransactionInput::CopyReport => pages.copy_report(root),
        }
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
                self.committed(pages, result);
            }
            Command::Call(generation, failure) if generation == self.generation => {
                // A call that fails leaves the transaction where it is; its signals still come.
                if let Some(run) = &mut self.run {
                    run.notices.push((
                        piko_dbus::level::WARNING.to_owned(),
                        pages::failure_text(&failure),
                    ));
                }
            }
            _ => {}
        }
    }
}

impl TransactionScreen {
    /// Asks the service for `request`, with `options`.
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

    /// Asks the service to run the plan. It asks polkit for the change first, so the screen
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

    /// Takes in what `Commit` answered: the progress of the commit, or the plan again with why
    /// it did not start.
    fn committed(&mut self, pages: &Pages, result: Result<(), Failure>) {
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
                pages.progress(
                    &pages::title(&run.request),
                    &run.summary,
                    &run.tracker,
                    run.planned.as_ref(),
                );
            }
            Err(failure) => {
                let text = match failure {
                    Failure::NotAuthorized => tr!("gui-commit-not-authorized"),
                    other => pages::failure_text(&other),
                };
                run.notices.push((piko_dbus::level::WARNING.to_owned(), text));
                if let Some(planned) = &run.planned {
                    pages.plan(
                        &run.request,
                        planned,
                        &run.summary,
                        &run.notices,
                        run.beyond_updates,
                        run.recursive,
                    );
                }
            }
        }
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

    /// Stops the transaction.
    fn cancel(&mut self, pages: &Pages, sender: &ComponentSender<Self>) {
        let Some(run) = &mut self.run else { return };
        // Once a transaction is cancelled, only its end is shown.
        run.cancelled = true;
        match run.proxy {
            Some(_) => {
                pages.waiting(&tr!("gui-transaction-cancelling"), false);
                self.call(sender, |proxy| async move { proxy.cancel().await });
            }
            // The service has not answered the request yet: the transaction is cancelled as
            // soon as it exists.
            None => pages.waiting(&tr!("gui-transaction-cancelling"), false),
        }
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

    /// Takes in one event of the transaction.
    fn event(
        &mut self,
        pages: &Pages,
        event: Event,
        sender: &ComponentSender<Self>,
        root: &gtk::Box,
    ) {
        let Some(run) = &mut self.run else { return };
        match event {
            Event::Opened(proxy) => {
                let cancelled = run.cancelled;
                let refresh = run.request == Request::Refresh;
                run.proxy = Some(proxy);
                if cancelled {
                    self.call(sender, |proxy| async move { proxy.cancel().await });
                } else if refresh {
                    pages.refresh(self.system.as_deref());
                } else {
                    pages.waiting(&pages::title(&run.request), true);
                    pages.planning();
                }
            }
            Event::Question(question) => pages::ask(&question, root, sender.input_sender()),
            Event::Notice(level, message) => {
                if let Some(message) = &message {
                    run.locked = run.locked.take().or_else(|| lock_path(message));
                }
                let replaced =
                    message.as_ref().is_some_and(|message| message.id() == ALLOW_REMOVAL);
                let text = message.map_or_else(
                    || tr!("gui-transaction-unreadable"),
                    |message| i18n::render(&message),
                );
                if replaced && level == piko_dbus::level::REMEDY {
                    run.cascade_remedies.push(text.clone());
                }
                pages.log(&text);
                run.notices.push((level, text));
            }
            Event::PlanDetails(details) => run.details = Some(details),
            Event::FileConflicts(conflicts, total) => run.conflicts = (conflicts, total),
            Event::RetryWith(options) => run.retry = options,
            Event::Planned(planned) => {
                let at_once = !run.cancelled
                    && plan::applies_at_once(
                        &run.request,
                        run.details.as_ref(),
                        &run.notices,
                        &planned.held,
                    );
                run.beyond_updates = run.request == Request::Upgrade && !at_once;
                run.summary = match run.details.take() {
                    Some(details) => plan::summarize(&details),
                    None => plan::summarize_steps(&planned.steps),
                };
                if !at_once {
                    pages.plan(
                        &run.request,
                        &planned,
                        &run.summary,
                        &run.notices,
                        run.beyond_updates,
                        run.recursive,
                    );
                }
                run.planned = Some(planned);
                if at_once {
                    self.commit(pages, sender);
                }
            }
            Event::Progress(progress) => {
                if run.request == Request::Refresh {
                    pages.refresh_progress(&progress);
                } else {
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
            Event::Finished(outcome) => self.finish(pages, &outcome, sender, root),
            Event::Failed(failure) => self.fail(pages, failure, sender, root),
        }
    }

    /// Ends the transaction with `outcome`.
    fn finish(
        &mut self,
        pages: &Pages,
        outcome: &str,
        sender: &ComponentSender<Self>,
        root: &gtk::Box,
    ) {
        let Some(mut run) = self.run.take() else { return };
        if let Some((request, options)) = self.replan.take()
            && outcome == piko_dbus::outcome::DECLINED
        {
            self.start(pages, request, options, sender);
            return;
        }
        run.tracker.finish();
        let changed = matches!(
            outcome,
            piko_dbus::outcome::COMMITTED
                | piko_dbus::outcome::CANCELLED
                | piko_dbus::outcome::PART_WAY
                | piko_dbus::outcome::INCOMPLETE
        );
        let _ = sender.output(TransactionOutput::Ended { changed });
        if outcome == piko_dbus::outcome::DECLINED {
            pages.idle();
            let _ = sender.output(TransactionOutput::Leave);
            return;
        }
        if outcome == piko_dbus::outcome::REFUSED
            && let Some(path) = &run.locked
        {
            pages.idle();
            pages::locked(Some(path), root, sender.input_sender());
            let _ = sender.output(TransactionOutput::Leave);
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
        if self.cascade {
            run.notices.retain(|(level, text)| {
                level != piko_dbus::level::REMEDY || !run.cascade_remedies.contains(text)
            });
        }
        pages.end(&Outcome {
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
        });
    }

    /// Ends the transaction because the service could not be asked.
    fn fail(
        &mut self,
        pages: &Pages,
        failure: Failure,
        sender: &ComponentSender<Self>,
        root: &gtk::Box,
    ) {
        self.replan = None;
        if self.run.take().is_none() {
            return;
        }
        let _ = sender.output(TransactionOutput::Ended { changed: false });
        if failure == Failure::Busy {
            pages.idle();
            pages::locked(None, root, sender.input_sender());
            let _ = sender.output(TransactionOutput::Leave);
            return;
        }
        pages.failed(&failure);
    }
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
}
