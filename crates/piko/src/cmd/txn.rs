//! The subcommands that can change a system: `install`, `remove` and `report`.

use std::{
    path::{Path, PathBuf},
    process::ExitCode,
};

use alpm_types::{Name, PackageInstallReason};
use piko_db::config::DbUsage;
use piko_db::local::LocalDatabase;
use piko_db::repo::RepoDatabase;
use piko_db::solve::{
    Ambiguity, GroupChoice, GroupTarget, InstallQuestions, PlanNote, Reach, ResolutionNotes,
    SolvableId, Universe,
};
use piko_txn::{
    CacheDirSource, PackageSource, Step, TargetKind, Transaction, TransactionPlan,
    conflict::Overwrite,
    file_target::{self, Targets, Urls},
    journal::{self, Intent},
    session::{
        Catalog, InstallRequest, Left, PrepareFailure, RemovalRefusal, RemovalRequest, Settings,
        UnopenedRepository, prepare_install, prepare_removal,
    },
};

use crate::output::{emit, report as report_error};

/// Writes one frontend line to the transaction log, warning if it cannot be written.
///
/// The counterpart of pacman's `[PACMAN]` lines. It records what the user ran. It also records
/// the two markers a refresh and a sysupgrade put in the log before any transaction starts. A log
/// that
/// cannot be written is a warning here, for the same reason it is one inside a transaction. The
/// command the user asked for still runs. See [`piko_txn::history`].
pub fn note(recording: &piko_txn::history::Recording, message: &str) {
    if let Err(problem) = piko_txn::history::note(recording, message) {
        crate::output::warn(crate::i18n::localized(&problem));
    }
}

/// Writes the `Running '<command line>'` line pacman's frontend logs when a command starts.
pub fn note_running(recording: &piko_txn::history::Recording) {
    note(recording, &format!("Running '{}'", recording.command.as_deref().unwrap_or("piko")));
}

/// The install-side options the user chose for this run, gathered so the entry point keeps a
/// readable signature. What `pacman.conf` decides is in [`Settings`].
#[derive(Clone, Debug, Default)]
pub struct InstallOptions {
    /// `--asdeps`/`--asexplicit`: what install reason each incoming package is recorded with.
    pub reasons: piko_txn::ReasonPolicy,
    /// `--needed`: drop a target already at the version that would be installed, rather than
    /// reinstalling it.
    ///
    /// It governs the named targets only. A dependency is never a reinstall, since piko
    /// installs one only where something needs it. `--sysupgrade` compares versions on its
    /// own, so it is unaffected too.
    pub needed: bool,
    /// `--overwrite` glob patterns, matched against each path.
    pub overwrite: Vec<String>,
    /// `--allow-broken-links`: a package left without a library it needs is a warning.
    pub allow_broken_links: bool,
    /// What the transaction is allowed to run.
    pub side_effects: SideEffects,
    /// Skip the confirmation prompt and proceed as if the user answered yes.
    pub noconfirm: bool,
    /// `piko update`'s `-u`: also upgrade every installed package a repository has moved on
    /// from, `%REPLACES%` pairs included. The `bool` is `--downgrade` (`-Suu`): accept a
    /// repository version older than the installed one.
    pub sysupgrade: Option<bool>,
    /// Download every missing package into the cache without installing anything (`-w`).
    pub download_only: bool,
    /// A signal handler already installed by an earlier step (`update`'s pre-refresh), reused
    /// instead of installing a second one. A second registration would receive every signal
    /// the first one does. `None` when nothing installed one yet. `install` installs its own,
    /// either when it fetches a package URL or, failing that, once its confirmation prompt has
    /// been answered.
    pub pre_cancel: Option<crate::signal::Handoff>,
}

/// The code a transaction runs besides moving files, and where it is recorded.
///
/// The hook directories are [`Settings::hook_dirs`]: `pacman.conf` and `--hookdir` decide them.
///
/// Gathered together because they share a security posture. Both execute programs with piko's
/// privileges inside `--root`, and both are on by default here. A package whose `post_install`
/// did not run is installed but not set up. pacman runs them, so a piko that quietly did not
/// would produce a system that only looks the same.
#[derive(Clone, Debug, Default)]
pub struct SideEffects {
    /// Run each package's `.INSTALL`. `--noscriptlet` turns this off.
    pub scriptlets: bool,
    /// Where the transaction is recorded: the `LogFile` pacman shares, and the history store
    /// beside the database. The default records nothing.
    pub recording: piko_txn::history::Recording,
    /// The command that reports what a stop leaves: see [`report_command`].
    pub report: String,
}

/// Installs packages, as `piko plan` plans them. With `options.sysupgrade` set, this also runs
/// `piko update`'s full-system upgrade.
///
/// A target that names a package **file**, as a path or a URL, is `pacman -U`. It is read before
/// the plan is solved, joins the universe as a candidate, and wins over any repository package of
/// the same name. See [`piko_txn::classify`] for how a target is told apart from a name.
pub fn install(
    root: &Path,
    dbpath: &Path,
    catalog: Catalog<'_>,
    targets: &[String],
    settings: Settings,
    mut options: InstallOptions,
    out: &mut impl std::io::Write,
) -> ExitCode {
    // Built before anything else, so an unusable `CacheDir` list is reported before a plan is
    // solved, not after. It is the plan's download-size oracle and the offline half of the
    // `DownloadingSource` below. That is what keeps "what will be downloaded" and "what is
    // downloaded from" from ever disagreeing.
    let cache = match CacheDirSource::new(settings.cache_dirs.clone()) {
        Ok(cache) => cache,
        Err(error) => {
            report_error(&error);
            return ExitCode::FAILURE;
        }
    };

    // Targets that name a file are read before anything else is planned. The plan cannot be
    // solved without them, since they are candidates no repository carries. A URL is fetched
    // here too, which is why this precedes the confirmation prompt. `alpm_fetch_pkgurl` runs in
    // the same order, ahead of `trans_init` (`upgrade.c`).
    let mut pre_cancel = options.pre_cancel.take();
    let loaded =
        match prepare_file_targets(targets, &cache, &catalog, &settings, &mut pre_cancel, out) {
            Ok(loaded) => loaded,
            Err(code) => return code,
        };
    let file_candidates = loaded.candidates();

    let steplist = crate::progress::StepList::new();
    let resolving = steplist.spinner(&crate::i18n::tr!("txn-resolving"));

    // Every question is asked through `Prompts`, the notes printed through it too, while the
    // "Resolving dependencies" spinner is still running. The order in which they come is
    // `plan_install`'s.
    let mut questions = Prompts {
        steplist: &steplist,
        pre_cancel: &pre_cancel,
        out: &mut *out,
        noconfirm: options.noconfirm,
    };
    let request = InstallRequest {
        needed: options.needed,
        sysupgrade: options.sysupgrade,
        reasons: options.reasons,
        explain: false,
    };
    let prepared =
        prepare_install(catalog, &loaded, &file_candidates, request, &mut questions, &cache);
    // `--noconfirm` takes libalpm's own `use_index = 0` for every provider question: the first
    // candidate in repository priority order. Reported rather than silent, so an unattended
    // run still says a choice was made on its behalf. Unlike `HoldPkg` and `IgnorePkg`, there
    // is no standing instruction in `pacman.conf` for that default to contradict, so it needs
    // no refusal.
    if let Ok(prepared) = &prepared
        && !prepared.plan.defaulted.is_empty()
    {
        steplist.suspend(|| {
            crate::cmd::provider::report_defaults(&prepared.universe, &prepared.plan.defaulted);
        });
    }
    crate::progress::settle_row(&steplist, out, resolving, &crate::i18n::tr!("txn-resolving"));
    let prepared = match prepared {
        Ok(prepared) => prepared,
        Err(failure) => {
            report_prepare_failure(&failure);
            return ExitCode::FAILURE;
        }
    };
    warn_unopened(prepared.unopened);
    let (universe, built) = (&prepared.universe, &prepared.plan.plan);
    let reach = if options.sysupgrade.is_some() { Reach::WholeSystem } else { Reach::NamedTargets };
    crate::cmd::plan::print_notes(&built.notes(universe, reach));

    if built.steps().is_empty() {
        emit!(out, "{}", crate::i18n::tr!("txn-nothing-to-do"));
        return ExitCode::SUCCESS;
    }

    // Blank line separating the settled "Resolving dependencies" row from the step list below.
    emit!(out, "");
    let code = crate::cmd::plan::print_steps(
        universe,
        built,
        crate::cmd::plan::Format::Full,
        &cache,
        None,
        out,
    );
    if code != ExitCode::SUCCESS {
        return code;
    }

    emit!(out, "");
    let prompt = if options.download_only {
        format!("{} ", crate::i18n::tr!("txn-prompt-download"))
    } else {
        format!("{} ", crate::i18n::tr!("txn-prompt-install"))
    };
    // A handler may already be installed: by `update`'s pre-refresh step (`main::sync`), or by
    // `prepare_file_targets` for a package URL it had to fetch. Both happened before this
    // prompt, which is why there is one `pre_cancel` and one branch. Bracketing the prompt in
    // `during_prompt` still kills the process on the first Ctrl+C here. That is exactly what
    // happens when no handler exists yet (the `None` branch). Nothing at the prompt needs a
    // graceful stop.
    let answered = match &pre_cancel {
        Some(handoff) => handoff.mode.during_prompt(|| proceed(out, options.noconfirm, &prompt)),
        None => proceed(out, options.noconfirm, &prompt),
    };
    if !answered {
        return ExitCode::FAILURE;
    }

    // Only from here on can *this* step reach the network. A handler installed earlier would make
    // Ctrl+C at the prompt above require two presses. `pre_cancel` carries an earlier step's
    // registration, so that no signal is answered twice.
    let signals = match pre_cancel {
        Some(handoff) => handoff,
        None => match crate::signal::install_cancel_handler() {
            Ok((cancel, mode)) => crate::signal::Handoff { cancel, mode },
            Err(error) => {
                report_error(&error);
                return ExitCode::FAILURE;
            }
        },
    };

    // Built after the prompt, because it can open the keyring.
    let plan = match prepared.transaction(&settings) {
        Ok(plan) => plan,
        Err(error) => {
            report_error(&error);
            if matches!(error, piko_txn::Error::KeyringUnusable { .. }) {
                crate::i18n::print_note!("txn-siglevel-never-hint");
            }
            return ExitCode::FAILURE;
        }
    };

    // No row at all when nothing needs downloading. That is a removal-only plan, or one whose
    // every candidate is already in a cache directory, since the plan was given `cache` above.
    let rig = crate::progress::download_rig(&steplist, built.download_size());
    // The named files in front of the cache, each from a private copy; see
    // `TransactionPlan::source`. It lives until `run` returns, past the commit.
    let source = match settings.package_source(&plan, signals.cancel.clone(), rig.sink) {
        Ok(source) => source,
        Err(error) => {
            crate::progress::clear_download_rows(rig.row, rig.head);
            report_error(&error);
            return ExitCode::FAILURE;
        }
    };
    report_download_dir(&steplist, source.download_dir());

    let run_settings = RunSettings {
        overwrite: Overwrite::from_patterns(options.overwrite, root),
        allow_broken_links: options.allow_broken_links,
        scriptlets: options.side_effects.scriptlets,
        hook_dirs: settings.hook_dirs,
        patterns: settings.patterns,
        recording: options.side_effects.recording.clone(),
        report: options.side_effects.report,
        check_space: settings.check_space,
        signals: Some(signals.clone()),
        noconfirm: options.noconfirm,
        report_pending: !options.download_only,
        problems_shown: loaded
            .files
            .iter()
            .map(|target| target.candidate().name().to_string())
            .collect(),
    };
    if options.download_only {
        return download_only(
            &source,
            &cache,
            &plan,
            &signals.cancel,
            Progress { steplist: &steplist, download: rig.row, download_head: rig.head },
            out,
        );
    }
    run(
        root,
        dbpath,
        plan,
        &source,
        Progress { steplist: &steplist, download: rig.row, download_head: rig.head },
        run_settings,
        out,
    )
}

/// How `piko install` answers the questions a plan raises: at the terminal, or not at all
/// under `--noconfirm`.
///
/// Every line goes through `StepList::suspend`, since the "Resolving dependencies" spinner is
/// still running: an ordinary `eprintln!` would land inside the row indicatif is redrawing. A
/// prompt is also bracketed in `during_prompt`, the way the "Proceed with installation?"
/// prompt is.
struct Prompts<'a, W: std::io::Write> {
    steplist: &'a crate::progress::StepList,
    pre_cancel: &'a Option<crate::signal::Handoff>,
    out: &'a mut W,
    noconfirm: bool,
}

impl<W: std::io::Write> Prompts<'_, W> {
    /// Runs `ask` with the spinner suspended, and with Ctrl+C killing the process.
    fn prompt<T>(
        steplist: &crate::progress::StepList,
        pre_cancel: &Option<crate::signal::Handoff>,
        ask: impl FnOnce() -> T,
    ) -> T {
        steplist.suspend(|| match pre_cancel {
            Some(handoff) => handoff.mode.during_prompt(ask),
            None => ask(),
        })
    }
}

impl<W: std::io::Write> InstallQuestions for Prompts<'_, W> {
    fn resolved(&mut self, universe: &Universe<'_>, notes: &ResolutionNotes<'_>) {
        let notes = notes.notes(universe);
        if !notes.is_empty() {
            self.steplist.suspend(|| crate::cmd::plan::print_notes(&notes));
        }
    }

    /// `--noconfirm` takes every member without refusing, unlike `HoldPkg` and `IgnorePkg`. A
    /// group name is the command line, not a standing `pacman.conf` directive.
    fn groups(
        &mut self,
        universe: &Universe<'_>,
        groups: &[GroupTarget],
    ) -> Option<Vec<GroupChoice>> {
        if self.noconfirm {
            return None;
        }
        let out = &mut *self.out;
        Some(Self::prompt(self.steplist, self.pre_cancel, || {
            crate::cmd::group::answer(universe, groups, out)
        }))
    }

    fn asks_providers(&self) -> bool {
        !self.noconfirm
    }

    fn provider(
        &mut self,
        universe: &Universe<'_>,
        question: &Ambiguity,
        relation: &str,
    ) -> SolvableId {
        let out = &mut *self.out;
        Self::prompt(self.steplist, self.pre_cancel, || {
            crate::cmd::provider::ask(universe, question, relation, out)
        })
    }

    fn withheld(&mut self, count: usize) {
        self.steplist.suspend(|| {
            crate::cmd::plan::print_notes(&[PlanNote::withheld(count)]);
        });
    }
}

/// Reads every target that names a package file, fetching the ones named by URL.
///
/// # Why this runs before the plan, and therefore before the prompt
///
/// A package file is a candidate the repositories do not carry. Nothing can be solved until
/// its `.PKGINFO` has been read, and a URL cannot be read until it has been fetched. pacman
/// has the same ordering for the same reason. `pacman_upgrade` calls `alpm_fetch_pkgurl` and
/// then `alpm_pkg_load` for every target, all before `trans_init`.
///
/// So a `piko install <url>` downloads before it asks. `cancel` is threaded out through
/// `pre_cancel` rather than kept here. That lets the confirmation prompt later bracket itself in
/// `PromptMode::during_prompt`. Without that, Ctrl+C at the prompt would ask a finished download
/// to stop instead of killing the process. See `crate::signal`.
///
/// # Errors
///
/// Returns the [`ExitCode`] to exit with. Every failure is reported before returning.
fn prepare_file_targets(
    targets: &[String],
    cache: &CacheDirSource,
    catalog: &Catalog<'_>,
    settings: &Settings,
    pre_cancel: &mut Option<crate::signal::Handoff>,
    out: &mut impl std::io::Write,
) -> Result<Targets, ExitCode> {
    let kinds: Vec<TargetKind> = targets.iter().map(|target| piko_txn::classify(target)).collect();
    warn_about_ambiguous_targets(&kinds, catalog);

    // Only now, and only because a URL has to be fetched before the prompt. A plain
    // `piko install ./foo.pkg.tar.zst` reads a local file and installs no handler here. So
    // Ctrl+C at its prompt still kills the process by the OS's default disposition.
    if kinds.iter().any(|kind| matches!(kind, TargetKind::Url(_))) && pre_cancel.is_none() {
        let (cancel, mode) = crate::signal::install_cancel_handler().map_err(|error| {
            report_error(&error);
            ExitCode::FAILURE
        })?;
        *pre_cancel = Some(crate::signal::Handoff { cancel, mode });
    }

    // Set when the "Fetching" line cannot be written. The error the callback returns then only
    // stops the load. Nothing has been fetched yet, so the run ends quietly.
    let mut stopped = false;
    let mut fetch = |url: &str| {
        // Flushed, because `out` is buffered and the download that follows can take minutes.
        let text =
            crate::i18n::tr!("txn-fetching", url = piko_net::without_credentials(url).to_string());
        let line = writeln!(out, "{text}");
        if line.and_then(|()| out.flush()).is_err() {
            stopped = true;
            return Err(piko_txn::Error::Cancelled { completed: 0, total: 0 });
        }
        fetch_package_url(url, cache, settings, pre_cancel)
    };
    let policies = settings.signing.file_policies();
    let loaded = file_target::load_targets(
        &kinds,
        policies,
        &settings.architecture,
        Urls::Fetch(&mut fetch),
        &piko_txn::extract::PackageLimits::default(),
    );
    match loaded {
        Ok(loaded) => {
            report_file_problems(&loaded);
            Ok(loaded)
        }
        Err(_) if stopped => Err(ExitCode::SUCCESS),
        Err(error) => {
            report_error(&error);
            Err(ExitCode::FAILURE)
        }
    }
}

/// Names, for each package file named, what its `.PKGINFO` holds that the install reads past.
///
/// Printed before the plan and its prompt, as libalpm warns when it loads a file. `piko plan`
/// prints the same lines, from the same [`piko_txn::file_target::FileTarget::problems`].
pub(crate) fn report_file_problems(loaded: &piko_txn::file_target::Targets) {
    for target in &loaded.files {
        report_package_problems(target.candidate().name().as_ref(), target.problems());
    }
}

/// Names what one package's `.PKGINFO` holds that the install reads past, one warning a line.
///
/// None of these refuses the package. The key and the reason are bytes the package chose, so
/// [`crate::output::warn`] escapes them.
fn report_package_problems(package: &str, problems: &[piko_txn::pkginfo::Problem]) {
    for problem in problems {
        crate::output::warn(crate::i18n::render(&problem.message_for(package)));
    }
}

/// Downloads one package named by URL, and returns where it landed.
///
/// # Errors
///
/// Whatever [`file_target::fetch_url`] returns.
fn fetch_package_url(
    url: &str,
    cache: &CacheDirSource,
    settings: &Settings,
    pre_cancel: &Option<crate::signal::Handoff>,
) -> piko_txn::Result<PathBuf> {
    // A `Cancel` that no handler will ever request, for the path where no URL forced one to be
    // installed. It cannot happen, because `prepare_file_targets` installs a handler before it
    // calls this. Constructing one is cheaper than making the caller prove it.
    let cancel =
        pre_cancel.as_ref().map_or_else(piko_net::Cancel::new, |handoff| handoff.cancel.clone());
    file_target::fetch_url(
        url,
        cache,
        settings.signing.file_policies().remote,
        settings.downloads.clone(),
        &cancel,
        &|_| {},
    )
}

/// Names a target that could have been read as a package name as well as a path.
///
/// `piko_txn::classify`'s rule 3 resolves the ambiguity by existence on disk. That is right far
/// more often than not, but it is silent. This says so, and only when the other reading is real.
/// The other reading is real when a repository actually carries a package of that literal name.
/// A file whose name no repository knows is not ambiguous at all. Warning about it would be
/// noise on every ordinary `piko install foo-1.0-1-x86_64.pkg.tar.zst`.
fn warn_about_ambiguous_targets(classified: &[TargetKind], catalog: &Catalog<'_>) {
    for spelled in classified.iter().filter_map(TargetKind::ambiguous_name) {
        if catalog.repos.iter().any(|(_, repository)| repository.get_str(spelled).is_some()) {
            crate::i18n::print_warning!("txn-ambiguous-target", name = spelled);
        }
    }
}

/// Reports what the download-directory selection passed over, and whether it created one.
///
/// libalpm logs both at `ALPM_LOG_DEBUG` (`util.c:916`, `:924`). piko has no debug channel,
/// and a configured `CacheDir` silently ignored is exactly the mistake worth naming. Both
/// facts are absent in the ordinary case, so a normal run prints nothing.
///
/// Written through `StepList::suspend`. The download rows are already live by the time this
/// runs, and a bare `eprintln!` would be overdrawn mid-line.
fn report_download_dir(steplist: &crate::progress::StepList, dir: &piko_txn::DownloadDir) {
    let notices = dir.notices();
    if notices.is_empty() {
        return;
    }
    steplist.suspend(|| {
        for notice in &notices {
            crate::output::warn(crate::i18n::render(notice));
        }
    });
}

/// Names what the disk-space estimate could not measure.
///
/// Each of these means part of the estimate is missing. A transaction that passed may have
/// passed on incomplete arithmetic. A path on a filesystem nothing could stat is a path charged
/// to nobody. libalpm logs the same facts as warnings. Silence is the ordinary case.
///
/// Written through `StepList::suspend` for the reason [`report_download_dir`] is.
fn report_space_problems(
    steplist: &crate::progress::StepList,
    problems: &[piko_txn::space::Problem],
) {
    if problems.is_empty() {
        return;
    }
    steplist.suspend(|| {
        for problem in problems {
            crate::output::warn(crate::i18n::localized(problem));
        }
    });
}

/// Downloads every missing package `plan` installs into the cache, installing nothing: a CLI
/// wrapper around [`piko_txn::download_only_with`].
///
/// It prints nothing per package. It shows the two rows an install shows for the same work, through
/// the same [`crate::progress::VerifyDriver`].
fn download_only(
    source: &dyn PackageSource,
    cache: &CacheDirSource,
    plan: &TransactionPlan,
    cancel: &piko_net::Cancel,
    progress: Progress<'_>,
    out: &mut impl std::io::Write,
) -> ExitCode {
    let total = plan.steps().iter().filter(|step| matches!(step, Step::Install { .. })).count();
    let mut driver = crate::progress::VerifyDriver::new(
        progress.steplist,
        &mut *out,
        progress.download,
        progress.download_head,
    );
    let mut checked = 0_usize;
    let result = piko_txn::download_only_with(source, cache, plan, cancel, |_outcome| {
        checked = checked.saturating_add(1);
        driver.handle(piko_txn::progress::VerifyEvent::SignatureChecked { index: checked, total });
    });
    // Closes whatever row is still open, on success and on failure alike.
    driver.finish();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            report_error(&error);
            // A download reads no journal, so no remedy names the command that reports one.
            report_remedies(&error, "piko report");
            ExitCode::FAILURE
        }
    }
}

/// Writes a line to `out`, translating a broken pipe into a clean stop and any other write
/// failure into a reported one.
///
/// The `Result`-returning equivalent of [`crate::output::emit`]. It exists for a function that
/// cannot use that macro because it returns `Result<_, ExitCode>`, not `ExitCode` itself.
fn emit_line(out: &mut impl std::io::Write, line: &str) -> Result<(), ExitCode> {
    if let Err(error) = writeln!(out, "{line}") {
        if error.kind() == std::io::ErrorKind::BrokenPipe {
            return Err(ExitCode::SUCCESS);
        }
        crate::i18n::print_error!("cli-write-failed", error = error.to_string());
        return Err(ExitCode::FAILURE);
    }
    Ok(())
}

/// Prints `prompt` and waits for a yes/no answer, matching pacman's own default-yes prompt.
///
/// A thin name for [`crate::output::confirm`] with pacman's `yesno` preset. This lets the
/// transaction prompts read as what they are. It also keeps the `HoldPkg` guard's `noyes` preset
/// visible as the exception it is.
fn confirm(out: &mut impl std::io::Write, prompt: &str) -> bool {
    crate::output::confirm(out, prompt, true)
}

/// Whether the transaction should proceed: `true` outright under `--noconfirm`, otherwise
/// `confirm`'s answer.
///
/// A caller that gets `false` ends with [`ExitCode::FAILURE`], as pacman does. A script must not
/// take a declined transaction for a completed one.
///
/// [`crate::output::confirm`] flushes `out` before it writes the prompt. That flush ordinarily
/// guarantees the plan already printed there is visible before anything past this point runs.
/// `--noconfirm` skips calling it entirely, and skips that flush along with it. So the explicit
/// flush here is what `--noconfirm` relies on. Without it the plan sits in `out`'s buffer,
/// invisible once downloading or installing prints to a different stream. `indicatif`'s rows are
/// on stderr. The plan's own last line would then appear only once that other stream flushed
/// `out` for an unrelated reason.
pub(super) fn proceed(out: &mut impl std::io::Write, noconfirm: bool, prompt: &str) -> bool {
    if noconfirm {
        let _ = out.flush();
        return true;
    }
    confirm(out, prompt)
}

/// The removal-side options the user chose for this run, gathered so the entry point keeps a
/// readable signature. What `pacman.conf` decides is in [`Settings`].
#[derive(Clone, Debug, Default)]
pub struct RemoveOptions {
    /// Do not create `.pacsave` files for modified configuration files (`-n`).
    pub no_save: bool,
    /// Also remove dependencies that nothing needs any more (`-s`).
    pub recursive: bool,
    /// Remove dependents too, instead of refusing (`-c`).
    pub cascade: bool,
    /// Remove exactly what was named, checking nothing (`--nodeps`).
    pub nodeps: bool,
    /// Skip the confirmation prompt and proceed as if the user answered yes.
    pub noconfirm: bool,
}

/// Removes installed packages from a root, and whatever the removal implies.
///
/// The set of packages is decided by the same planner `piko plan -R` prints. So what that
/// command shows is what this command does. See [`crate::cmd::removal`].
pub fn remove(
    root: &Path,
    dbpath: &Path,
    entries: &[String],
    settings: Settings,
    options: RemoveOptions,
    side_effects: SideEffects,
    out: &mut impl std::io::Write,
) -> ExitCode {
    let source = match CacheDirSource::new(settings.cache_dirs) {
        Ok(source) => source,
        Err(error) => {
            report_error(&error);
            return ExitCode::FAILURE;
        }
    };

    let local = match piko_db::local::LocalDatabase::open(dbpath.join("local")) {
        Ok(local) => local,
        Err(error) => {
            report_error(&error);
            return ExitCode::FAILURE;
        }
    };

    let steplist = crate::progress::StepList::new();
    let confirmed =
        confirmed_removal(&steplist, &local, entries, &options, &settings.hold_pkg, out);
    let plan = match confirmed {
        Ok(plan) => plan,
        Err(code) => return code,
    };

    // After the prompts, so Ctrl+C at one of them still ends the process at once. From here a
    // signal stops the removal between two steps. At its default action, a hangup from a closed
    // terminal would end the process in the middle of a package, and leave `db.lck` behind.
    // Nothing is installed for a plan with no step, which commits nothing.
    let signals = if plan.steps().is_empty() {
        None
    } else {
        match crate::signal::install_cancel_handler() {
            Ok((cancel, mode)) => Some(crate::signal::Handoff { cancel, mode }),
            Err(error) => {
                report_error(&error);
                return ExitCode::FAILURE;
            }
        }
    };

    // `--overwrite` is install-side: a removal writes no file. A removal plan checks no
    // signature, because it installs no package. Scriptlets and hooks are not install-side.
    // `pre_remove` and `post_remove` exist, and `Operation = Remove` is a hook trigger.
    let run_settings = RunSettings {
        scriptlets: side_effects.scriptlets,
        hook_dirs: settings.hook_dirs,
        // `NoUpgrade` is not install-only. `should_skip_file` (`remove.c:592`) consults it
        // before deleting, so a file the user told piko never to touch survives a removal.
        patterns: settings.patterns,
        recording: side_effects.recording,
        report: side_effects.report,
        // A removal writes no file, but it does save modified configuration files.
        report_pending: true,
        signals,
        noconfirm: options.noconfirm,
        ..RunSettings::default()
    };
    run(
        root,
        dbpath,
        plan,
        &source,
        Progress { steplist: &steplist, download: None, download_head: None },
        run_settings,
        out,
    )
}

/// Plans the removal through [`piko_txn::session::prepare_removal`], shows what it will take
/// away, and asks before it takes it.
///
/// `--nodeps` (pacman's `-Rdd`) solves nothing, so there is no solved plan to show for it. It
/// prints the plain list of entries instead of a full [`crate::cmd::plan::print_steps`]
/// rendering.
fn confirmed_removal(
    steplist: &crate::progress::StepList,
    local: &piko_db::local::LocalDatabase,
    entries: &[String],
    options: &RemoveOptions,
    hold_pkg: &[String],
    out: &mut impl std::io::Write,
) -> Result<TransactionPlan, ExitCode> {
    let request = RemovalRequest {
        recursive: options.recursive,
        cascade: options.cascade,
        nodeps: options.nodeps,
        no_save: options.no_save,
        explain: false,
    };
    // `--nodeps` solves nothing, so it shows no "Resolving dependencies" row.
    let resolving = (!options.nodeps).then(|| steplist.spinner(&crate::i18n::tr!("txn-resolving")));
    let prepared = prepare_removal(local, entries, request, hold_pkg);
    if let Some(row) = resolving {
        crate::progress::settle_row(steplist, out, row, &crate::i18n::tr!("txn-resolving"));
    }
    let prepared = match prepared {
        Ok(prepared) => prepared,
        Err(failure) => {
            report_prepare_failure(&failure);
            return Err(ExitCode::FAILURE);
        }
    };

    // Before the outcome either way: a refusal can name packages the user never typed.
    crate::cmd::plan::print_expansions(&prepared.expansions);
    let removable = match prepared.outcome {
        Ok(removable) => removable,
        Err(refusal) => {
            report_removal_refusal(&refusal);
            return Err(ExitCode::FAILURE);
        }
    };
    if let Some(solved) = &removable.solved {
        let notes = solved.plan.notes(&solved.universe, Reach::NamedTargets);
        crate::cmd::plan::print_notes(&notes);
    }

    // Before the step list is printed, and whatever the flags select: see `hold_allows`.
    if !crate::cmd::removal::hold_allows(&removable.held, options.noconfirm, out) {
        return Err(ExitCode::FAILURE);
    }

    match &removable.solved {
        Some(solved) => {
            if removable.transaction.steps().is_empty() {
                return Ok(removable.transaction);
            }
            // Blank line separating the settled "Resolving dependencies" row from the step list.
            emit_line(out, "")?;
            let code = crate::cmd::plan::print_steps(
                &solved.universe,
                &solved.plan,
                crate::cmd::plan::Format::Full,
                // A removal downloads nothing.
                &piko_db::solve::NoCache,
                None,
                out,
            );
            if code != ExitCode::SUCCESS {
                return Err(code);
            }
            emit_line(out, "")?;
        }
        None => {
            let steps = removable.transaction.steps();
            emit_line(out, &crate::i18n::tr!("txn-removing-packages", count = steps.len()))?;
            for step in steps {
                if let Step::Remove { entry, .. } = step {
                    emit_line(out, &format!("  {}", entry.as_str()))?;
                }
            }
        }
    }
    if !proceed(out, options.noconfirm, &format!("{} ", crate::i18n::tr!("txn-prompt-remove"))) {
        return Err(ExitCode::FAILURE);
    }
    Ok(removable.transaction)
}

pub(crate) fn report_prepare_failure(failure: &PrepareFailure) {
    match failure {
        PrepareFailure::Universe(error) => report_error(error),
        PrepareFailure::Install(failure) => crate::cmd::plan::report_install_failure(failure),
        PrepareFailure::Expansion(failure) => crate::cmd::plan::report_expansion_failure(failure),
        PrepareFailure::FormerState(diagnosis) => {
            crate::cmd::plan::print_explanation(diagnosis);
            if !diagnosis.gave_up() {
                let reason = crate::i18n::render(&piko_i18n::Message::new("txn-undo-former-state"));
                eprintln!("{}", crate::i18n::note(&reason));
            }
        }
        PrepareFailure::Repositories(_) => {
            let refusal = failure.refusal();
            eprintln!("{}", crate::i18n::error(&crate::i18n::render(&refusal.summary)));
            for fact in &refusal.facts {
                eprintln!("  {}", piko_db::printable_lines(&crate::i18n::render(fact)));
            }
            for remedy in &refusal.remedies {
                eprintln!("{}", crate::i18n::render(remedy));
            }
        }
        // A failure this frontend does not know yet.
        other => crate::i18n::print_error!("cli-unknown-failure", failure = format!("{other:?}")),
    }
}

/// Warns about each repository the plan does without, because its database cannot be used.
pub(crate) fn warn_unopened(unopened: &[UnopenedRepository]) {
    for repository in unopened {
        crate::output::warn(crate::i18n::localized(repository));
    }
}

pub(crate) fn report_removal_refusal(refusal: &RemovalRefusal) {
    match refusal {
        RemovalRefusal::Planned(failure) => crate::cmd::removal::report(failure),
        RemovalRefusal::Named(failure) => {
            eprintln!("{}", crate::i18n::error(&crate::i18n::localized(failure)));
        }
        RemovalRefusal::Transaction(error) => {
            report_error(error);
            if matches!(error, piko_txn::Error::NotARemoval) {
                crate::i18n::print_note!("txn-not-a-removal");
            }
        }
        // A failure this frontend does not know yet.
        other => crate::i18n::print_error!("cli-unknown-failure", failure = format!("{other:?}")),
    }
    // Whether the cascade can help is the library's answer, the one the service sends too.
    if refusal.refusal().cascade {
        crate::i18n::print_note!("removal-cascade-hint");
    }
}

/// How a transaction is configured, apart from what it does.
#[derive(Debug, Default)]
pub(super) struct RunSettings {
    /// Which paths are released from file-conflict detection.
    pub(super) overwrite: Overwrite,
    /// Whether a package left without a library it needs is a warning. A removal and an undo are
    /// never refused for one, whatever this says.
    pub(super) allow_broken_links: bool,
    pub(super) scriptlets: bool,
    /// The `HookDir`s the hooks to run before and after are read from.
    ///
    /// The directories, not an already-collected `Hooks`. The set of hook files is read once
    /// per phase, inside the transaction. See `piko_txn::Transaction::hook_dirs`.
    pub(super) hook_dirs: Vec<PathBuf>,
    /// `NoExtract`/`NoUpgrade`, obeyed by extraction, by removal, and by the hook triggers.
    pub(super) patterns: piko_txn::Patterns,
    pub(super) recording: piko_txn::history::Recording,
    /// `pacman.conf`'s `CheckSpace`. Always `false` for a removal: a removal only frees space,
    /// and libalpm runs no check for one either.
    pub(super) check_space: bool,
    /// The signal handler of this run. The flag it raises is read once between verification and
    /// the commit, and by the commit before each step.
    ///
    /// [`piko_txn::session::execute`] holds the first check, and explains it. This is `None`
    /// for a transaction with no handler installed: a removal whose plan has no step.
    pub(super) signals: Option<crate::signal::Handoff>,
    /// Ask nothing: the services to restart are named with the command that does it.
    pub(super) noconfirm: bool,
    /// Whether a finished commit names the configuration files it left behind.
    ///
    /// False for `-w`, which commits nothing and so leaves none.
    pub(super) report_pending: bool,
    /// The packages whose `.PKGINFO` problems were shown before the prompt, by `pkgname`: the
    /// named files. `verify` reads every package again, and these are not named twice.
    pub(super) problems_shown: Vec<String>,
    /// [`SideEffects::report`].
    pub(super) report: String,
}

/// The live step list `run` drives, bundled so its own parameter count stays under clippy's
/// `too_many_arguments`. See `piko_net::refresh`'s `Target`/`Controls` for the same pattern.
pub(super) struct Progress<'a> {
    pub(super) steplist: &'a crate::progress::StepList,
    /// The row [`crate::progress::download_sink`] drives live. Finished right after
    /// `verify_with_progress` returns, since that is the only phase that can still report a
    /// download event. `install` passes one; `remove` (which never downloads) passes `None`.
    pub(super) download: Option<crate::progress::Row>,
    /// The row naming in-flight downloads, above `download`. Cleared, not just finished, once
    /// `verify_with_progress` moves past the download phase (see
    /// [`crate::progress::VerifyDriver::finish_download`]).
    pub(super) download_head: Option<crate::progress::Row>,
}

impl Progress<'_> {
    /// Clears both download rows. A run that stops before anything is fetched calls this.
    /// See [`crate::progress::clear_download_rows`].
    fn clear_downloads(&mut self) {
        crate::progress::clear_download_rows(self.download.take(), self.download_head.take());
    }
}

/// Drives one transaction from planning to report, through [`piko_txn::session::execute`].
///
/// This configures the transaction, renders what `execute` reports, and names what a stop left
/// on disk. The lock, the order of the phases and the last cancel check are `execute`'s.
pub(super) fn run(
    root: &Path,
    dbpath: &Path,
    plan: TransactionPlan,
    source: &dyn PackageSource,
    mut progress: Progress<'_>,
    settings: RunSettings,
    out: &mut impl std::io::Write,
) -> ExitCode {
    // `install` opens its download rows before it knows whether this function downloads
    // anything. Those rows tick until `VerifyDriver` takes them over. So a refusal clears them
    // first, for two reasons. A live row redraws over a bare `eprintln!` mid-line. And a row left
    // ticking on a stopped run still claims a download that never starts. `remove` passes no
    // rows, so the call costs it nothing.
    if plan.steps().is_empty() {
        progress.clear_downloads();
        emit!(out, "{}", crate::i18n::tr!("txn-nothing-to-do"));
        return ExitCode::SUCCESS;
    }

    let report_command = settings.report;
    let transaction = Transaction::from_plan(root, dbpath, plan)
        .overwrite(settings.overwrite)
        .allow_broken_links(settings.allow_broken_links)
        .scriptlets(settings.scriptlets)
        .hook_dirs(settings.hook_dirs)
        .patterns(settings.patterns)
        .recording(settings.recording)
        .check_space(settings.check_space);
    // The commit and `execute` read the same flag: the commit between two steps, `execute`
    // once between verification and the journal. `Cancel` is a cheap handle.
    let transaction = match &settings.signals {
        Some(signals) => transaction.cancel(signals.cancel.clone()),
        None => transaction,
    };

    let mut display = Display {
        steplist: progress.steplist,
        phase: Phase::Waiting {
            out: &mut *out,
            download: progress.download.take(),
            download_head: progress.download_head.take(),
        },
        problems_shown: &settings.problems_shown,
    };
    let executed = piko_txn::session::execute(transaction, source, &mut display);
    // Closes whatever row is still open, on success and on failure alike.
    display.finish();

    let (code, report) = match executed.outcome {
        Ok(report) => {
            report_side_effects(&report);
            (ExitCode::SUCCESS, Some(report))
        }
        Err(stopped) if stopped.left == Left::Refused => {
            report_refusal(&stopped.error, root, &report_command);
            (ExitCode::FAILURE, None)
        }
        Err(stopped) => {
            // The steps that ran are not run again, so what they left is said now. The error
            // comes last, where the user looks for it.
            report_side_effects(&stopped.report);
            report_error(&stopped.error);
            if let Some(note) = stop_note(&stopped.error, stopped.left, &report_command) {
                eprintln!("{note}");
            }
            (ExitCode::FAILURE, Some(stopped.report))
        }
    };
    // libalpm warns too, and still returns the command's own result (`handle.c:171`).
    if let Some(error) = executed.lock_not_removed {
        let path = dbpath.join(piko_db_write::LOCK_FILE);
        crate::output::warn(crate::cmd::lock_warning(&path, &error));
    }
    // What is on disk is already final, and this reads only the report.
    if let Some(report) = report.filter(|_| settings.report_pending) {
        crate::cmd::merge::report_pending(root, &report, out);
        report_restart(&report, out);
        offer_restart_of_services(&report, settings.signals, settings.noconfirm, root, out);
    }
    code
}

/// Offers to restart the services that still run old versions, see [`crate::cmd::services`].
///
/// Nothing is asked of a user who pressed Ctrl+C during the last step. A signal ends the process
/// at once at the prompt, and while the services restart: systemd goes on with that alone.
fn offer_restart_of_services(
    report: &piko_txn::Report,
    signals: Option<crate::signal::Handoff>,
    noconfirm: bool,
    root: &Path,
    out: &mut impl std::io::Write,
) {
    use crate::cmd::services::{Mode, offer};

    let interrupted = signals.as_ref().is_some_and(|signals| signals.cancel.is_requested());
    let mode = if noconfirm || interrupted { Mode::Show } else { Mode::Ask };
    match signals {
        Some(signals) => signals.mode.during_prompt(|| offer(&report.stale, mode, root, out)),
        None => offer(&report.stale, mode, root, out),
    }
}

/// Advises a restart when the transaction installed a package the running system keeps in
/// memory, as [`piko_txn::Report::restart_advised`] names them. A report, like the files left to
/// merge: printed whatever the flags say, and it never changes the exit code.
fn report_restart(report: &piko_txn::Report, out: &mut impl std::io::Write) {
    if report.restart_advised.is_empty() {
        return;
    }
    let names: Vec<String> =
        report.restart_advised.iter().map(|name| piko_db::printable(name)).collect();
    let line = crate::i18n::tr!("txn-restart-advised", packages = names.join(", "));
    let _ = writeln!(out, "\n{line}");
    let _ = out.flush();
}

/// Renders a running [`piko_txn::session::execute`] on the live step list.
///
/// One writer serves the three phases in turn. Each driver takes it when its phase starts, and
/// gives it back when the phase ends.
struct Display<'a, W> {
    steplist: &'a crate::progress::StepList,
    phase: Phase<'a, W>,
    /// The packages whose `.PKGINFO` problems were shown before the prompt.
    problems_shown: &'a [String],
}

/// Which driver [`Display`] runs now.
enum Phase<'a, W> {
    /// Waiting for `db.lck`. The download rows `install` opened are still live.
    Waiting {
        out: &'a mut W,
        download: Option<crate::progress::Row>,
        download_head: Option<crate::progress::Row>,
    },
    Verifying(crate::progress::VerifyDriver<'a, W>),
    Committing(crate::progress::CommitDriver<'a, W>),
    /// Held only while one phase is replaced by the next.
    Switching,
}

impl<W: std::io::Write> Display<'_, W> {
    /// Closes whatever row the current phase still has open.
    fn finish(self) {
        match self.phase {
            // The lock was refused, so nothing was downloaded.
            Phase::Waiting { download, download_head, .. } => {
                crate::progress::clear_download_rows(download, download_head);
            }
            Phase::Verifying(driver) => {
                driver.finish();
            }
            Phase::Committing(driver) => {
                driver.finish();
            }
            Phase::Switching => {}
        }
    }
}

impl<W: std::io::Write> piko_txn::session::Observer for Display<'_, W> {
    fn locked(&mut self) {
        if let Phase::Waiting { out, download, download_head } =
            std::mem::replace(&mut self.phase, Phase::Switching)
        {
            self.phase = Phase::Verifying(crate::progress::VerifyDriver::new(
                self.steplist,
                out,
                download,
                download_head,
            ));
        }
    }

    fn verify(&mut self, event: piko_txn::progress::VerifyEvent) {
        if let Phase::Verifying(driver) = &mut self.phase {
            driver.handle(event);
        }
    }

    fn verified(&mut self, transaction: &Transaction<piko_txn::Verified<'_>>) {
        let Phase::Verifying(driver) = std::mem::replace(&mut self.phase, Phase::Switching) else {
            return;
        };
        let out = driver.finish();
        report_space_problems(self.steplist, transaction.space_problems());
        let broken = transaction.link_problems();
        if !broken.is_empty() {
            self.steplist.suspend(|| {
                for problem in broken {
                    crate::output::warn(crate::i18n::localized(problem));
                }
            });
        }
        let shown = self.problems_shown;
        self.steplist.suspend(|| {
            for (package, problems) in transaction.package_problems() {
                if !shown.iter().any(|name| name == package) {
                    report_package_problems(package, &problems);
                }
            }
        });
        crate::signal::commit_started();
        self.phase = Phase::Committing(crate::progress::CommitDriver::new(self.steplist, out));
    }

    fn commit(&mut self, event: piko_txn::progress::Event<'_>) {
        if let Phase::Committing(driver) = &mut self.phase {
            driver.handle(event);
        }
    }
}

/// The line printed after a commit that failed, telling the user what the failure left.
///
/// `left` is what [`piko_txn::session::execute`] found on disk after the stop, and `command` is the
/// one that reports it.
fn stop_note(error: &piko_txn::Error, left: Left, command: &str) -> Option<String> {
    match (error, left) {
        // A hook that aborted the run explains itself through the error, which already
        // carries what it printed. See `Error::HookAborted`. It never leaves a journal.
        (piko_txn::Error::HookAborted { .. }, _) => None,
        // A refusal is reported by `report_refusal`, and changed nothing.
        (_, Left::Refused) => None,
        (_, Left::Unchanged) => Some(crate::i18n::note(&crate::i18n::tr!("txn-nothing-changed"))),
        // The user requested this stop, so it is not reported as a breakage.
        (_, Left::Cancelled) => {
            Some(crate::i18n::note(&crate::i18n::tr!("txn-cancelled-recorded", command = command)))
        }
        (_, Left::PartWay) => {
            Some(crate::i18n::error(&crate::i18n::tr!("txn-stopped-part-way", command = command)))
        }
    }
}

/// Reports an error that refused a transaction before it changed anything.
///
/// A journal left by a previous run is refused by `Transaction::verify`, and again by `stage`.
/// Either way the user is sent to `command`, which prints what that run did.
fn report_refusal(error: &piko_txn::Error, root: &Path, command: &str) {
    report_error(error);
    report_remedies(error, command);
    if let piko_txn::Error::FileConflicts { conflicts } = error
        && let Some(options) = overwrite_options(conflicts, root)
    {
        crate::i18n::print_note!("txn-overwrite-hint", options = options);
    }
    if matches!(error, piko_txn::Error::BrokenLinks { .. }) {
        crate::i18n::print_note!("txn-broken-links-hint");
    }
}

/// Prints what the user can do about `error`, one remedy on each line.
fn report_remedies(error: &piko_txn::Error, command: &str) {
    for remedy in error.remedies() {
        eprintln!("{}", remedy_text(&remedy, command));
    }
}

/// What `remedy` says on this command line: the one that names `piko report` names `command`, and
/// any other is rendered as it is.
pub(super) fn remedy_text(remedy: &piko_i18n::Message, command: &str) -> String {
    if remedy.id() == "txn-remedy-unfinished" {
        return crate::i18n::tr!("txn-unfinished-before", command = command);
    }
    crate::i18n::render(remedy)
}

/// How many files [`overwrite_options`] names. A package that collides on more of them is worth
/// a look before a flag, and the error itself lists no more than this.
const OVERWRITE_OFFERED: usize = 10;

/// The `--overwrite` options that release exactly the files `conflicts` names, for the user to
/// copy: `--overwrite /usr/bin/foo`, the full path under `root`. Each option names one file, so a run with them overwrites
/// nothing the user did not see listed.
///
/// `None` when the same command with them would be refused again, because one path is not
/// releasable. Also `None` when there are more than [`OVERWRITE_OFFERED`] files, and when a path
/// holds a character that a terminal must not receive: the escaped path names another file.
fn overwrite_options(
    conflicts: &[piko_txn::conflict::FileConflict],
    root: &Path,
) -> Option<String> {
    let paths = conflicts
        .iter()
        .map(|conflict| {
            let path = root.join(&conflict.path).into_os_string().into_string().ok()?;
            (conflict.blocker.is_releasable() && piko_db::printable(&path) == path).then_some(path)
        })
        .collect::<Option<Vec<_>>>()?;
    let patterns = Overwrite::exact_patterns(paths.iter().map(String::as_str));
    if patterns.is_empty() || patterns.len() > OVERWRITE_OFFERED {
        return None;
    }
    let options: Vec<String> =
        patterns.iter().map(|pattern| format!("--overwrite {}", shell_word(pattern))).collect();
    Some(options.join(" "))
}

/// Prints what the scriptlets and hooks did that could not have been known until the whole
/// transaction finished: each scriptlet that failed, then [`piko_txn::Report::warnings`].
///
/// Their output text itself is not here. `CommitDriver` already streamed it live, line by
/// line, through [`piko_txn::progress::Event`] as each scriptlet/hook ran (see
/// `crate::progress`).
///
/// Failures are printed but do not change the exit code, because they do not change the outcome.
/// libalpm discards a scriptlet's status entirely. And a hook only stops a transaction through
/// `AbortOnFail`, which arrives as an error rather than through here.
fn report_side_effects(report: &piko_txn::Report) {
    for run in report.scriptlets.iter().filter(|run| !run.outcome.succeeded()) {
        crate::i18n::print_warning!(
            "txn-scriptlet-failed",
            package = run.package.to_string(),
            kind = run.kind.as_str(),
            outcome = run.outcome.describe().to_string()
        );
    }
    for warning in report.warnings() {
        crate::output::warn(crate::i18n::render(&warning));
    }
    for note in [report.modules_note(), report.stale_note()].into_iter().flatten() {
        eprintln!("{}", crate::i18n::note(&crate::i18n::render(&note)));
    }
}

/// Reports an unfinished transaction, if the database records one, and the commands that
/// finish it.
///
/// Read-only. It describes; it does not repair. There is nothing to roll back to. See the
/// note on atomicity in [`piko_txn::journal`]. What is left to do is decided by
/// [`journal::Record::recovery`]. This function only spells it as command lines.
///
/// `flags` holds the `--config` and the `--dbpath` the user gave. The commands repeat them, so
/// they act on the database this report read. `hook_dirs` is the configured `HookDir` list, and
/// `cache_dirs` holds the files of the packages to install again. `open_repositories` is called
/// only when a package is to install by name.
pub fn report(
    dbpath: &Path,
    flags: GlobalFlags<'_>,
    hook_dirs: &[PathBuf],
    cache_dirs: &[PathBuf],
    open_repositories: impl FnOnce() -> Vec<(DbUsage, RepoDatabase)>,
    out: &mut impl std::io::Write,
) -> ExitCode {
    // `join` normalizes a `dbpath` the caller spelled with a trailing separator, which a
    // formatted "{dbpath}/piko-journal" would print as a doubled slash.
    let journal_path = dbpath.join(journal::JOURNAL_FILE);
    let leftovers = Leftovers::find(dbpath, &journal_path);
    let record = match journal::read(dbpath) {
        Ok(Some(record)) => record,
        Ok(None) => {
            emit!(out, "{}", crate::i18n::tr!("report-none"));
            return ExitCode::SUCCESS;
        }
        Err(piko_txn::Error::JournalUnreadable { reason, .. }) => {
            // The journal is there, so a previous run did not finish. What it did is unknown,
            // so no command can finish it. Removing the journal is the only way to run a
            // transaction again, and only the user can decide that it is safe.
            emit!(out, "{}", crate::i18n::tr!("report-unreadable"));
            emit!(
                out,
                "  {}",
                crate::i18n::tr!("report-journal", path = journal_path.display().to_string())
            );
            let reason = piko_db::printable_lines(&reason.to_string());
            emit!(out, "  {}", crate::i18n::tr!("report-reason", reason = reason));
            emit!(out, "");
            emit!(out, "{}", crate::i18n::tr!("report-unreadable-help"));
            for line in leftovers.lock_note() {
                emit!(out, "{line}");
            }
            emit!(out, "{}", leftovers.then_remove());
            for command in leftovers.commands() {
                emit!(out, "  {command}");
            }
            return ExitCode::FAILURE;
        }
        Err(error) => {
            report_error(&error);
            return ExitCode::FAILURE;
        }
    };

    if !record.begun {
        emit!(out, "{}", crate::i18n::tr!("report-never-started"));
        for line in leftovers.lock_note() {
            emit!(out, "{line}");
        }
        emit!(out, "{}", crate::i18n::tr!("report-remove-journal"));
        for command in leftovers.commands() {
            emit!(out, "  {command}");
        }
        return ExitCode::SUCCESS;
    }

    emit!(out, "{}", crate::i18n::tr!("report-interrupted"));
    emit!(out, "  {}", crate::i18n::tr!("report-root", path = record.root.display().to_string()));
    emit!(
        out,
        "  {}",
        crate::i18n::tr!("report-dbpath", path = record.dbpath.display().to_string())
    );
    let progress = crate::i18n::tr!(
        "report-progress",
        completed = record.completed.len(),
        total = record.steps.len()
    );
    emit!(out, "  {progress}");

    let outstanding = record.outstanding();
    if outstanding.is_empty() {
        emit!(out, "{}", crate::i18n::tr!("report-all-completed"));
    } else {
        emit!(out, "{}", crate::i18n::tr!("report-not-applied"));
        for intent in outstanding {
            match intent {
                Intent::Install { package, .. } => {
                    emit!(
                        out,
                        "  {}",
                        crate::i18n::tr!("report-install", package = package.to_string())
                    );
                }
                Intent::Remove { entry } => {
                    emit!(
                        out,
                        "  {}",
                        crate::i18n::tr!("report-remove", package = entry.to_string())
                    );
                }
                Intent::Unreadable { line } => emit!(out, "  {}", piko_db::printable(line)),
            }
        }
    }

    emit!(out, "");
    let local = match LocalDatabase::open(dbpath.join("local")) {
        Ok(local) => local,
        Err(error) => {
            // Without the database, piko cannot tell which removals are still to do. The
            // journal can still go, and the operation can be run again by hand.
            report_error(&error);
            for line in leftovers.lock_note() {
                emit!(out, "{line}");
            }
            emit!(out, "{}", crate::i18n::tr!("report-remove-first"));
            for command in leftovers.commands() {
                emit!(out, "  {command}");
            }
            emit!(out, "{}", crate::i18n::tr!("report-run-again"));
            return ExitCode::FAILURE;
        }
    };
    let recovery = record.recovery(&local);
    let missed =
        record.missed_hooks(&local, &piko_txn::hook::directories(&record.root, hook_dirs, &[]));

    for line in leftovers.lock_note() {
        emit!(out, "{line}");
    }
    let undoes = record.undoes.is_some();
    let commands = if undoes {
        emit!(out, "{}", crate::i18n::tr!("report-finish-undo"));
        undo_commands(&record, &missed.packages, cache_dirs, flags, &leftovers)
    } else {
        let installs = [&recovery.interrupted, &recovery.install, &missed.packages];
        let repositories = if installs.iter().all(|targets| targets.is_empty()) {
            Vec::new()
        } else {
            open_repositories()
        };
        let target = |name: &Name| {
            record.file_to_reinstall(name, cache_dirs, &repositories).map_or_else(
                || name.to_string(),
                |file| shell_word(&file.to_string_lossy()).into_owned(),
            )
        };
        emit!(out, "{}", crate::i18n::tr!("report-finish"));
        recovery_commands(&recovery, &missed.packages, &target, &record.root, flags, &leftovers)
    };
    for command in commands {
        emit!(out, "  {command}");
    }
    if undoes && !recovery.interrupted.is_empty() {
        emit!(out, "");
        emit!(out, "{}", crate::i18n::tr!("report-cut-undo"));
    } else if !recovery.interrupted.is_empty() {
        emit!(out, "");
        emit!(out, "{}", crate::i18n::tr!("report-cut-installs"));
    }
    if !missed.hooks.is_empty() {
        emit!(out, "");
        emit!(out, "{}", crate::i18n::tr!("report-missed-hooks"));
        for hook in &missed.hooks {
            emit!(out, "  {}", piko_db::printable(hook));
        }
    }
    if !recovery.unreadable.is_empty() {
        emit!(out, "");
        emit!(out, "{}", crate::i18n::tr!("report-unreadable-steps"));
        for step in &recovery.unreadable {
            emit!(out, "  {}", piko_db::printable(step));
        }
    }
    ExitCode::SUCCESS
}

/// The global flags a printed command repeats, so it reads the configuration and the database
/// the command that printed it read.
#[derive(Clone, Copy, Debug, Default)]
pub struct GlobalFlags<'a> {
    /// `--config`, when it names another file than the default one.
    pub config: Option<&'a Path>,
    /// `--dbpath`, when the command line gave one.
    pub dbpath: Option<&'a Path>,
}

/// The files that must go before piko can run a transaction again: `db.lck`, when it is there,
/// and the journal.
///
/// A killed run leaves `db.lck`, as a killed pacman does, and every piko command that writes
/// then fails. A running piko or pacman holds it too, so it is removed only when neither runs.
/// The lock is tested by name only, and nothing reads it.
struct Leftovers {
    lock: Option<PathBuf>,
    journal: PathBuf,
}

impl Leftovers {
    fn find(dbpath: &Path, journal: &Path) -> Self {
        let lock = dbpath.join(piko_db_write::LOCK_FILE);
        let lock = std::fs::symlink_metadata(&lock).is_ok().then_some(lock);
        Self { lock, journal: journal.to_path_buf() }
    }

    /// The `rm` commands, the lock first.
    fn commands(&self) -> Vec<String> {
        self.lock
            .iter()
            .chain([&self.journal])
            .map(|path| format!("rm {}", shell_word(&path.to_string_lossy())))
            .collect()
    }

    /// The lines that say when the lock can go. None when there is no lock.
    fn lock_note(&self) -> Vec<String> {
        self.lock.as_ref().map_or_else(Vec::new, |lock| {
            vec![
                crate::i18n::tr!("report-lock-present", path = lock.display().to_string()),
                crate::i18n::tr!("report-lock-held"),
            ]
        })
    }

    /// The line before the `rm` commands: it names the journal alone, or the lock with it.
    fn then_remove(&self) -> String {
        if self.lock.is_some() {
            crate::i18n::tr!("report-then-remove-them")
        } else {
            crate::i18n::tr!("report-then-remove-it")
        }
    }
}

/// Spells a [`journal::Recovery`] as the command lines that carry it out, in order.
///
/// The lock and the journal go first, because piko refuses every transaction while either is
/// there. Then the
/// cut installs, apart from the others so that `--overwrite` covers nothing else. Then the
/// removals, then the installs. `for_hooks` comes last: the packages to install again so that the
/// hooks the transaction did not reach run over a finished system. Each list of installs takes
/// one command per install reason, and `target` spells each package: its name, or its file.
fn recovery_commands(
    recovery: &journal::Recovery,
    for_hooks: &[journal::Reinstall],
    target: &dyn Fn(&Name) -> String,
    root: &Path,
    flags: GlobalFlags<'_>,
    leftovers: &Leftovers,
) -> Vec<String> {
    let piko = piko_word(flags);
    let root_flag = root_flag(root);
    let installs = |targets: &[journal::Reinstall], overwrite: &str| {
        let words = targets.iter().map(|package| (target(&package.name), package.reason));
        install_commands(&piko, &root_flag, &words.collect::<Vec<_>>(), overwrite)
    };

    let mut commands = leftovers.commands();
    commands.extend(installs(&recovery.interrupted, " --overwrite '*'"));
    if !recovery.remove.is_empty() {
        let names = recovery.remove.iter().map(ToString::to_string).collect::<Vec<_>>();
        commands.push(format!("{piko} remove{root_flag} --nodeps {}", names.join(" ")));
    }
    commands.extend(installs(&recovery.install, ""));
    commands.extend(installs(for_hooks, ""));
    commands
}

/// Spells what finishes an interrupted undo as command lines, in order.
///
/// An install by name would bring back the versions the undo replaces. So another undo does the
/// steps that are left, and `for_hooks` is installed again from the cached files. A package whose
/// file is gone is left out.
fn undo_commands(
    record: &journal::Record,
    for_hooks: &[journal::Reinstall],
    cache_dirs: &[PathBuf],
    flags: GlobalFlags<'_>,
    leftovers: &Leftovers,
) -> Vec<String> {
    let piko = piko_word(flags);
    let root_flag = root_flag(&record.root);
    let mut commands = leftovers.commands();
    if record.resumes_as_undo() {
        commands.push(format!("{piko} undo{root_flag}"));
    }
    let files: Vec<_> = for_hooks
        .iter()
        .filter_map(|target| {
            let path = record.cached_file(&target.name, cache_dirs)?;
            Some((shell_word(&path.to_string_lossy()).into_owned(), target.reason))
        })
        .collect();
    commands.extend(install_commands(&piko, &root_flag, &files, ""));
    commands
}

/// The `piko report` that reads the journal of this run: with the flags, and the `--root`, that the
/// command line gave. Without them, it reads the database of the running system.
pub fn report_command(flags: GlobalFlags<'_>, root: Option<&Path>) -> String {
    let root = root.map(|root| format!(" --root {}", shell_word(&root.to_string_lossy())));
    format!("{} report{}", piko_word(flags), root.unwrap_or_default())
}

/// `piko`, with the global flags a printed command repeats.
fn piko_word(flags: GlobalFlags<'_>) -> String {
    let mut piko = String::from("piko");
    if let Some(config) = flags.config {
        piko.push_str(" --config ");
        piko.push_str(&shell_word(&config.to_string_lossy()));
    }
    if let Some(dbpath) = flags.dbpath {
        piko.push_str(" --dbpath ");
        piko.push_str(&shell_word(&dbpath.to_string_lossy()));
    }
    piko
}

/// The `--root` flag of a printed command, or nothing for `/`.
fn root_flag(root: &Path) -> String {
    if root == Path::new("/") {
        String::new()
    } else {
        format!(" --root {}", shell_word(&root.to_string_lossy()))
    }
}

/// One `piko install` command per install reason of `targets`, each a shell word and its reason.
///
/// Dependencies come first, so each explicit package finds what it needs already there.
fn install_commands(
    piko: &str,
    root_flag: &str,
    targets: &[(String, Option<PackageInstallReason>)],
    overwrite: &str,
) -> Vec<String> {
    [Some(PackageInstallReason::Depend), Some(PackageInstallReason::Explicit), None]
        .into_iter()
        .filter_map(|reason| {
            let words: Vec<&str> = targets
                .iter()
                .filter(|(_, wanted)| *wanted == reason)
                .map(|(word, _)| word.as_str())
                .collect();
            (!words.is_empty()).then(|| {
                let reason = reason_flag(reason);
                format!("{piko} install{root_flag}{reason}{overwrite} {}", words.join(" "))
            })
        })
        .collect()
}

/// The `piko install` flag that gives a package its install reason again.
///
/// No flag when the journal does not record the reason. A plain install then keeps the reason
/// of a package already installed, and marks a new one explicit.
const fn reason_flag(reason: Option<PackageInstallReason>) -> &'static str {
    match reason {
        Some(PackageInstallReason::Depend) => " --asdeps",
        Some(PackageInstallReason::Explicit) => " --asexplicit",
        None => "",
    }
}

/// Quotes `text` for a POSIX shell, only when it needs quoting.
///
/// A printed command is copied into a shell. A path with a space in it, unquoted, would name
/// two arguments.
pub(super) fn shell_word(text: &str) -> std::borrow::Cow<'_, str> {
    let plain = !text.is_empty()
        && text.chars().all(|c| c.is_ascii_alphanumeric() || "@%+=:,./_-".contains(c));
    if plain {
        std::borrow::Cow::Borrowed(text)
    } else {
        std::borrow::Cow::Owned(format!("'{}'", text.replace('\'', "'\\''")))
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use piko_txn::journal::{Recovery, Reinstall};

    use super::*;

    /// Nothing is offered that a second run would refuse, or that the user cannot copy.
    #[test]
    fn overwrite_options_are_offered_only_when_they_release_every_file() {
        use piko_txn::conflict::{self, Target, WalkLimits};

        // Two packages of one transaction that ship the same files.
        let offered = |paths: &[&str]| {
            let dir = tempfile::tempdir().unwrap();
            let local = dir.path().join("local");
            std::fs::create_dir(&local).unwrap();
            let target = |name: &str| Target {
                name: name.to_owned(),
                version: "1-1".to_owned(),
                files: paths.iter().map(|path| (*path).to_owned()).collect(),
                backups: std::collections::BTreeSet::new(),
                install_script: None,
            };
            let check = conflict::check(
                &piko_txn::rootfs::RootDir::open(dir.path()).unwrap(),
                &piko_db::local::LocalDatabase::open(&local).unwrap(),
                &[target("a"), target("b")],
                &[],
                &Overwrite::default(),
                &WalkLimits::default(),
            );
            assert!(!check.is_clear());
            overwrite_options(&check.conflicts, Path::new("/mnt"))
        };

        assert_eq!(
            offered(&["opt/a b", "opt/c"]).as_deref(),
            Some("--overwrite '/mnt/opt/a b' --overwrite /mnt/opt/c")
        );
        assert_eq!(offered(&["opt/a", "opt/\u{1b}[2J"]), None);
        let many: Vec<String> = (0..=OVERWRITE_OFFERED).map(|n| format!("opt/{n}")).collect();
        assert_eq!(offered(&many.iter().map(String::as_str).collect::<Vec<_>>()), None);
    }

    fn reinstall(name: &str, reason: Option<PackageInstallReason>) -> Reinstall {
        Reinstall { name: name.parse().unwrap(), reason }
    }

    const JOURNAL: &str = "/var/lib/pacman/piko-journal";

    /// A failure that left no journal changed nothing, and says so rather than sending the
    /// user to `piko report`. One that left a journal still does.
    #[test]
    fn a_failure_without_a_journal_says_that_nothing_changed() {
        let failure = piko_txn::Error::UnusableSource {
            path: PathBuf::from("/var/cache/pacman/pkg/foo-1.0-1-x86_64.pkg.tar.zst"),
            reason: "unreadable".to_owned(),
        };
        let cancelled = piko_txn::Error::Cancelled { completed: 0, total: 2 };

        for error in [&failure, &cancelled] {
            let note = stop_note(error, Left::Unchanged, "piko report").unwrap();
            assert!(note.contains("nothing was changed"), "{note}");
            assert!(!note.contains("piko report"), "{note}");
            assert_eq!(stop_note(error, Left::Refused, "piko report"), None);
        }
        let command = report_command(
            GlobalFlags { config: None, dbpath: Some(Path::new("/a b/db")) },
            Some(Path::new("/mnt")),
        );
        assert_eq!(command, "piko --dbpath '/a b/db' report --root /mnt");
        let note = stop_note(&failure, Left::PartWay, &command).unwrap();
        assert!(note.contains("stopped part-way"), "{note}");
        assert!(note.contains(&command), "{note}");
        let note = stop_note(&cancelled, Left::Cancelled, &command).unwrap();
        assert!(note.contains("steps that ran are recorded"), "{note}");
        assert!(note.contains(&command), "{note}");
        let remedy = piko_i18n::Message::new("txn-remedy-unfinished");
        assert!(remedy_text(&remedy, &command).contains(&command));
        assert_eq!(report_command(GlobalFlags::default(), None), "piko report");
    }

    /// The journal goes first, since piko refuses every transaction while it is there. The cut
    /// installs are apart, so `--overwrite` covers nothing else. Dependencies install before
    /// explicit packages. The packages installed again for their hooks come last.
    #[test]
    fn the_commands_run_in_the_order_that_finishes_the_transaction() {
        let recovery = Recovery {
            interrupted: vec![
                reinstall("foo", Some(PackageInstallReason::Explicit)),
                reinstall("libfoo", Some(PackageInstallReason::Depend)),
                reinstall("qux", Some(PackageInstallReason::Explicit)),
            ],
            remove: vec!["old".parse().unwrap(), "older".parse().unwrap()],
            install: vec![
                reinstall("bar", Some(PackageInstallReason::Explicit)),
                reinstall("libbar", Some(PackageInstallReason::Depend)),
                reinstall("baz", None),
            ],
            unreadable: Vec::new(),
        };

        let commands = recovery_commands(
            &recovery,
            &[
                reinstall("linux", Some(PackageInstallReason::Explicit)),
                reinstall("libinfo", Some(PackageInstallReason::Depend)),
            ],
            &|name| match name.as_ref() {
                "qux" => "'/a b/qux-1-1-any.pkg.tar'".to_owned(),
                name => name.to_owned(),
            },
            Path::new("/"),
            GlobalFlags::default(),
            &journal_only(JOURNAL),
        );
        assert_eq!(
            commands,
            [
                "rm /var/lib/pacman/piko-journal",
                "piko install --asdeps --overwrite '*' libfoo",
                "piko install --asexplicit --overwrite '*' foo '/a b/qux-1-1-any.pkg.tar'",
                "piko remove --nodeps old older",
                "piko install --asdeps libbar",
                "piko install --asexplicit bar",
                "piko install baz",
                "piko install --asdeps libinfo",
                "piko install --asexplicit linux",
            ]
        );
    }

    /// The commands act on the root and the database the transaction changed.
    #[test]
    fn the_commands_carry_the_root_and_the_dbpath() {
        let recovery = Recovery { remove: vec!["old".parse().unwrap()], ..Recovery::default() };

        let commands = recovery_commands(
            &recovery,
            &[],
            &Name::to_string,
            Path::new("/mnt/new root"),
            GlobalFlags {
                config: Some(Path::new("/mnt/pacman.conf")),
                dbpath: Some(Path::new("/mnt/db")),
            },
            &journal_only("/mnt/db/piko-journal"),
        );
        assert_eq!(
            commands,
            [
                "rm /mnt/db/piko-journal",
                "piko --config /mnt/pacman.conf --dbpath /mnt/db remove --root '/mnt/new root' \
                 --nodeps old",
            ]
        );
    }

    /// Nothing left to do: only the journal goes.
    #[test]
    fn an_empty_recovery_only_removes_the_journal() {
        let commands = recovery_commands(
            &Recovery::default(),
            &[],
            &Name::to_string,
            Path::new("/"),
            GlobalFlags::default(),
            &journal_only(JOURNAL),
        );
        assert_eq!(commands, ["rm /var/lib/pacman/piko-journal"]);
    }

    /// The journal alone, with no lock left.
    fn journal_only(path: &str) -> Leftovers {
        Leftovers { lock: None, journal: PathBuf::from(path) }
    }

    /// A killed run leaves `db.lck`. Every command that writes fails while it is there, so it
    /// goes first, and the note says when it can go.
    #[test]
    fn a_lock_a_killed_run_left_is_removed_first() {
        let db = tempfile::tempdir().unwrap();
        let journal = db.path().join(journal::JOURNAL_FILE);
        assert!(Leftovers::find(db.path(), &journal).lock_note().is_empty());

        let lock = db.path().join(piko_db_write::LOCK_FILE);
        std::fs::write(&lock, b"").unwrap();
        let leftovers = Leftovers::find(db.path(), &journal);
        let recovery = Recovery { remove: vec!["old".parse().unwrap()], ..Recovery::default() };
        let commands = recovery_commands(
            &recovery,
            &[],
            &Name::to_string,
            Path::new("/"),
            GlobalFlags::default(),
            &leftovers,
        );
        assert_eq!(
            commands,
            [
                format!("rm {}", lock.display()),
                format!("rm {}", journal.display()),
                "piko remove --nodeps old".to_owned(),
            ]
        );
        assert!(leftovers.lock_note().concat().contains("only if neither runs"));
    }

    #[test]
    fn a_word_is_quoted_only_when_a_shell_would_split_or_expand_it() {
        assert_eq!(shell_word("/var/lib/pacman"), "/var/lib/pacman");
        assert_eq!(shell_word("a b"), "'a b'");
        assert_eq!(shell_word("*"), "'*'");
        assert_eq!(shell_word("it's"), "'it'\\''s'");
        assert_eq!(shell_word(""), "''");
    }
}
