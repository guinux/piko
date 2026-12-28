//! The `plan` subcommand: what a transaction would do, without doing any of it.

use std::process::ExitCode;

use piko_db::{
    solve::Ambiguity, solve::BlockedReplacement, solve::Diagnosis, solve::Expansion,
    solve::ExpansionFailure, solve::Fidelity, solve::GroupChoice, solve::GroupTarget,
    solve::IgnoredChange, solve::IgnoredTarget, solve::IgnoredUpgrade, solve::InstallFailure,
    solve::InstallQuestions, solve::Origin, solve::PackageCache, solve::Plan,
    solve::PlanDiagnostic, solve::PlanExplanation, solve::ResolutionNotes, solve::Side,
    solve::SolvableId, solve::TargetResolutionFailure, solve::Universe, solve::describe_cause,
    solve::describe_steps,
};

use piko_txn::session::{
    Catalog, InstallRequest, RemovalRequest, Settings, prepare_install, prepare_removal,
};

use piko_db::{resolve::IgnoreList, solve::NoCache};
use piko_i18n::Localize;
use piko_txn::CacheDirSource;

use crate::cli::Cli;
use crate::context::{
    ConfigCache, open_catalog_repos, open_local_db, require_pacman_config, resolve_root_dir,
    transaction_settings,
};
use crate::error::Error;
use crate::i18n::{localized, print_error, print_note, print_warning, tr};
use crate::output::{emit, report};
use crate::style::ChangeKind;

#[derive(Clone, Copy, Debug)]
pub struct Request<'a> {
    /// The packages, groups or files named.
    pub targets: &'a [String],
    /// A removal or an install, with its flags.
    pub mode: Mode,
    pub format: Format,
    /// `--explain`: say why each step is in the plan.
    pub explain: bool,
    /// `--max-age`, in days, for the warning about an old database under `--sysupgrade`.
    pub max_age: u64,
}

/// Runs `piko plan`: opens what a preview reads, then prints the plan [`plan`] builds.
///
/// A request with no target and no `--sysupgrade` is refused before anything is opened: it has
/// nothing to plan, and the repositories cost seconds to read.
///
/// # Errors
///
/// [`Error`] when the configuration or the local database cannot be read.
pub fn run(
    cli: &Cli,
    config: &ConfigCache,
    request: Request<'_>,
    zone: piko_txn::history::LocalZone,
    out: &mut impl std::io::Write,
) -> Result<ExitCode, Error> {
    let Request { targets, mode, format, explain, max_age } = request;
    let sysupgrade = matches!(mode, Mode::Install { sysupgrade: true, .. });
    if targets.is_empty() && !sysupgrade {
        print_error!("main-no-targets");
        return Ok(ExitCode::FAILURE);
    }
    let parsed = require_pacman_config(cli, config)?;
    // A preview writes into no root. The root only places the hook directories and the log,
    // which a preview never reads.
    let settings = transaction_settings(cli, parsed, &resolve_root_dir(cli, config), &[]);
    let local = open_local_db(cli, config)?;
    let piko_txn::session::RepositorySet { opened, unopened, .. } =
        open_catalog_repos(cli, config)?;
    if sysupgrade {
        crate::cmd::freshness::report_stale_repos(opened.iter().map(|(_, db)| db), max_age, zone);
    }
    let ignores = IgnoreList::new(&settings.ignore_pkg, &settings.ignore_group);
    // A plan's download size reports what `piko install` would really fetch. So this command
    // needs the same `CacheDir` list that `install` uses. That list is never empty, so
    // `CacheDirSource::new` cannot fail here. `NoCache` is the honest fallback; it is not a
    // reason to refuse to plan.
    let cache = CacheDirSource::new(settings.cache_dirs.clone()).ok();
    let cache: &dyn PackageCache = match &cache {
        Some(cache) => cache,
        None => &NoCache,
    };
    let registered: Vec<_> = parsed.registered_repositories().cloned().collect();
    let repos: Vec<_> = opened.iter().map(|(usage, db)| (*usage, db)).collect();
    let catalog = Catalog {
        local: &local,
        repos: &repos,
        unopened: &unopened,
        ignores: &ignores,
        configs: &registered,
    };
    Ok(plan(catalog, &settings, targets, mode, format, cache, explain, out))
}

/// How the step list is rendered.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Format {
    /// One line per package: name, version, and what is happening to it.
    Full,
    /// Just the names, one per line — comparable with `pacman -Sp --print-format '%n'`.
    Names,
}

/// Which direction the transaction runs.
#[derive(Clone, Copy, Debug)]
pub enum Mode {
    /// Install or upgrade the targets, optionally alongside a full system upgrade.
    Install {
        /// Skip a target already installed at the same version.
        needed: bool,
        /// `-u`: also upgrade every installed package that a repository has moved on from.
        sysupgrade: bool,
        /// `-uu`: accept a repository version older than the installed one.
        downgrade: bool,
    },
    Remove {
        /// `-s`: also remove dependencies nothing needs any more.
        recursive: bool,
        /// `-c`: remove dependents too, instead of refusing.
        cascade: bool,
    },
}

/// Prints why [`piko_db::solve::resolve_targets`] could not resolve a target.
pub(crate) fn report_target_resolution_failure(failure: &TargetResolutionFailure) {
    match failure {
        TargetResolutionFailure::InvalidDependencyString(target) => {
            print_error!("plan-invalid-dependency", target = target.to_string());
        }
        TargetResolutionFailure::NotFound { target, nearest } => {
            print_error!("plan-not-found", target = target.to_string());
            // The name is right and the version is not. Saying so is the difference between
            // the reader checking their spelling and the reader checking their constraint.
            if let Some(nearest) = nearest {
                eprintln!("  {}", tr!("plan-closest-candidate", nearest = nearest.message()));
            }
        }
        TargetResolutionFailure::Pattern(failure) => report_expansion_failure(failure),
        // This is not the same failure as `NotFound`, and saying so is the whole point. The
        // name is right. `pacman.conf` says not to touch it. pacman asks whether to install it
        // anyway. piko does not, so the message names the directive that has to change.
        TargetResolutionFailure::Ignored { target, candidates } => {
            // A pattern names a set, a literal names one thing. "satisfying" reads as the
            // dependency relation, which is the wrong relation for a glob.
            if piko_db::glob::is_pattern(target) {
                print_error!("plan-pattern-ignored", pattern = target.to_string());
            } else {
                print_error!("plan-target-ignored", target = target.to_string());
            }
            for candidate in candidates {
                eprintln!(
                    "  {}-{} ({})",
                    candidate.name,
                    candidate.version,
                    crate::output::escaped(&candidate.reason)
                );
            }
            print_note!("plan-never-installs-ignored");
        }
        // A failure this frontend does not know yet.
        other => print_error!("cli-unknown-failure", failure = format!("{other:?}")),
    }
}

/// Warns about the members of a named group that `IgnorePkg`/`IgnoreGroup` left out.
///
/// libalpm's `resolvedep` prints exactly this line on its non-prompt path
/// (`"ignoring package %s-%s\n"`, `deps.c:670`). Printed before the step list, for the reason
/// `cmd::removal::hold_allows` gives: a warning under a plan is a warning nobody reads.
pub(crate) fn print_ignored_targets(ignored: &[IgnoredTarget]) {
    for target in ignored {
        print_warning!(
            "plan-ignoring-package",
            package = format!("{}-{}", target.name, target.version)
        );
        if let Some(detail) = ignore_detail(target.name.as_ref(), &target.reason) {
            eprintln!("  {detail}");
        }
    }
}

/// How many names an expansion lists before it stops and counts the rest.
const EXPANSION_PREVIEW: usize = 20;

/// Says what each glob target selected, before the plan that acts on it.
///
/// A step list whose package set has no visible cause is a bad message. The pattern is the
/// cause, and the pattern is the one thing the list below cannot show. Printed on stderr, like
/// every other diagnostic here, so a piped step list stays machine-readable.
pub(crate) fn print_expansions(expansions: &[Expansion]) {
    for expansion in expansions {
        eprintln!("{}", crate::i18n::note(&matched(expansion)));
        if !expansion.groups.is_empty() {
            eprintln!("  {}", tr!("cli-groups-list", list = listed(&expansion.groups)));
            eprintln!("  {}", tr!("cli-packages-list", list = listed(&expansion.names)));
        } else {
            eprintln!("  {}", listed(&expansion.names));
        }
    }
}

/// `"gnome-* matched 4 packages"`, or `"… matched 2 groups and 47 packages"` when a group was
/// matched too.
fn matched(expansion: &Expansion) -> String {
    let pattern = &expansion.pattern;
    let packages = expansion.names.len();
    if expansion.groups.is_empty() {
        tr!("cli-pattern-matched", pattern = pattern.as_str(), packages = packages)
    } else {
        let groups = expansion.groups.len();
        tr!(
            "cli-pattern-matched-groups",
            pattern = pattern.as_str(),
            groups = groups,
            packages = packages
        )
    }
}

/// `items`, comma-separated, cut off at [`EXPANSION_PREVIEW`] entries.
///
/// Each item is escaped by `piko_db::printable`. A group name is `%GROUPS%` text, which a
/// mirror chooses.
fn listed(items: &[String]) -> String {
    let shown = items
        .iter()
        .take(EXPANSION_PREVIEW)
        .map(|item| piko_db::printable(item))
        .collect::<Vec<_>>()
        .join(", ");
    match items.len().checked_sub(EXPANSION_PREVIEW) {
        Some(rest) if rest > 0 => tr!("cli-and-more", shown = shown, rest = rest),
        _ => shown,
    }
}

/// Says why a glob target could not be expanded.
///
/// Shared by the install and removal sides, so one pattern gets one wording whichever command
/// refused it.
pub(crate) fn report_expansion_failure(failure: &ExpansionFailure) {
    match failure {
        ExpansionFailure::NoMatch { pattern, side: Side::Installable } => {
            print_error!("plan-pattern-not-found", pattern = pattern.to_string());
        }
        ExpansionFailure::NoMatch { pattern, side: Side::Installed } => {
            print_error!("plan-pattern-not-installed", pattern = pattern.to_string());
        }
        ExpansionFailure::TooBroad { pattern, limit } => {
            print_error!("plan-pattern-too-broad", pattern = pattern.to_string(), limit = *limit);
            print_note!("plan-pattern-too-broad-note");
        }
        ExpansionFailure::Versioned(target) => {
            print_error!("plan-pattern-versioned", target = target.to_string());
            print_note!("plan-pattern-versioned-note");
        }
        // The expansion raises this. It converts to `TargetResolutionFailure::Ignored` before
        // it reaches a frontend, so a pattern and a literal report an ignored target alike.
        ExpansionFailure::AllIgnored { pattern, .. } => {
            print_error!("plan-pattern-ignored", pattern = pattern.to_string());
        }
        // A failure this frontend does not know yet.
        other => print_error!("cli-unknown-failure", failure = format!("{other:?}")),
    }
}

/// Warns about every change `-u` would have made had `IgnorePkg`/`IgnoreGroup` not covered
/// one of the packages involved.
///
/// The three wordings are libalpm's own (`sync.c:96`, `sync.c:106`, `sync.c:156`). Without
/// them, a held-back package looks like one the repositories have not moved on from. That is
/// the state a user consults `pacman.conf` to explain.
pub(crate) fn print_ignored_upgrades(universe: &Universe<'_>, ignored: &[IgnoredUpgrade]) {
    for entry in ignored {
        let Some(installed) = universe.get(entry.installed) else { continue };
        print_ignored_change(
            (installed.name().as_ref(), &installed.version().to_string()),
            (entry.name.as_ref(), &entry.version.to_string()),
            entry.kind,
            &entry.reason,
        );
    }
}

/// Warns about every replacement `-u` left out because the transaction already holds another
/// package of that name.
///
/// This is the `cannot replace %s by %s` of libalpm (`sync.c:173`). It also names the repository
/// of the replacement and the package that stands in its place, because the two have one name.
pub(crate) fn print_blocked_replacements(universe: &Universe<'_>, blocked: &[BlockedReplacement]) {
    for entry in blocked {
        let (Some(installed), Some(replacement), Some(held)) = (
            universe.get(entry.installed),
            universe.get(entry.replacement),
            universe.get(entry.held),
        ) else {
            continue;
        };
        let Origin::Repository(index) = replacement.origin() else { continue };
        let Some(repository) = universe.repository_name(index) else { continue };
        print_warning!(
            "plan-blocked-replacement",
            old = format!("{}-{}", installed.name(), installed.version()),
            new = format!("{}-{}", replacement.name(), replacement.version()),
            repository = repository.to_string(),
            held = format!("{}-{}", held.name(), held.version())
        );
    }
}

/// Prints one "ignoring package …" warning, in the terms libalpm prints it.
///
/// A package held back is the same event whichever command noticed it, so this is the single place
/// the wordings are written. It takes plain name/version pairs rather than a [`Universe`], because
/// `check-updates` builds none.
pub(crate) fn print_ignored_change(
    installed: (&str, &str),
    available: (&str, &str),
    kind: IgnoredChange,
    reason: &piko_db::resolve::IgnoreReason,
) {
    let (old_name, old_version) = installed;
    let (new_name, new_version) = available;
    match kind {
        IgnoredChange::Upgrade => print_warning!(
            "plan-ignoring-upgrade",
            name = old_name,
            old = old_version,
            new = new_version
        ),
        IgnoredChange::Downgrade => print_warning!(
            "plan-ignoring-downgrade",
            name = old_name,
            old = old_version,
            new = new_version
        ),
        IgnoredChange::Replacement => print_warning!(
            "plan-ignoring-replacement",
            old = format!("{old_name}-{old_version}"),
            new = format!("{new_name}-{new_version}")
        ),
    }
    if let Some(detail) = ignore_detail(old_name, reason) {
        eprintln!("  {detail}");
    }
}

/// The extra line naming *why* a package is ignored, or `None` when the reason is already
/// obvious from the message above it.
///
/// `IgnorePkg = gedit` covering `gedit` explains itself, and pacman prints nothing more. A
/// glob or a group does not. `IgnorePkg = linux*` holding back `linux-firmware` is otherwise
/// a decision with no visible cause. The user then has to guess which entry to edit.
///
/// The line is escaped: an `IgnoreGroup` reason names the group that matched, and a group name
/// is `%GROUPS%` text, which a mirror chooses.
fn ignore_detail(name: &str, reason: &piko_db::resolve::IgnoreReason) -> Option<String> {
    match reason {
        piko_db::resolve::IgnoreReason::Package { pattern } if pattern == name => None,
        other => Some(crate::output::escaped(other)),
    }
}

/// Reports why an install could not be planned.
///
/// Shared by `piko plan` and `cmd::txn::install`, which plan through the same
/// [`piko_db::solve::plan_install`] and fail the same ways.
pub(crate) fn report_install_failure(failure: &InstallFailure) {
    match failure {
        InstallFailure::Target(failure) => report_target_resolution_failure(failure),
        InstallFailure::Unsatisfiable(diagnosis) => print_diagnosis(diagnosis),
        InstallFailure::BreaksDependencies(broken) => {
            eprintln!("{}", crate::i18n::error(&localized(failure)));
            for fact in broken.facts() {
                eprintln!("  {}", crate::i18n::render(&fact));
            }
        }
        InstallFailure::LostFileCandidate => {
            eprintln!("{}", tr!("plan-lost-file-candidate"));
        }
        InstallFailure::Planner(error) => report(error.as_ref()),
        // A failure this frontend does not know yet.
        other => print_error!("cli-unknown-failure", failure = format!("{other:?}")),
    }
}

/// How `piko plan` answers the questions a plan raises: it asks none, and says what it took.
///
/// A group target is taken whole, and every provider question takes its default. The notes go
/// to stderr, so a piped `--names` listing stays machine-readable.
struct Preview;

impl InstallQuestions for Preview {
    fn resolved(&mut self, universe: &Universe<'_>, notes: &ResolutionNotes<'_>) {
        print_expansions(notes.expansions);
        print_ignored_targets(notes.ignored);
        crate::cmd::group::report_defaults(universe, notes.groups);
        print_ignored_upgrades(universe, notes.ignored_upgrades);
        print_blocked_replacements(universe, notes.blocked_replacements);
    }

    fn groups(&mut self, _: &Universe<'_>, _: &[GroupTarget]) -> Option<Vec<GroupChoice>> {
        None
    }

    fn asks_providers(&self) -> bool {
        false
    }

    fn provider(&mut self, _: &Universe<'_>, question: &Ambiguity, _: &str) -> SolvableId {
        question.providers.first().copied().unwrap_or(question.dependent)
    }
}

/// Prints a diagnosis: what kind of failure it is, then the facts supporting it.
///
/// Shared by the two refusals that carry one, so a reader sees the same shape whether a
/// transaction had no solution or a removal was refused. The headline comes from
/// [`piko_db::solve::Shape`], never from the call site, so two commands cannot name one
/// failure two ways.
pub(crate) fn print_diagnosis(diagnosis: &Diagnosis) {
    eprintln!("{}", crate::i18n::error(&localized(diagnosis.shape())));
    // Distinguishing this from a failure there was nothing to say about is the point of
    // reporting it. Both leave an empty listing behind.
    if diagnosis.gave_up() {
        eprintln!("  {}", tr!("cli-explanation-gave-up"));
        return;
    }
    for fact in diagnosis.derivation().facts() {
        eprintln!("  {}", localized(fact));
    }
    // A bound that trimmed the listing says so. A reader who cannot tell a short explanation
    // from a trimmed one has no reason to trust either.
    let dropped = diagnosis.derivation().facts_dropped();
    if dropped > 0 {
        eprintln!("  {}", tr!("cli-facts-not-shown", count = dropped));
    }
    print_remedies(diagnosis);
}

/// Prints the single changes that would leave the request solvable.
///
/// Nothing is printed when none was found. An empty list means no single change among those
/// tried leaves a solution, and a line saying so would read as advice while offering none.
/// The count of untried changes belongs to that same section, so it is printed only beside
/// something to try.
fn print_remedies(diagnosis: &Diagnosis) {
    let remedies = diagnosis.remedies();
    if remedies.is_empty() {
        return;
    }
    for remedy in remedies {
        eprintln!("{}", crate::i18n::try_this(&localized(remedy)));
    }
    let untried = diagnosis.probes_dropped();
    if untried > 0 {
        eprintln!("  {}", tr!("cli-changes-not-tried", count = untried));
    }
}

/// Which installed packages a command speaks for.
///
/// A broken dependency belongs to a package the transaction does not touch. Reporting it fits
/// a command that already decides something about every installed package. It is noise under
/// `piko install foo`, which was asked about `foo`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Reach {
    /// `piko update`, and `piko plan -u` which previews it.
    WholeSystem,
    /// `piko install`, `piko plan` without `-u`, and `piko remove`.
    NamedTargets,
}

/// Prints a plan's diagnostics: what it noticed while assembling steps, not the steps
/// themselves. Shared with `cmd::txn::install`, which assembles a plan the same way `piko
/// plan` does before turning it into commit-engine steps.
pub(crate) fn print_diagnostics(universe: &Universe<'_>, built: &Plan, reach: Reach) {
    for diagnostic in built.diagnostics() {
        match diagnostic {
            PlanDiagnostic::DependencyCycle { package } => {
                let name = universe
                    .get(*package)
                    .map_or_else(|| tr!("cli-unknown"), |solvable| solvable.name().to_string());
                print_warning!("plan-dependency-cycle", name = name);
            }
            // `PlanDiagnostic` is `#[non_exhaustive]`. A kind added later must still be
            // shown, not silently dropped.
            other => print_warning!("cli-unknown-failure", failure = format!("{other:?}")),
        }
    }
    if built.diagnostics_dropped() > 0 {
        print_warning!("cli-problems-not-shown", count = built.diagnostics_dropped());
    }
    print_broken_dependencies(universe, built, reach);
    print_divergences(universe, built);
}

/// Names the installed packages whose `%DEPENDS%` nothing installed answers.
///
/// Printed only for [`Reach::WholeSystem`]. pacman never reports this at all.
///
/// What it names is the state a forced removal leaves behind. That state belongs to the
/// system, not to the targets. So the command that already speaks for the whole system is the
/// one that says it.
fn print_broken_dependencies(universe: &Universe<'_>, built: &Plan, reach: Reach) {
    if reach != Reach::WholeSystem {
        return;
    }
    for entry in built.broken_dependencies() {
        let name = universe
            .get(entry.dependent)
            .map_or_else(|| tr!("cli-unknown"), |solvable| solvable.name().to_string());
        let relation = relation_of(universe, entry.dependent, entry.dependency);
        print_warning!("plan-broken-dependency", name = name, relation = relation);
    }
    if built.broken_dependencies_dropped() > 0 {
        print_warning!("plan-broken-not-shown", count = built.broken_dependencies_dropped());
    }
}

/// Quotes one of `package`'s `%DEPENDS%` entries, the way the solver named it: a requirement
/// travels as a `(package, index)` pair.
///
/// `?` stands in for an entry that cannot be read, which is the same `%DEPENDS%` failure
/// `PlanDiagnostic::DependsUnreadable` reports.
pub(crate) fn relation_of(
    universe: &Universe<'_>,
    package: SolvableId,
    dependency: usize,
) -> String {
    universe
        .get(package)
        .and_then(|solvable| solvable.depends().ok())
        .and_then(|depends| depends.get(dependency).map(ToString::to_string))
        .unwrap_or_else(|| "?".to_owned())
}

/// Reports the requirements where the solver did not take libalpm's first choice.
///
/// This is not a failure. Both situations that produce a divergence still leave pacman able to
/// plan the transaction. pacman simply plans a different one, of the same size or larger. Its
/// answer depends on the order targets were named, and this one does not. It is not a case
/// pacman would have failed on.
fn print_divergences(universe: &Universe<'_>, built: &Plan) {
    let Fidelity::Diverged { requirements } = built.fidelity() else { return };

    let name_of =
        |id| universe.get(id).map_or_else(|| tr!("cli-unknown"), |s| s.name().to_string());
    print_note!("plan-divergences", count = requirements);
    for divergence in built.divergences() {
        let relation = relation_of(universe, divergence.dependent, divergence.dependency);
        let line = tr!(
            "plan-divergence",
            name = name_of(divergence.dependent),
            relation = relation,
            taken = name_of(divergence.selected),
            preferred = name_of(divergence.preferred)
        );
        eprintln!("  {line}");
    }
    if built.divergences_dropped() > 0 {
        eprintln!("  {}", tr!("cli-requirements-not-shown", count = built.divergences_dropped()));
    }
}

/// Splits `targets` into names to resolve and package files to read.
///
/// The same reading `piko install` uses ([`piko_txn::file_target::load_targets`]), under the
/// same policies and architecture, minus the one thing a preview must not do: fetching a URL.
/// `piko plan` reads nothing but what is already here.
///
/// # Errors
///
/// Returns the [`ExitCode`] to exit with, having reported the failure.
fn read_file_targets(
    targets: &[String],
    settings: &Settings,
) -> Result<piko_txn::file_target::Targets, ExitCode> {
    let kinds: Vec<piko_txn::TargetKind> =
        targets.iter().map(|target| piko_txn::classify(target)).collect();
    match piko_txn::file_target::load_targets(
        &kinds,
        settings.signing.file_policies(),
        &settings.architecture,
        piko_txn::file_target::Urls::Refuse,
        &piko_txn::extract::PackageLimits::default(),
    ) {
        Ok(loaded) => {
            super::txn::report_file_problems(&loaded);
            Ok(loaded)
        }
        Err(piko_txn::Error::UrlNotLoaded { url }) => {
            crate::i18n::print_error!("plan-url-not-loaded", url = url.to_string());
            Err(ExitCode::FAILURE)
        }
        Err(error) => {
            report(&error);
            Err(ExitCode::FAILURE)
        }
    }
}

/// Plans a transaction over `targets`, printing what would change.
///
/// The plan is [`piko_txn::session::prepare_install`]'s or
/// [`piko_txn::session::prepare_removal`]'s, the same functions `piko install` and `piko remove`
/// plan through. So what this prints is what they do.
///
/// `cache` decides only what the download size reports, not what the plan does. It is the caller's
/// `CacheDir` list, not [`NoCache`], so that `piko install` reports the same size.
///
/// A target naming a package **file** is read and planned exactly as `piko install` reads it, so
/// this previews a `pacman -U` too. A target naming a **URL** is refused: a command whose whole
/// purpose is to change nothing must not download it.
#[expect(
    clippy::too_many_arguments,
    reason = "each parameter names one concern the caller must decide, the same justification \
              `piko_net::Refresher::fetch_package_with_progress` carries"
)]
pub fn plan(
    catalog: Catalog<'_>,
    settings: &Settings,
    targets: &[String],
    mode: Mode,
    format: Format,
    cache: &dyn PackageCache,
    explain: bool,
    out: &mut impl std::io::Write,
) -> ExitCode {
    if let Mode::Remove { recursive, cascade } = mode {
        let request = RemovalRequest { recursive, cascade, nodeps: false, no_save: false, explain };
        let prepared = match prepare_removal(catalog.local, targets, request, &settings.hold_pkg) {
            Ok(prepared) => prepared,
            Err(failure) => {
                super::txn::report_prepare_failure(&failure);
                return ExitCode::FAILURE;
            }
        };
        // This prints before the outcome either way. A refusal names packages the user may
        // never have typed, and the pattern that pulled them in explains the list.
        print_expansions(&prepared.expansions);
        let removable = match prepared.outcome {
            Ok(removable) => removable,
            Err(refusal) => {
                super::txn::report_removal_refusal(&refusal);
                return ExitCode::FAILURE;
            }
        };
        // `HoldPkg` guards the preview as well as the removal. pacman's check sits above its
        // `config->print` early exit, so `pacman -Rc <held> --print` refuses instead of
        // printing a plan it would never carry out.
        //
        // The `true` here is `--print`'s own doing, not an assumption. `pacman.c:1295` sets
        // `config->noconfirm = 1` for every `--print` run, and `noyes` returns its preset under
        // `noconfirm`. So a held package makes `--print` refuse unconditionally, with no answer
        // that continues. Measured: `printf 'y\n' | pacman -Rc binutils --print` still exits 1,
        // and the prompt comes out on stdout. That is the tell — `question` only uses stdout
        // when `noconfirm` is set. A preview blocking on stdin would be worse anyway.
        if !crate::cmd::removal::hold_allows(&removable.held, true, out) {
            return ExitCode::FAILURE;
        }
        // Only `--nodeps` leaves a removal unsolved, and a preview never asks for it.
        let Some(solved) = &removable.solved else {
            return ExitCode::FAILURE;
        };
        return render(
            &solved.universe,
            &solved.plan,
            format,
            cache,
            Reach::NamedTargets,
            solved.explanation.as_ref(),
            out,
        );
    }

    let loaded = match read_file_targets(targets, settings) {
        Ok(loaded) => loaded,
        Err(code) => return code,
    };
    let candidates = loaded.candidates();
    let request = InstallRequest {
        needed: matches!(mode, Mode::Install { needed: true, .. }),
        sysupgrade: match mode {
            Mode::Install { sysupgrade: true, downgrade, .. } => Some(downgrade),
            Mode::Install { .. } | Mode::Remove { .. } => None,
        },
        reasons: piko_txn::ReasonPolicy::default(),
        explain,
    };
    let prepared =
        match prepare_install(catalog, &loaded, &candidates, request, &mut Preview, cache) {
            Ok(prepared) => prepared,
            Err(failure) => {
                super::txn::report_prepare_failure(&failure);
                return ExitCode::FAILURE;
            }
        };

    // On stderr, so `--names` stays diffable against `pacman -Sp`.
    super::txn::warn_unopened(prepared.unopened);
    crate::cmd::provider::report_defaults(&prepared.universe, &prepared.plan.defaulted);

    // `piko install` refuses these when it builds the transaction, before it downloads anything.
    if let Err(error) = prepared.check(settings) {
        report(&error);
        return ExitCode::FAILURE;
    }
    // `-u` is what makes this a preview of `piko update`, so it is what turns the broken
    // dependency report on. Without it, the command was asked about the named targets only.
    let reach = if matches!(mode, Mode::Install { sysupgrade: true, .. }) {
        Reach::WholeSystem
    } else {
        Reach::NamedTargets
    };
    render(
        &prepared.universe,
        &prepared.plan.plan,
        format,
        cache,
        reach,
        prepared.plan.explanation.as_ref(),
        out,
    )
}

/// Prints a plan's diagnostics and steps.
///
/// Shared by the install and removal paths, so the two render identically. `--names` is the
/// verification hook for both (`pacman -Sp --print-format '%n'` and `pacman -R --print`). A
/// difference in how they print would show up as a false diff against the oracle.
fn render(
    universe: &Universe<'_>,
    built: &Plan,
    format: Format,
    cache: &dyn PackageCache,
    reach: Reach,
    explanation: Option<&PlanExplanation>,
    out: &mut impl std::io::Write,
) -> ExitCode {
    print_diagnostics(universe, built, reach);
    print_steps(universe, built, format, cache, explanation, out)
}

/// One step's cause line, then a line per candidate that was passed over.
///
/// The lines are returned rather than written, so the one loop that owns `out` keeps the
/// broken-pipe handling `emit!` provides. They are indented past the verb, so a listing reads
/// as a listing with notes rather than as two interleaved lists.
fn cause_lines(
    universe: &Universe<'_>,
    explanation: &PlanExplanation,
    id: SolvableId,
) -> Vec<String> {
    let Some(cause) = explanation.cause(id) else { return Vec::new() };
    let indent = " ".repeat(cause_indent());
    let mut lines = vec![format!(
        "{indent}{}",
        console::style(format!("<- {}", describe_cause(universe, cause))).dim()
    )];
    for alternative in explanation.alternatives(id) {
        lines.push(format!("{indent}{}", console::style(format!("!  {alternative}")).yellow()));
    }
    lines
}

/// How far a cause line is indented: past the icon, the verb, and the two spaces around them.
///
/// Fixed for a language rather than measured on the plan. The name column's width changes with
/// the longest package name, and a cause line that moved with it would make two plans hard to
/// compare. It is 13 in English.
fn cause_indent() -> usize {
    verb_width().saturating_add(4)
}

/// The word, present tense, of a kind of change.
///
/// The tense is this command's own: a plan says what *will* happen. `piko history` has its own
/// past-tense set.
fn word(kind: ChangeKind) -> String {
    match kind {
        ChangeKind::Install => tr!("plan-verb-install"),
        ChangeKind::Upgrade => tr!("plan-verb-upgrade"),
        ChangeKind::Downgrade => tr!("plan-verb-downgrade"),
        ChangeKind::Reinstall => tr!("plan-verb-reinstall"),
        ChangeKind::Remove => tr!("plan-verb-remove"),
    }
}

/// The width of the longest [`word`], in characters: 9 in English, for `downgrade` and
/// `reinstall`. No word is shortened to fit.
fn verb_width() -> usize {
    [
        ChangeKind::Install,
        ChangeKind::Upgrade,
        ChangeKind::Downgrade,
        ChangeKind::Reinstall,
        ChangeKind::Remove,
    ]
    .into_iter()
    .map(|kind| console::measure_text_width(&word(kind)))
    .max()
    .unwrap_or(0)
}

/// The [`word`], padded to [`verb_width`], so the rest of each line starts in one column.
fn verb(kind: ChangeKind) -> String {
    let word = word(kind);
    let padding = verb_width().saturating_sub(console::measure_text_width(&word));
    format!("{word}{}", " ".repeat(padding))
}

/// The summary tally of a kind ("N to install", "M to upgrade", …).
fn tally(kind: ChangeKind, count: usize) -> String {
    match kind {
        ChangeKind::Install => tr!("plan-tally-install", count = count),
        ChangeKind::Upgrade => tr!("plan-tally-upgrade", count = count),
        ChangeKind::Downgrade => tr!("plan-tally-downgrade", count = count),
        ChangeKind::Reinstall => tr!("plan-tally-reinstall", count = count),
        ChangeKind::Remove => tr!("plan-tally-remove", count = count),
    }
}

/// The colored `"{icon} {verb}"` a line starts with.
fn prefix(kind: ChangeKind) -> console::StyledObject<String> {
    kind.prefix(&self::verb(kind))
}

/// Which block of the listing a line belongs to, and in which order the blocks print.
///
/// This is the listing's own order, not [`ChangeKind`]'s declaration order. A reinstall
/// changes nothing on disk, so it leads. The two version changes stay neighbors. An install
/// follows. A removal comes last, as the one irreversible kind. [`Tally::counted`] reads the
/// same ranking, so the summary line and the listing cannot be read in two different orders.
///
/// `piko history` keeps [`ChangeKind`]'s own order. It reports one transaction at a time, and
/// has no blocks to sort.
const fn group_rank(kind: ChangeKind) -> u8 {
    match kind {
        ChangeKind::Reinstall => 0,
        ChangeKind::Upgrade => 1,
        ChangeKind::Downgrade => 2,
        ChangeKind::Install => 3,
        ChangeKind::Remove => 4,
    }
}

/// How many steps of each kind a plan has. Tallied once while [`print_steps`] prints the
/// listing, so the summary line does not walk `built.steps()` a second time.
#[derive(Default)]
struct Tally {
    install: usize,
    upgrade: usize,
    downgrade: usize,
    reinstall: usize,
    remove: usize,
}

impl Tally {
    fn bump(&mut self, kind: ChangeKind) {
        let count = match kind {
            ChangeKind::Install => &mut self.install,
            ChangeKind::Upgrade => &mut self.upgrade,
            ChangeKind::Downgrade => &mut self.downgrade,
            ChangeKind::Reinstall => &mut self.reinstall,
            ChangeKind::Remove => &mut self.remove,
        };
        *count = count.saturating_add(1);
    }

    /// Every non-zero count, in the order [`group_rank`] gives the listing's blocks —
    /// reinstall, upgrade, downgrade, install, remove.
    fn counted(&self) -> impl Iterator<Item = (ChangeKind, usize)> {
        [
            (ChangeKind::Reinstall, self.reinstall),
            (ChangeKind::Upgrade, self.upgrade),
            (ChangeKind::Downgrade, self.downgrade),
            (ChangeKind::Install, self.install),
            (ChangeKind::Remove, self.remove),
        ]
        .into_iter()
        .filter(|(_, count)| *count > 0)
    }
}

/// One line of the [`Format::Full`] listing, rendered before anything is ordered or printed.
///
/// `version` is the package's own version for an install and a removal. For a change it is the
/// installed version being replaced, whose new version is `new_version`.
///
/// Materializing the whole listing is what lets it be grouped by [`group_rank`] and sorted by
/// name, without disturbing [`Plan::steps`]. That slice is the commit engine's execution
/// order. There, removals-first and dependencies-before-dependents is a correctness
/// invariant rather than a presentation choice.
#[derive(Debug)]
struct Row {
    kind: ChangeKind,
    name: String,
    version: String,
    new_version: Option<String>,
    /// The repository the package comes from. Empty for a removal and a package file.
    repository: String,
    /// What the step downloads, already rendered. Empty when it downloads nothing: a removal,
    /// a package file, or a package already in the cache.
    download: String,
    /// The cause lines that follow this one, already rendered. Empty unless `--explain` asked
    /// for them. They are resolved here, where the step's [`SolvableId`] is in hand, rather
    /// than carried through [`order_rows`] as an id to look up again.
    cause: Vec<String>,
}

/// Every step of `built`, rendered into a [`Row`], in [`Plan::steps`] order.
///
/// What each step does, its versions and its download are
/// [`piko_db::solve::describe_steps`]'s answer, the one every frontend shows.
fn rows(
    universe: &Universe<'_>,
    built: &Plan,
    cache: &dyn PackageCache,
    explanation: Option<&PlanExplanation>,
) -> Vec<Row> {
    describe_steps(universe, built, explanation, cache)
        .into_iter()
        .map(|step| {
            let cause = explanation
                .map(|explanation| cause_lines(universe, explanation, step.package))
                .unwrap_or_default();
            let (version, new_version) = match step.from {
                Some(from) => (from, Some(step.version)),
                None => (step.version, None),
            };
            let download = match step.download {
                0 => String::new(),
                bytes => crate::output::human_size(bytes),
            };
            Row {
                kind: step.kind.into(),
                name: step.name,
                version,
                new_version,
                repository: step.repository.unwrap_or_default(),
                download,
                cause,
            }
        })
        .collect()
}

/// Orders `rows` the way the listing prints them: by [`group_rank`], then by name inside each
/// block.
///
/// A long transaction is read one kind at a time. "What is being removed?" is a different
/// question from "what is being upgraded?". And a name is what a reader looks a package up by.
/// The sort is stable, so anything the two keys tie on keeps [`Plan::steps`] order.
fn order_rows(rows: &mut [Row]) {
    rows.sort_by(|a, b| {
        group_rank(a.kind).cmp(&group_rank(b.kind)).then_with(|| a.name.cmp(&b.name))
    });
}

/// How wide each column needs to be for every line to line up. See [`print_steps`].
#[derive(Debug, Default, Eq, PartialEq)]
struct Widths {
    name: usize,
    /// An install's and a removal's own version, and a change's old version alike: they all
    /// print in the same column. A change's new version always follows right after, so padding
    /// that column consistently keeps every arrow, and what follows it, aligned too.
    version: usize,
    /// The longest new version. 0 when the plan changes no installed package.
    new_version: usize,
    /// The longest repository name.
    repository: usize,
    /// The longest download size. The column is right-aligned, so the units line up.
    download: usize,
}

impl Widths {
    fn of(rows: &[Row]) -> Self {
        let mut widths = Self::default();
        for row in rows {
            widths.name = widths.name.max(row.name.len());
            widths.version = widths.version.max(row.version.len());
            widths.new_version =
                widths.new_version.max(row.new_version.as_ref().map_or(0, String::len));
            widths.repository = widths.repository.max(console::measure_text_width(&row.repository));
            widths.download = widths.download.max(console::measure_text_width(&row.download));
        }
        widths
    }

    /// The repository and the download columns of `row`, with the padding that brings them past
    /// the longest pair of versions. The line ends at its last value, with no trailing space.
    fn origin_cells(&self, row: &Row) -> String {
        const ARROW: usize = " -> ".len();
        if row.repository.is_empty() && row.download.is_empty() {
            return String::new();
        }
        let widest = if self.new_version == 0 { 0 } else { ARROW.saturating_add(self.new_version) };
        let taken = row.new_version.as_ref().map_or(0, |new| ARROW.saturating_add(new.len()));
        let mut cells = " ".repeat(widest.saturating_sub(taken).saturating_add(2));
        cells.push_str(&console::style(&row.repository).dim().to_string());
        if !row.download.is_empty() {
            let gap = if self.repository == 0 { 0 } else { 2 };
            let padding = self
                .repository
                .saturating_sub(console::measure_text_width(&row.repository))
                .saturating_add(gap)
                .saturating_add(self.download)
                .saturating_sub(console::measure_text_width(&row.download));
            cells.push_str(&" ".repeat(padding));
            cells.push_str(&console::style(&row.download).dim().to_string());
        }
        cells
    }
}

/// Prints a plan's steps and summary, without its diagnostics.
///
/// Split out from [`render`] so `cmd::txn`'s `install`/`remove` can show the same listing
/// before asking the user to confirm. Those paths already print diagnostics themselves; calling
/// [`render`] there would print them twice.
///
/// [`Format::Full`] groups the listing by kind (see [`order_rows`]). [`Format::Names`] prints
/// [`Plan::steps`] order untouched. It is the oracle for `pacman -Sp --print-format '%n'` and
/// `pacman -R --print`, both of which print the transaction in the order it runs.
///
/// `cache` is the one the plan was assembled with, so the sizes of the lines add up to the size
/// of the summary.
pub(crate) fn print_steps(
    universe: &Universe<'_>,
    built: &Plan,
    format: Format,
    cache: &dyn PackageCache,
    explanation: Option<&PlanExplanation>,
    out: &mut impl std::io::Write,
) -> ExitCode {
    if format == Format::Names {
        for step in built.steps() {
            let name = universe
                .get(step.subject())
                .map_or_else(|| tr!("cli-unknown"), |package| package.name().to_string());
            emit!(out, "{name}");
        }
        return ExitCode::SUCCESS;
    }

    let mut listing = rows(universe, built, cache, explanation);
    order_rows(&mut listing);
    let widths = Widths::of(&listing);
    let (name_width, version_width) = (widths.name, widths.version);

    let mut tally = Tally::default();
    for row in &listing {
        let Row { kind, name, version, new_version, cause, .. } = row;
        tally.bump(*kind);
        let origin = widths.origin_cells(row);
        // Padded before styling, not after. A `StyledObject` writes its ANSI codes straight
        // through `write!`, not `Formatter::pad`. So an outer `{:width$}` around a styled value
        // pads the wrong thing, or silently does not pad at all. Padding the plain string first
        // is always correct.
        match new_version {
            None => emit!(
                out,
                "{} {name:name_width$} {}{origin}",
                prefix(*kind),
                kind.style().apply_to(format!("{version:<version_width$}"))
            ),
            Some(new) => emit!(
                out,
                "{} {name:name_width$} {} -> {}{origin}",
                prefix(*kind),
                console::style(format!("{version:<version_width$}")).dim(),
                kind.style().apply_to(new)
            ),
        }
        for line in cause {
            emit!(out, "{line}");
        }
    }

    emit!(out, "");
    let counts = tally
        .counted()
        .map(|(kind, count)| kind.style().apply_to(self::tally(kind, count)).to_string())
        .collect::<Vec<_>>()
        .join(", ");
    // The download clause is dropped when nothing has to be fetched, instead of printed as "0 B".
    // `Plan::assemble` receives the cache directories, so a zero means that every candidate is
    // already downloaded.
    let download = if built.download_size() == 0 {
        String::new()
    } else {
        let size = crate::output::human_size(built.download_size());
        format!(" — {}", tr!("plan-download-size", size = size))
    };
    let installed =
        tr!("plan-installed-size", size = signed_size(built.installed_size_delta()).to_string());
    emit!(out, "{counts}{download} — {installed}");

    ExitCode::SUCCESS
}

/// Renders a signed byte count, so a transaction that frees space reads as such. Colored to
/// match: green for a net decrease, amber for a net increase. These are the same tones
/// [`ChangeKind::style`] uses for a removal-flavored and an install-flavored number.
fn signed_size(delta: i64) -> console::StyledObject<String> {
    if delta < 0 {
        console::Style::new()
            .green()
            .apply_to(format!("-{}", crate::output::human_size(delta.unsigned_abs())))
    } else {
        console::Style::new()
            .yellow()
            .apply_to(format!("+{}", crate::output::human_size(delta.unsigned_abs())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(kind: ChangeKind, name: &str) -> Row {
        Row {
            kind,
            name: name.to_owned(),
            version: "1-1".to_owned(),
            new_version: None,
            repository: String::new(),
            download: String::new(),
            cause: Vec::new(),
        }
    }

    #[test]
    fn the_listing_groups_by_kind_and_sorts_each_block_by_name() {
        // Deliberately interleaved, the way `Plan::steps` hands them over: removals first,
        // then everything else in dependency order.
        let mut rows = vec![
            row(ChangeKind::Remove, "zsh"),
            row(ChangeKind::Remove, "acl"),
            row(ChangeKind::Install, "vim"),
            row(ChangeKind::Upgrade, "bash"),
            row(ChangeKind::Install, "curl"),
            row(ChangeKind::Downgrade, "glibc"),
            row(ChangeKind::Reinstall, "pacman"),
            row(ChangeKind::Upgrade, "awk"),
            row(ChangeKind::Reinstall, "coreutils"),
        ];
        order_rows(&mut rows);

        let seen: Vec<_> = rows.iter().map(|r| (r.kind, r.name.as_str())).collect();
        assert_eq!(
            seen,
            vec![
                (ChangeKind::Reinstall, "coreutils"),
                (ChangeKind::Reinstall, "pacman"),
                (ChangeKind::Upgrade, "awk"),
                (ChangeKind::Upgrade, "bash"),
                (ChangeKind::Downgrade, "glibc"),
                (ChangeKind::Install, "curl"),
                (ChangeKind::Install, "vim"),
                (ChangeKind::Remove, "acl"),
                (ChangeKind::Remove, "zsh"),
            ]
        );
    }

    /// The sizes end in one column, past the longest pair of versions, and a step that
    /// downloads nothing adds no trailing space.
    #[test]
    fn the_download_sizes_line_up_after_the_versions() {
        let sized = |new: Option<&str>, download: &str| Row {
            new_version: new.map(str::to_owned),
            download: download.to_owned(),
            ..row(ChangeKind::Upgrade, "app")
        };
        let rows =
            [sized(Some("10-1"), "9 B"), sized(Some("2-1"), "1.00 MiB"), sized(None, "20.00 KiB")];
        let widths = Widths::of(&rows);

        let ends: Vec<usize> = rows
            .iter()
            .map(|row| {
                let versions = row.new_version.as_ref().map_or(0, |new| " -> ".len() + new.len());
                versions + console::measure_text_width(&widths.origin_cells(row))
            })
            .collect();
        assert_eq!(ends, [19, 19, 19]);
        assert_eq!(widths.origin_cells(&sized(Some("2-1"), "")), "");

        // With no change in the plan, the column follows the one version.
        let install = [sized(None, "9 B")];
        assert_eq!(
            console::strip_ansi_codes(&Widths::of(&install).origin_cells(&install[0])),
            "  9 B"
        );
    }

    /// The repository follows the versions in a column of its own, before the size. A step with a
    /// repository and no download ends at the repository.
    #[test]
    fn the_repository_is_a_column_between_the_versions_and_the_size() {
        let from = |new: &str, repository: &str, download: &str| Row {
            new_version: Some(new.to_owned()),
            repository: repository.to_owned(),
            download: download.to_owned(),
            ..row(ChangeKind::Upgrade, "app")
        };
        let rows = [
            from("10-1", "core", "9 B"),
            from("2-1", "multilib", "10 B"),
            from("2-1", "extra", ""),
            from("2-1", "", "8 B"),
        ];
        let widths = Widths::of(&rows);
        let cells: Vec<String> = rows
            .iter()
            .map(|row| console::strip_ansi_codes(&widths.origin_cells(row)).into_owned())
            .collect();
        assert_eq!(
            cells,
            ["  core       9 B", "   multilib  10 B", "   extra", "              8 B"]
        );
    }

    #[test]
    fn the_summary_counts_in_the_same_order_as_the_listing() {
        let tally = Tally { install: 2, upgrade: 1, downgrade: 0, reinstall: 3, remove: 4 };

        let counted: Vec<_> = tally.counted().collect();
        assert_eq!(
            counted,
            vec![
                (ChangeKind::Reinstall, 3),
                (ChangeKind::Upgrade, 1),
                (ChangeKind::Install, 2),
                (ChangeKind::Remove, 4),
            ],
            "a zero count is dropped, and the rest follow `group_rank`"
        );
    }
}
