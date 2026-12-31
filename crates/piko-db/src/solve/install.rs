//! Planning an install: from the targets a user named to an assembled [`Plan`].
//!
//! `piko plan`, `piko install` and `piko update` plan through [`plan_install`]. A second
//! frontend gets the same resolution order, the same group and provider questions, and the
//! same answers to them, without re-deriving the sequence. What a frontend supplies is the
//! asking: [`InstallQuestions`]. A library cannot prompt, so every question comes back to the
//! caller as data, and the caller's answer comes back in.

use std::collections::{HashMap, HashSet};

use crate::solve::encode::conflicting;
use crate::solve::justify::relation_text;
use crate::solve::{
    Ambiguity, AmbiguityReport, BlockedReplacement, Diagnosis, Expansion, GroupChoice, GroupTarget,
    IgnoredTarget, IgnoredUpgrade, PackageCache, Plan, PlanExplanation, Planned, ProviderChoice,
    RemovalCause, Request, Solvable, SolvableId, TargetResolutionFailure, Universe, ambiguities,
    explain_plan, resolve_targets, solve_with_removals,
};
use crate::{Error, Limits};

/// The questions an install plan can raise, and the notices it gives on the way.
///
/// [`plan_install`] calls these in a fixed order: [`InstallQuestions::groups`] once, when a
/// target names a group; [`InstallQuestions::resolved`] once; then
/// [`InstallQuestions::provider`] per provider question, round by round, while the solution
/// still raises one.
pub trait InstallQuestions {
    /// Says what the targets resolved to, before anything is solved.
    ///
    /// Called once, after the group answers are applied and the sysupgrade targets are added.
    fn resolved(&mut self, _universe: &Universe<'_>, _notes: &ResolutionNotes<'_>) {}

    /// Answers which members of each group target to install.
    ///
    /// Called only when a target names a group. `None` takes every group whole, and resolves
    /// nothing a second time.
    fn groups(
        &mut self,
        universe: &Universe<'_>,
        groups: &[GroupTarget],
    ) -> Option<Vec<GroupChoice>>;

    /// Whether this frontend answers provider questions at all.
    ///
    /// When `false`, every question takes libalpm's own default, `use_index = 0`: the first
    /// provider in repository priority order. [`InstallPlan::defaulted`] then lists them, so
    /// the frontend can say a choice was made on its behalf.
    fn asks_providers(&self) -> bool;

    /// Answers one provider question.
    ///
    /// `relation` is the `%DEPENDS%` entry the question is about, verbatim. The providers are
    /// in preference order, and the first is libalpm's default. An answer that is not one of
    /// them takes that default.
    ///
    /// A question whose `relation` an earlier answer covers is not asked again. The earlier
    /// answer is applied, if it is still among the providers.
    fn provider(
        &mut self,
        universe: &Universe<'_>,
        question: &Ambiguity,
        relation: &str,
    ) -> SolvableId;

    /// Says that the bound withheld `count` further provider questions this round. Each one
    /// takes its default.
    fn withheld(&mut self, _count: usize) {}
}

/// The frontend that asks nothing: every group whole, every provider question at its default.
///
/// This is `piko plan`, and what an unattended `--noconfirm` run answers.
#[derive(Clone, Copy, Debug, Default)]
pub struct Defaults;

impl InstallQuestions for Defaults {
    fn groups(&mut self, _: &Universe<'_>, _: &[GroupTarget]) -> Option<Vec<GroupChoice>> {
        None
    }

    fn asks_providers(&self) -> bool {
        false
    }

    fn provider(&mut self, _: &Universe<'_>, question: &Ambiguity, _: &str) -> SolvableId {
        // Unreachable: `asks_providers` is false. The default answer stands anyway.
        question.providers.first().copied().unwrap_or(question.dependent)
    }
}

/// What the targets resolved to, for [`InstallQuestions::resolved`].
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct ResolutionNotes<'a> {
    /// What each glob target selected, in the order the targets were given.
    pub expansions: &'a [Expansion],
    /// The members of a group or pattern target that `IgnorePkg`/`IgnoreGroup` left out.
    pub ignored: &'a [IgnoredTarget],
    /// Every group target. Each one is whole unless [`InstallQuestions::groups`] answered.
    pub groups: &'a [GroupTarget],
    /// The upgrades a sysupgrade did not make because a package is ignored.
    pub ignored_upgrades: &'a [IgnoredUpgrade],
    /// The replacements a sysupgrade did not make because the transaction already holds another
    /// package of that name.
    pub blocked_replacements: &'a [BlockedReplacement],
}

/// How to plan an install.
#[derive(Clone, Copy, Debug, Default)]
pub struct InstallOptions {
    /// `--needed`: drop a named target already at the version that would be installed.
    pub needed: bool,
    /// `-u`: also upgrade every installed package the repositories have moved on from.
    /// `Some(true)` is `-uu`, which accepts an older repository version.
    pub sysupgrade: Option<bool>,
    /// Also say why each step is in the plan.
    pub explain: bool,
}

/// A planned install.
#[derive(Debug)]
#[non_exhaustive]
pub struct InstallPlan {
    /// The steps, their order, their sizes, and what the planner noticed.
    pub plan: Plan,
    /// The targets named before a sysupgrade added its own.
    ///
    /// These decide `Explicit` against `Depend` for a fresh install. A package `-u` pulled in on
    /// its own was not named by anyone.
    pub explicit: Vec<SolvableId>,
    /// The provider questions the plan answered with their defaults, because the frontend
    /// asks none. Empty when it asks.
    pub defaulted: AmbiguityReport,
    /// Why each step is in the plan, when [`InstallOptions::explain`] asked for it.
    pub explanation: Option<PlanExplanation>,
}

/// Why an install could not be planned.
#[derive(Debug)]
#[non_exhaustive]
pub enum InstallFailure {
    /// A target resolved to nothing installable.
    Target(TargetResolutionFailure),
    /// The request has no solution.
    ///
    /// Boxed, as [`crate::solve::RemovalFailure::WouldBreakSystem`] is, because a diagnosis
    /// carries a fact listing and a remedy list.
    Unsatisfiable(Box<Diagnosis>),
    /// The transaction breaks a dependency of an installed package that no conflict removes.
    ///
    /// libalpm refuses the same way, with `ALPM_ERR_UNSATISFIED_DEPS` (`sync.c`).
    BreaksDependencies(BrokenRequirements),
    /// The universe holds fewer package-file candidates than it was given.
    ///
    /// Nothing filters a file candidate out, so this is a broken invariant, checked rather
    /// than assumed. Targeting the files by name instead would install a repository package
    /// in their place.
    LostFileCandidate,
    /// The planner itself failed.
    Planner(Box<Error>),
}

/// The dependencies of installed packages that an install breaks.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub struct BrokenRequirements {
    /// Each dependency, sorted by the package that needs it, up to [`Limits::explain_max_facts`].
    ///
    /// A package that only needs a package of this list is not in it.
    pub shown: Vec<BrokenRequirement>,
    /// How many more [`Limits::explain_max_facts`] withheld.
    pub dropped: usize,
}

/// A dependency of an installed package that an install breaks.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct BrokenRequirement {
    /// The installed package that needs it.
    pub package: String,
    /// The `%DEPENDS%` entry, verbatim.
    pub relation: String,
    /// The installed package that satisfies it now.
    pub satisfier: String,
    /// The version of [`Self::satisfier`] that the transaction installs, which does not satisfy it.
    /// `None` when the transaction removes the package.
    pub incoming: Option<String>,
}

/// The packages of `kept` that the targets bring in: the targets, and what satisfies their
/// dependencies.
///
/// The solver can bring in another package, to replace a provider that the transaction breaks.
/// libalpm never looks for such a substitute.
fn wanted(
    universe: &Universe<'_>,
    request: &Request,
    kept: &HashSet<SolvableId>,
) -> HashSet<SolvableId> {
    let mut wanted: HashSet<SolvableId> = HashSet::new();
    let mut queue: Vec<SolvableId> = request.targets().to_vec();
    while let Some(id) = queue.pop() {
        if !kept.contains(&id) || !wanted.insert(id) {
            continue;
        }
        let Some(solvable) = universe.get(id).filter(|solvable| !solvable.is_installed()) else {
            continue;
        };
        for dep in solvable.depends().unwrap_or(&[]) {
            queue.extend(universe.satisfiers(dep));
        }
    }
    wanted
}

/// The dependencies that `planned` breaks to do what `request` asks. `None` when each removal has a
/// reason.
///
/// A `%REPLACES%`, the caller, or a conflict with a package that the targets bring in justifies a
/// removal. The conflict with a substitute does not. The list is empty when a removal has no reason
/// and no dependency explains it.
///
/// [`solve_with_removals`] removes the packages that need a package it takes away, because `-Rc`
/// asks for that. An install never does.
fn broken_dependencies(
    universe: &Universe<'_>,
    request: &Request,
    planned: &Planned,
) -> Option<Vec<BrokenRequirement>> {
    let suspect = |cause: &RemovalCause| {
        matches!(
            cause,
            RemovalCause::Cascaded { .. } | RemovalCause::Blocking | RemovalCause::Conflicts { .. }
        )
    };
    if !planned.removal_causes.values().any(suspect) {
        return None;
    }

    let kept: HashSet<SolvableId> = planned.selected.iter().copied().collect();
    let wanted = wanted(universe, request, &kept);
    // The cause names one conflict, and the package can be in another one.
    let justified = |id: SolvableId| {
        conflicting(&planned.encoded, &kept, id).any(|with| wanted.contains(&with))
    };
    let unjustified: HashSet<SolvableId> = planned
        .removal_causes
        .iter()
        .filter(|(id, cause)| match cause {
            RemovalCause::Conflicts { .. } => !justified(**id),
            cause => suspect(cause),
        })
        .map(|(id, _)| *id)
        .collect();
    if unjustified.is_empty() {
        return None;
    }

    // One that goes for a reason of its own comes first, and then the ones that need it say
    // nothing more. In a cycle, no package has a reason of its own, and each one is named.
    let removed = || unjustified.iter().copied();
    let is_kept = |id| kept.contains(&id);
    let mut broken = broken_by(universe, removed(), &is_kept, &|id| !unjustified.contains(&id));
    if broken.is_empty() {
        broken = broken_by(universe, removed(), &is_kept, &|_| true);
    }
    if broken.is_empty() {
        // Each package that goes has what it needs, so it makes room for a substitute. The
        // dependency that the substitute satisfies is the one that breaks.
        let is_installed = |id| universe.get(id).is_some_and(|package| package.is_installed());
        let staying = kept.iter().copied().filter(|id| is_installed(*id));
        let asked = |id| is_kept(id) && (is_installed(id) || wanted.contains(&id));
        broken = broken_by(universe, staying, &asked, &|_| true);
    }
    broken.sort_by(|a, b| (&a.package, &a.relation).cmp(&(&b.package, &b.relation)));
    Some(broken)
}

/// The dependencies of `packages` that nothing which `answers` accepts satisfies, and that an
/// installed package which `names` accepts satisfies now.
fn broken_by(
    universe: &Universe<'_>,
    packages: impl Iterator<Item = SolvableId>,
    answers: &dyn Fn(SolvableId) -> bool,
    names: &dyn Fn(SolvableId) -> bool,
) -> Vec<BrokenRequirement> {
    let mut broken = Vec::new();
    for package in packages.filter_map(|id| universe.get(id)) {
        for dep in package.installed_depends().unwrap_or(&[]) {
            let satisfiers = universe.satisfiers(dep);
            if satisfiers.iter().any(|id| answers(*id)) {
                continue;
            }
            let Some(satisfier) = satisfiers
                .iter()
                .filter(|id| names(**id))
                .filter_map(|id| universe.get(*id))
                .find(Solvable::is_installed)
            else {
                continue;
            };
            let incoming = universe
                .candidates_named(satisfier.name().as_ref())
                .iter()
                .filter(|id| answers(**id))
                .find_map(|id| universe.get(*id));
            broken.push(BrokenRequirement {
                package: package.name().to_string(),
                relation: dep.to_string(),
                satisfier: satisfier.name().to_string(),
                incoming: incoming.map(|solvable| solvable.version().to_string()),
            });
        }
    }
    broken
}

/// Plans installing `names` and every package file `universe` holds, as `piko install` does.
///
/// The order is fixed, and it is the order the result depends on:
///
/// 1. `names` resolve through [`resolve_targets`]: a literal first, a `%GROUPS%` group
///    second, a glob pattern rewritten ahead of both.
/// 2. A group target is asked about. The answers settle the target list, not a clause inside
///    the solve, so the names resolve a second time with them. That second call cannot find a
///    group the first did not: expansion reads the universe and the names, never the answers.
/// 3. Each package file is targeted by its id, never by its name. A name resolves to
///    whichever candidate the universe prefers, which is the file only by construction.
/// 4. The targets named so far are kept as [`InstallPlan::explicit`]. A sysupgrade then adds
///    its upgrades and its `%REPLACES%` pairs.
/// 5. The request is solved, and each provider question the solution raises is asked. An
///    answer narrows its requirement to one satisfier, so it is never raised again, and the
///    set of requirements the cone can raise does not depend on the answers. So each round
///    adds at least one answer, and the rounds run out. A round that adds none ends the loop,
///    so a frontend that repeats its answers cannot keep it going.
/// 6. A solution that would remove an installed package only because its dependency breaks is
///    refused, as pacman refuses it. A package in a conflict can still be removed.
///
/// An answer is remembered by the text of the `%DEPENDS%` entry it answered. A later question
/// about the same text takes it without asking, if the answer can still satisfy it. That is
/// libalpm's accumulated package list answering the later occurrences (`deps.c:816`). It also
/// makes two dependents raising the same dependency in one round one question.
///
/// `cache` decides only the download size the plan reports.
///
/// # Errors
///
/// [`InstallFailure`], naming the first thing that stopped the plan.
pub fn plan_install(
    universe: &Universe<'_>,
    names: &[String],
    options: InstallOptions,
    questions: &mut dyn InstallQuestions,
    cache: &dyn PackageCache,
    limits: &Limits,
) -> Result<InstallPlan, InstallFailure> {
    let base = Request::new().needed(options.needed);
    let mut resolution =
        resolve_targets(universe, base.clone(), names, limits).map_err(InstallFailure::Target)?;
    if !resolution.groups.is_empty()
        && let Some(choices) = questions.groups(universe, &resolution.groups)
    {
        let mut answered = base;
        for choice in choices {
            answered = answered.choose_group(choice);
        }
        resolution =
            resolve_targets(universe, answered, names, limits).map_err(InstallFailure::Target)?;
    }

    let mut request = resolution.request;
    let file_ids = universe.file_candidates();
    if file_ids.len() != universe.files_named() {
        return Err(InstallFailure::LostFileCandidate);
    }
    for id in file_ids {
        request = request.target(id);
    }

    let explicit = request.targets().to_vec();
    if let Some(downgrade) = options.sysupgrade {
        request = request.with_sysupgrade(universe, downgrade);
    }
    questions.resolved(
        universe,
        &ResolutionNotes {
            expansions: &resolution.expansions,
            ignored: &resolution.ignored,
            groups: &resolution.groups,
            ignored_upgrades: request.ignored_upgrades(),
            blocked_replacements: request.blocked_replacements(),
        },
    );

    let mut remembered: HashMap<String, SolvableId> = HashMap::new();
    let mut given: Vec<ProviderChoice> = Vec::new();
    let (planned, defaulted) = loop {
        let planned = match solve_with_removals(universe, &request, limits) {
            Ok(Ok(planned)) => planned,
            Ok(Err(encoded)) => {
                return Err(InstallFailure::Unsatisfiable(Box::new(
                    encoded.diagnose(universe, limits),
                )));
            }
            Err(error) => return Err(InstallFailure::Planner(Box::new(error))),
        };

        let report = ambiguities(universe, &planned.encoded, &planned.selected, limits);
        if report.is_empty() || !questions.asks_providers() {
            break (planned, report);
        }

        let mut added = false;
        for question in report.found() {
            let Some(first) = question.providers.first().copied() else { continue };
            let relation = relation_text(universe, question.dependent, question.dependency);
            let chosen = match remembered.get(&relation) {
                // Only if it can still satisfy this requirement. The same text asked of a
                // different dependent can carry a different version constraint.
                Some(previous) if question.providers.contains(previous) => *previous,
                _ => {
                    let answer = questions.provider(universe, question, &relation);
                    if question.providers.contains(&answer) { answer } else { first }
                }
            };
            remembered.insert(relation, chosen);
            let choice = ProviderChoice {
                dependent: question.dependent,
                dependency: question.dependency,
                chosen,
            };
            if !given.contains(&choice) {
                given.push(choice);
                request = request.choose_provider(choice);
                added = true;
            }
        }
        if report.dropped() > 0 {
            questions.withheld(report.dropped());
        }
        if !added {
            break (planned, AmbiguityReport::default());
        }
    };

    if let Some(mut shown) = broken_dependencies(universe, &request, &planned) {
        if !shown.is_empty() {
            let dropped = shown.len().saturating_sub(limits.explain_max_facts);
            shown.truncate(limits.explain_max_facts);
            let broken = BrokenRequirements { shown, dropped };
            return Err(InstallFailure::BreaksDependencies(broken));
        }
        // No dependency to name. The request without any removal has no solution, and its
        // diagnosis says why.
        match solve_with_removals(universe, &request.clone().allow_removals(false), limits) {
            Ok(Ok(_)) => {}
            Ok(Err(encoded)) => {
                let diagnosis = encoded.diagnose(universe, limits);
                return Err(InstallFailure::Unsatisfiable(Box::new(diagnosis)));
            }
            Err(error) => return Err(InstallFailure::Planner(Box::new(error))),
        }
    }

    let explanation =
        options.explain.then(|| explain_plan(universe, &planned, &request, &defaulted));
    let plan = Plan::assemble(universe, &planned, &explicit, limits, cache);
    Ok(InstallPlan { plan, explicit, defaulted, explanation })
}

#[cfg(test)]
#[expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "a failing assertion in a test should abort it loudly"
)]
mod tests {
    use super::*;
    use crate::config::DbUsage;
    use crate::fixture::{BuiltScenario, PackageSpec, Scenario};
    use crate::solve::{NoCache, Step, UniverseOptions};

    fn universe(scenario: &BuiltScenario) -> Universe<'_> {
        Universe::build(
            scenario.local(),
            scenario.repos().iter().map(|db| (DbUsage::ALL, db)),
            UniverseOptions::new().limits(Limits::default()),
        )
        .unwrap()
    }

    /// The names every install or change step of `plan` puts on the system, sorted.
    fn installed(universe: &Universe<'_>, plan: &Plan) -> Vec<String> {
        let mut names: Vec<String> = plan
            .steps()
            .iter()
            .filter_map(Step::incoming)
            .map(|id| universe.get(id).unwrap().name().to_string())
            .collect();
        names.sort();
        names
    }

    fn plan(
        universe: &Universe<'_>,
        names: &[&str],
        options: InstallOptions,
        questions: &mut dyn InstallQuestions,
    ) -> Result<InstallPlan, InstallFailure> {
        let names: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
        plan_install(universe, &names, options, questions, &NoCache, &Limits::default())
    }

    /// A frontend that answers from a script, and records what it was asked.
    #[derive(Default)]
    struct Scripted {
        groups: Option<Vec<(&'static str, Vec<&'static str>)>>,
        providers: Vec<&'static str>,
        asked: Vec<String>,
        notes: usize,
    }

    impl InstallQuestions for Scripted {
        fn resolved(&mut self, _: &Universe<'_>, _: &ResolutionNotes<'_>) {
            self.notes = self.notes.saturating_add(1);
        }

        fn groups(
            &mut self,
            universe: &Universe<'_>,
            groups: &[GroupTarget],
        ) -> Option<Vec<GroupChoice>> {
            let script = self.groups.as_ref()?;
            Some(
                groups
                    .iter()
                    .map(|group| {
                        let keep = script
                            .iter()
                            .find(|(name, _)| *name == group.name)
                            .map(|(_, keep)| keep.clone())
                            .unwrap_or_default();
                        let chosen = group
                            .members
                            .iter()
                            .copied()
                            .filter(|id| keep.contains(&universe.get(*id).unwrap().name().as_ref()))
                            .collect();
                        GroupChoice { group: group.name.clone(), chosen }
                    })
                    .collect(),
            )
        }

        fn asks_providers(&self) -> bool {
            true
        }

        fn provider(
            &mut self,
            universe: &Universe<'_>,
            question: &Ambiguity,
            relation: &str,
        ) -> SolvableId {
            self.asked.push(relation.to_owned());
            let wanted = self.providers.get(self.asked.len().saturating_sub(1)).copied();
            question
                .providers
                .iter()
                .copied()
                .find(|id| Some(universe.get(*id).unwrap().name().as_ref()) == wanted)
                .unwrap_or(question.providers[0])
        }
    }

    /// Two providers for `sh`: `bash` first in priority order, `dash` second.
    fn two_shells() -> BuiltScenario {
        Scenario::new()
            .repo(
                "core",
                [
                    PackageSpec::new("app", "1.0.0-1").depends(["sh"]),
                    PackageSpec::new("tool", "1.0.0-1").depends(["sh"]),
                    PackageSpec::new("bash", "5.0.0-1").provides(["sh"]),
                    PackageSpec::new("dash", "0.5.0-1").provides(["sh"]),
                ],
            )
            .build()
    }

    #[test]
    fn an_answered_provider_is_the_one_installed() {
        let scenario = two_shells();
        let universe = universe(&scenario);
        let mut questions = Scripted { providers: vec!["dash"], ..Scripted::default() };

        let planned = plan(&universe, &["app"], InstallOptions::default(), &mut questions).unwrap();

        assert_eq!(installed(&universe, &planned.plan), ["app", "dash"]);
        assert_eq!(questions.asked, ["sh"]);
        assert!(planned.defaulted.is_empty());
        assert_eq!(questions.notes, 1, "`resolved` is called exactly once");
    }

    /// libalpm's accumulated package list answers the second occurrence of `sh`. So one
    /// answer serves both dependents, and nothing is asked twice.
    #[test]
    fn one_answer_serves_every_dependent_of_the_same_relation() {
        let scenario = two_shells();
        let universe = universe(&scenario);
        let mut questions = Scripted { providers: vec!["dash"], ..Scripted::default() };

        let planned =
            plan(&universe, &["app", "tool"], InstallOptions::default(), &mut questions).unwrap();

        assert_eq!(installed(&universe, &planned.plan), ["app", "dash", "tool"]);
        assert_eq!(questions.asked, ["sh"], "the same relation is asked once");
    }

    /// `Defaults` asks nothing and reports what it took, so a preview can say so.
    #[test]
    fn defaults_take_the_first_provider_and_report_it() {
        let scenario = two_shells();
        let universe = universe(&scenario);

        let planned = plan(&universe, &["app"], InstallOptions::default(), &mut Defaults).unwrap();

        assert_eq!(installed(&universe, &planned.plan), ["app", "bash"]);
        assert_eq!(planned.defaulted.found().len(), 1);
    }

    /// A frontend whose answers change nothing cannot keep the loop going.
    #[test]
    fn a_round_that_adds_no_answer_ends_the_loop() {
        struct Stubborn;
        impl InstallQuestions for Stubborn {
            fn groups(&mut self, _: &Universe<'_>, _: &[GroupTarget]) -> Option<Vec<GroupChoice>> {
                None
            }
            fn asks_providers(&self) -> bool {
                true
            }
            fn provider(&mut self, _: &Universe<'_>, question: &Ambiguity, _: &str) -> SolvableId {
                question.providers[0]
            }
        }
        let scenario = two_shells();
        let universe = universe(&scenario);

        let planned = plan(&universe, &["app"], InstallOptions::default(), &mut Stubborn).unwrap();
        assert_eq!(installed(&universe, &planned.plan), ["app", "bash"]);
    }

    fn a_group() -> BuiltScenario {
        Scenario::new()
            .repo(
                "core",
                [
                    PackageSpec::new("editor", "1.0.0-1").groups(["tools"]),
                    PackageSpec::new("linker", "1.0.0-1").groups(["tools"]),
                ],
            )
            .build()
    }

    #[test]
    fn a_group_answer_narrows_the_targets() {
        let scenario = a_group();
        let universe = universe(&scenario);
        let mut questions =
            Scripted { groups: Some(vec![("tools", vec!["linker"])]), ..Scripted::default() };

        let planned =
            plan(&universe, &["tools"], InstallOptions::default(), &mut questions).unwrap();
        assert_eq!(installed(&universe, &planned.plan), ["linker"]);
    }

    /// No answer takes the group whole, as `pacman -S <group> --noconfirm` does.
    #[test]
    fn no_group_answer_takes_the_group_whole() {
        let scenario = a_group();
        let universe = universe(&scenario);

        let planned =
            plan(&universe, &["tools"], InstallOptions::default(), &mut Defaults).unwrap();
        assert_eq!(installed(&universe, &planned.plan), ["editor", "linker"]);
    }

    /// Choosing no member is an answer, not a target that does not exist.
    #[test]
    fn choosing_no_member_is_not_a_missing_target() {
        let scenario = a_group();
        let universe = universe(&scenario);
        let mut questions =
            Scripted { groups: Some(vec![("tools", Vec::new())]), ..Scripted::default() };

        let planned =
            plan(&universe, &["tools"], InstallOptions::default(), &mut questions).unwrap();
        assert!(planned.plan.steps().is_empty());
    }

    /// A package `-u` pulled in on its own was not named, so it is not explicit.
    #[test]
    fn explicit_targets_exclude_what_the_sysupgrade_added() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("old", "1.0.0-1"))
            .repo("core", [PackageSpec::new("old", "2.0.0-1"), PackageSpec::new("new", "1.0.0-1")])
            .build();
        let universe = universe(&scenario);
        let options = InstallOptions { sysupgrade: Some(false), ..InstallOptions::default() };

        let planned = plan(&universe, &["new"], options, &mut Defaults).unwrap();

        let explicit: Vec<String> = planned
            .explicit
            .iter()
            .map(|id| universe.get(*id).unwrap().name().to_string())
            .collect();
        assert_eq!(explicit, ["new"]);
        assert_eq!(installed(&universe, &planned.plan), ["new", "old"]);
    }

    #[test]
    fn an_unknown_target_is_a_target_failure() {
        let scenario = a_group();
        let universe = universe(&scenario);

        let failure =
            plan(&universe, &["absent"], InstallOptions::default(), &mut Defaults).unwrap_err();
        assert!(matches!(failure, InstallFailure::Target(_)), "got {failure:?}");
    }

    /// The broken dependencies of a refusal that lists each one.
    fn broken(failure: InstallFailure) -> Vec<BrokenRequirement> {
        let InstallFailure::BreaksDependencies(BrokenRequirements { shown, dropped: 0 }) = failure
        else {
            unreachable!("got {failure:?}")
        };
        shown
    }

    /// `poppler-glib` needs the exact version of `poppler`, and a desktop needs `poppler-glib`. A
    /// downgrade of `poppler` alone is refused, and names the one dependency that it breaks. When
    /// the matching `poppler-glib` is available, the plan takes it, and nothing breaks.
    #[test]
    fn an_install_that_breaks_a_dependency_is_refused() {
        let scenario = |count: usize| {
            let old = [
                PackageSpec::new("poppler", "1.0.0-1"),
                PackageSpec::new("poppler-glib", "1.0.0-1").depends(["poppler=1.0.0"]),
            ];
            Scenario::new()
                .installed(PackageSpec::new("poppler", "2.0.0-1"))
                .installed(PackageSpec::new("poppler-glib", "2.0.0-1").depends(["poppler=2.0.0"]))
                .installed(PackageSpec::new("desktop", "1.0.0-1").depends(["poppler-glib"]))
                .repo("old", old.into_iter().take(count))
                .build()
        };

        let alone = scenario(1);
        let universe = self::universe(&alone);
        let failure =
            plan(&universe, &["poppler"], InstallOptions::default(), &mut Defaults).unwrap_err();
        let broken = self::broken(failure);
        assert_eq!(
            broken,
            [BrokenRequirement {
                package: "poppler-glib".to_owned(),
                relation: "poppler=2.0.0".to_owned(),
                satisfier: "poppler".to_owned(),
                incoming: Some("1.0.0-1".to_owned()),
            }]
        );

        let both = scenario(2);
        let universe = self::universe(&both);
        let planned =
            plan(&universe, &["poppler"], InstallOptions::default(), &mut Defaults).unwrap();
        assert_eq!(installed(&universe, &planned.plan), ["poppler", "poppler-glib"]);
        assert_eq!(planned.plan.steps().len(), 2);
    }

    /// A conflict removes a package, and nothing else goes with it.
    #[test]
    fn a_conflict_removes_a_package_only_when_nothing_needs_it() {
        let scenario = |user: Option<PackageSpec>| {
            let scenario = Scenario::new()
                .installed(PackageSpec::new("old", "1.0.0-1"))
                .repo("core", [PackageSpec::new("new", "1.0.0-1").conflicts(["old"])]);
            user.into_iter().fold(scenario, Scenario::installed).build()
        };

        let free = scenario(None);
        let universe = self::universe(&free);
        let planned = plan(&universe, &["new"], InstallOptions::default(), &mut Defaults).unwrap();
        assert_eq!(planned.plan.steps().len(), 2);

        let needed = scenario(Some(PackageSpec::new("user", "1.0.0-1").depends(["old"])));
        let universe = self::universe(&needed);
        let failure =
            plan(&universe, &["new"], InstallOptions::default(), &mut Defaults).unwrap_err();
        let broken = self::broken(failure);
        assert_eq!(broken.len(), 1);
        assert_eq!((broken[0].package.as_str(), &broken[0].incoming), ("user", &None));
    }

    /// What `plan` does, in plan order: `+name` for a package that arrives or changes, and
    /// `-name` for one that leaves.
    fn changes(universe: &Universe<'_>, plan: &Plan) -> Vec<String> {
        let name = |id| universe.get(id).unwrap().name().to_string();
        plan.steps()
            .iter()
            .map(|step| match step {
                Step::Remove { package, .. } => format!("-{}", name(*package)),
                other => format!("+{}", name(other.incoming().unwrap())),
            })
            .collect()
    }

    /// Two installed packages can conflict: `pacman -Udd` lets them in, and so does a `%CONFLICTS%`
    /// that a later version adds. No transaction that touches neither has to settle it. One that
    /// changes the package that declares the conflict does.
    #[test]
    fn a_conflict_between_two_installed_packages_blocks_no_transaction() {
        for conflict in ["jack2", "jack"] {
            let scenario = Scenario::new()
                .installed(PackageSpec::new("pipewire-jack", "1.0.0-1").conflicts([conflict]))
                .installed(PackageSpec::new("jack2", "1.0.0-1").provides(["jack"]))
                .installed(PackageSpec::new("lib", "1.0.0-1"))
                .repo(
                    "core",
                    [
                        PackageSpec::new("tool", "1.0.0-1"),
                        PackageSpec::new("lib", "2.0.0-1"),
                        PackageSpec::new("pipewire-jack", "1.0.0-1").conflicts([conflict]),
                    ],
                )
                .build();
            let universe = universe(&scenario);

            let planned =
                plan(&universe, &["tool"], InstallOptions::default(), &mut Defaults).unwrap();
            assert_eq!(changes(&universe, &planned.plan), ["+tool"], "{conflict}");

            let upgrade = InstallOptions { sysupgrade: Some(false), ..InstallOptions::default() };
            let planned = plan(&universe, &[], upgrade, &mut Defaults).unwrap();
            assert_eq!(changes(&universe, &planned.plan), ["+lib"], "{conflict}");

            let planned =
                plan(&universe, &["pipewire-jack"], InstallOptions::default(), &mut Defaults)
                    .unwrap();
            assert_eq!(
                changes(&universe, &planned.plan),
                ["-jack2", "+pipewire-jack"],
                "{conflict}"
            );
        }
    }

    /// The refusal that `t` meets first is proved by learned clauses only, since both ways to
    /// provide `xy` end in a conflict of their own. The installed `i2` can still go, so the plan
    /// must find that out from the clauses those were learned from.
    #[test]
    fn a_removal_is_found_when_the_refusal_rests_on_learned_clauses() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("i1", "1-1"))
            .installed(PackageSpec::new("i2", "1-1"))
            .repo(
                "core",
                [
                    PackageSpec::new("i1", "2-1"),
                    PackageSpec::new("i2", "2-1"),
                    PackageSpec::new("t", "1-1").depends(["p"]),
                    PackageSpec::new("p1", "1-1")
                        .provides(["p"])
                        .conflicts(["i1<2"])
                        .depends(["xy"]),
                    PackageSpec::new("p2", "1-1").provides(["p"]).conflicts(["i2"]),
                    PackageSpec::new("x", "1-1").provides(["xy"]).depends(["m", "n"]),
                    PackageSpec::new("y", "1-1").provides(["xy"]).depends(["m2", "n2"]),
                    PackageSpec::new("m", "1-1").conflicts(["n"]),
                    PackageSpec::new("n", "1-1"),
                    PackageSpec::new("m2", "1-1").conflicts(["n2"]),
                    PackageSpec::new("n2", "1-1"),
                ],
            )
            .build();
        let universe = universe(&scenario);

        let planned = plan(&universe, &["t"], InstallOptions::default(), &mut Defaults).unwrap();
        assert_eq!(changes(&universe, &planned.plan), ["-i2", "+p2", "+t"]);
    }

    /// `other` could replace `manager` for `server`, and conflicts with it. Nobody asked for
    /// `other`, so the dependency that breaks is the answer.
    #[test]
    fn a_substitute_for_a_broken_package_justifies_no_removal() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("lib", "2.0.0-1"))
            .installed(
                PackageSpec::new("manager", "2.0.0-1").depends(["lib=2.0.0"]).provides(["session"]),
            )
            .installed(PackageSpec::new("server", "1.0.0-1").depends(["session"]))
            .repo(
                "core",
                [
                    PackageSpec::new("lib", "1.0.0-1"),
                    PackageSpec::new("other", "1.0.0-1")
                        .provides(["session"])
                        .conflicts(["manager"]),
                ],
            )
            .build();
        let universe = universe(&scenario);

        let failure =
            plan(&universe, &["lib"], InstallOptions::default(), &mut Defaults).unwrap_err();
        let broken = self::broken(failure);
        assert_eq!(broken.len(), 1);
        assert_eq!((broken[0].package.as_str(), broken[0].satisfier.as_str()), ("manager", "lib"));
    }

    /// `new` was asked for and conflicts with `old`, so `old` can go. That a substitute conflicts
    /// with it too changes nothing, whatever the order of the names.
    #[test]
    fn a_conflict_with_a_target_justifies_a_removal_whatever_else_conflicts() {
        for substitute in ["alt", "other"] {
            let substitutes =
                PackageSpec::new(substitute, "1.0.0-1").provides(["session"]).conflicts(["old"]);
            let scenario = Scenario::new()
                .installed(PackageSpec::new("old", "1.0.0-1").provides(["session"]))
                .installed(PackageSpec::new("server", "1.0.0-1").depends(["session"]))
                .repo("core", [PackageSpec::new("new", "1.0.0-1").conflicts(["old"]), substitutes])
                .build();
            let universe = universe(&scenario);
            let planned =
                plan(&universe, &["new"], InstallOptions::default(), &mut Defaults).unwrap();
            let mut expected = vec!["new", substitute];
            expected.sort_unstable();
            assert_eq!(installed(&universe, &planned.plan), expected);
        }
    }

    /// `alt` replaces `old` for `server`, and pushes `bystander` out. No dependency of `bystander`
    /// breaks, so the refusal names the one that needs a substitute.
    #[test]
    fn a_removal_for_a_substitute_names_the_dependency_it_repairs() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("old", "1.0.0-1").provides(["session"]))
            .installed(PackageSpec::new("server", "1.0.0-1").depends(["session"]))
            .installed(PackageSpec::new("bystander", "1.0.0-1"))
            .repo(
                "core",
                [
                    PackageSpec::new("new", "1.0.0-1").conflicts(["old"]),
                    PackageSpec::new("alt", "1.0.0-1")
                        .provides(["session"])
                        .conflicts(["bystander"]),
                ],
            )
            .build();
        let universe = universe(&scenario);
        let failure =
            plan(&universe, &["new"], InstallOptions::default(), &mut Defaults).unwrap_err();
        assert_eq!(
            self::broken(failure),
            [BrokenRequirement {
                package: "server".to_owned(),
                relation: "session".to_owned(),
                satisfier: "old".to_owned(),
                incoming: None,
            }]
        );
    }

    #[test]
    fn the_broken_dependencies_are_bounded_and_the_rest_is_counted() {
        let modules = (0..5).map(|index| {
            PackageSpec::new(&format!("module{index}"), "1.0.0-1").depends(["python<3.15"])
        });
        let scenario = modules
            .fold(Scenario::new(), Scenario::installed)
            .installed(PackageSpec::new("python", "3.14.0-1"))
            .repo("core", [PackageSpec::new("python", "3.15.0-1")])
            .build();
        let universe = universe(&scenario);
        let limits = Limits { explain_max_facts: 2, ..Limits::default() };
        let names = ["python".to_owned()];
        let options = InstallOptions::default();
        let failure = plan_install(&universe, &names, options, &mut Defaults, &NoCache, &limits);
        let Err(InstallFailure::BreaksDependencies(broken)) = failure else {
            unreachable!("got {failure:?}")
        };
        let packages: Vec<&str> = broken.shown.iter().map(|each| each.package.as_str()).collect();
        assert_eq!((packages, broken.dropped), (vec!["module0", "module1"], 3));
    }

    #[test]
    fn an_unsatisfiable_request_carries_its_diagnosis() {
        let scenario = Scenario::new()
            .repo("core", [PackageSpec::new("app", "1.0.0-1").depends(["missing"])])
            .build();
        let universe = universe(&scenario);

        let failure =
            plan(&universe, &["app"], InstallOptions::default(), &mut Defaults).unwrap_err();
        assert!(matches!(failure, InstallFailure::Unsatisfiable(_)), "got {failure:?}");
    }

    /// `lib>=2` has three providers, and each one is ruled out only after a decision: `lib`
    /// by the installed `a`, `p2` and `p3` by the installed `b`. The plan must still give
    /// `app` a provider, with the installed package that conflicts with it upgraded.
    #[test]
    fn a_requirement_with_three_providers_is_met_once_the_first_two_fall() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("a", "1.0.0-1").conflicts(["marker"]))
            .installed(PackageSpec::new("b", "1.0.0-1").conflicts(["p2", "p3"]))
            .repo(
                "core",
                [
                    PackageSpec::new("a", "2.0.0-1"),
                    PackageSpec::new("b", "2.0.0-1"),
                    PackageSpec::new("lib", "2.0.0-1").provides(["marker"]),
                    PackageSpec::new("p2", "1.0.0-1").provides(["lib=2.0.0-1"]),
                    PackageSpec::new("p3", "1.0.0-1").provides(["lib=2.0.0-1"]),
                    PackageSpec::new("app", "1.0.0-1").depends(["lib>=2"]),
                ],
            )
            .build();
        let universe = universe(&scenario);

        let planned = plan(&universe, &["app"], InstallOptions::default(), &mut Defaults).unwrap();

        let chosen = installed(&universe, &planned.plan);
        let valid = [["a", "app", "lib"], ["app", "b", "p2"], ["app", "b", "p3"]];
        assert!(
            valid.iter().any(|plan| chosen == plan),
            "`app` needs a provider it does not conflict with: {chosen:?}"
        );
    }

    /// A named target settles its own name, and the system upgrade leaves it alone. `core`'s
    /// `foo` would be the upgrade, but the target asks for an older one from `extra`.
    #[test]
    fn a_sysupgrade_leaves_a_named_target_to_its_name() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("foo", "1.0.0-1"))
            .repo("core", [PackageSpec::new("foo", "3.0.0-1")])
            .repo("extra", [PackageSpec::new("foo", "2.0.0-1")])
            .build();
        let universe = universe(&scenario);
        let options = InstallOptions { sysupgrade: Some(false), ..InstallOptions::default() };

        let planned = plan(&universe, &["foo<3"], options, &mut Defaults).unwrap();

        let versions: Vec<String> = planned
            .plan
            .steps()
            .iter()
            .filter_map(|step| match step {
                Step::Change { to, .. } => Some(universe.get(*to).unwrap().version().to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(versions, ["2.0.0-1"]);
    }

    /// A `%REPLACES%` replacement nobody named takes the reason of what it replaces, as
    /// `check_replacers` copies it: an explicit package stays explicit under its new name, and
    /// a dependency stays a dependency. Each of several replacements takes it.
    #[test]
    fn a_replacement_takes_the_reason_of_what_it_replaces() {
        use alpm_types::PackageInstallReason::{Depend, Explicit};

        for (replaced, expected) in [(Explicit, Explicit), (Depend, Depend)] {
            let scenario = Scenario::new()
                .installed(PackageSpec::new("old", "1.0.0-1").reason(replaced))
                .repo(
                    "core",
                    ["new", "new-too"]
                        .map(|name| PackageSpec::new(name, "1.0.0-1").replaces(["old"])),
                )
                .build();
            let universe = universe(&scenario);
            let options = InstallOptions { sysupgrade: Some(false), ..InstallOptions::default() };

            let planned = plan(&universe, &[], options, &mut Defaults).unwrap();

            let reasons: Vec<_> = planned
                .plan
                .steps()
                .iter()
                .filter_map(|step| match step {
                    Step::Install { reason, .. } => Some(*reason),
                    _ => None,
                })
                .collect();
            assert_eq!(reasons, [expected; 2], "replacing a package installed as {replaced:?}");
        }
    }
}
