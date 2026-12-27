//! Compiles a [`Universe`] and a request into the [`Problem`] the solver searches.
//!
//! # How "already installed" is expressed
//!
//! The obvious encoding is a unit clause per installed package, "it stays". This is wrong on
//! a real system: it forbids upgrading a dependency. Installing `foo`, which needs `bar>=2`,
//! while `bar-1` is installed would pin `bar-1` and make the problem unsatisfiable. pacman
//! instead pulls in `bar-2` as a dependency upgrade.
//!
//! The unit is therefore placed on the **package name**, not on the installed candidate:
//!
//! ```text
//! installed_bar ∨ repo_bar_v2 ∨ repo_bar_v3      "something called bar must remain"
//! ```
//!
//! An at-most-one clause covers the same group. Together these forbid the accidental removal
//! of an installed package, permit an upgrade when something forces one, and prefer the
//! status quo whenever nothing forces a change. The status-quo preference falls out of
//! [`Universe::satisfiers`] listing the installed copy first, combined with the solver taking
//! the first unassigned literal. This matches libalpm's behavior, with no separate "keep"
//! pass needed.
//!
//! An explicit target is a unit on the chosen candidate itself. This is what makes
//! `pacman -S foo` upgrade `foo` while leaving everything else alone: the target unit selects
//! the repository copy, and at-most-one then retires the installed one.
//!
//! # Which candidates are encoded
//!
//! Not all of them. A universe holds every package in every configured repository — 16 357 on
//! the machine this was developed against. Emitting dependency clauses for all of them would
//! compile a problem thousands of times larger than the question asked. The encoder walks the
//! **reachable cone** instead: the installed set and the targets, plus everything that could
//! satisfy one of their dependencies, transitively. Anything outside the cone cannot be
//! selected, so its clauses could never matter.

use std::collections::{BTreeSet, HashMap, HashSet};

use alpm_types::{FullVersion, Name, RelationOrSoname};

use crate::diagnostics::Sink;
use crate::resolve::IgnoreReason;
use crate::solve::clause::{ClauseId, ClauseKind, Lit, Problem};
use crate::solve::glob::{Expansion, ExpansionFailure, expand_installable_targets};
use crate::solve::solver::Solution;
use crate::solve::universe::LookupBudget;
use crate::solve::{CandidateLabel, Origin, Solvable, SolvableId, Universe};
use crate::{Error, Limits, Result};

/// What the user asked for.
#[derive(Clone, Debug)]
pub struct Request {
    targets: Vec<SolvableId>,
    removals: Vec<SolvableId>,
    needed: bool,
    allow_removals: bool,
    recursive: bool,
    ignored_upgrades: Vec<IgnoredUpgrade>,
    /// What [`Self::with_sysupgrade`] could not replace. See [`Self::blocked_replacements`].
    blocked_replacements: Vec<BlockedReplacement>,
    sysupgrade_upgrades: Vec<SolvableId>,
    sysupgrade_replacements: Vec<(SolvableId, SolvableId)>,
    provider_choices: Vec<ProviderChoice>,
    group_choices: Vec<GroupChoice>,
}

impl Default for Request {
    fn default() -> Self {
        Self::new()
    }
}

impl Request {
    /// An empty request: no targets, so the answer is "the system as it stands".
    ///
    /// Removing an installed package to resolve a conflict is **allowed** by default. This
    /// matches `pacman`'s effective behavior rather than libalpm's library default of
    /// refusing (`ALPM_QUESTION_CONFLICT_PKG` answers no unless a frontend overrides it).
    /// Callers that want the stricter behavior pass `allow_removals(false)` and get
    /// "conflicting dependencies" instead.
    #[must_use]
    pub fn new() -> Self {
        Self {
            targets: Vec::new(),
            removals: Vec::new(),
            needed: false,
            allow_removals: true,
            recursive: false,
            ignored_upgrades: Vec::new(),
            blocked_replacements: Vec::new(),
            sysupgrade_upgrades: Vec::new(),
            sysupgrade_replacements: Vec::new(),
            provider_choices: Vec::new(),
            group_choices: Vec::new(),
        }
    }

    /// Adds an explicit target, which the plan must select.
    #[must_use]
    pub fn target(mut self, target: SolvableId) -> Self {
        self.targets.push(target);
        self
    }

    /// Requests that an installed package be removed.
    ///
    /// Nothing named the same may be selected afterwards. The "must remain" clause that would
    /// otherwise pin it is not emitted. If another installed package still depends on it, the
    /// problem becomes unsatisfiable: this is `-R` refusing to break the system.
    /// `allow_removals(true)` turns that refusal into a cascade, which is `-Rc`.
    #[must_use]
    pub fn remove(mut self, package: SolvableId) -> Self {
        self.removals.push(package);
        self
    }

    /// The packages requested for removal.
    #[must_use]
    pub fn removals(&self) -> &[SolvableId] {
        &self.removals
    }

    /// `-s`: also remove dependencies that nothing needs once the targets are gone.
    #[must_use]
    pub const fn recursive(mut self, recursive: bool) -> Self {
        self.recursive = recursive;
        self
    }

    /// `--needed`: skip a target whose installed copy is already at the same version.
    #[must_use]
    pub const fn needed(mut self, needed: bool) -> Self {
        self.needed = needed;
        self
    }

    /// Whether an installed package may be removed to make room for the request.
    #[must_use]
    pub const fn allow_removals(mut self, allow: bool) -> Self {
        self.allow_removals = allow;
        self
    }

    /// Adds `-Su`'s target set to this request.
    ///
    /// Every package [`sysupgrade`] selects becomes a target. Every `%REPLACES%` pair becomes a
    /// target plus the removal it displaces, as `alpm_sync_sysupgrade` does. An installed package
    /// the request already targets or removes by name is left to the request: pacman adds the named
    /// targets before it calls `alpm_sync_sysupgrade`, which skips them. So call this after every
    /// [`Self::target`] and [`Self::remove`].
    #[must_use]
    pub fn with_sysupgrade(mut self, universe: &Universe<'_>, downgrade: bool) -> Self {
        let settled: Vec<SolvableId> = self.targets.iter().chain(&self.removals).copied().collect();
        let upgrade = sysupgrade(universe, downgrade, &settled);
        for id in &upgrade.upgrades {
            self = self.target(*id);
        }
        for (replacement, replaced) in &upgrade.replacements {
            self = self.target(*replacement).remove(*replaced);
        }
        self.ignored_upgrades = upgrade.ignored;
        self.blocked_replacements = upgrade.blocked;
        self.sysupgrade_upgrades = upgrade.upgrades;
        self.sysupgrade_replacements = upgrade.replacements;
        self
    }

    /// The targets a full system upgrade added, as opposed to the ones the caller named.
    ///
    /// [`Self::targets`] holds both in one list, so a named target and an upgrade target are
    /// otherwise the same value. A report that says why a package is in a plan needs to tell
    /// them apart. The ids are kept rather than a range into `targets`, so the answer does not
    /// depend on the order the caller called the builder in.
    ///
    /// Empty unless [`Self::with_sysupgrade`] was applied.
    #[must_use]
    pub fn sysupgrade_upgrades(&self) -> &[SolvableId] {
        &self.sysupgrade_upgrades
    }

    /// The `(replacement, replaced)` pairs this upgrade took from `%REPLACES%`.
    ///
    /// These ride on the request for the reason [`Self::ignored_upgrades`] gives. A second
    /// [`sysupgrade`] call could recover them, and would walk the installed set twice.
    ///
    /// Empty unless [`Self::with_sysupgrade`] was applied.
    #[must_use]
    pub fn sysupgrade_replacements(&self) -> &[(SolvableId, SolvableId)] {
        &self.sysupgrade_replacements
    }

    /// The upgrades `IgnorePkg`/`IgnoreGroup` kept out of this request.
    ///
    /// Empty unless [`Self::with_sysupgrade`] was applied. These ride on the request rather
    /// than coming back separately. So the one call that decides `-Su`'s targets also carries
    /// what it decided against. A caller that reports these cannot forget to ask. A second
    /// [`sysupgrade`] call could recover them instead. It could not disagree with the first,
    /// but it would walk the installed set twice.
    #[must_use]
    pub fn ignored_upgrades(&self) -> &[IgnoredUpgrade] {
        &self.ignored_upgrades
    }

    /// The replacements this upgrade left out, because the transaction already holds another
    /// package of the same name as the replacement.
    ///
    /// Empty unless [`Self::with_sysupgrade`] was applied.
    #[must_use]
    pub fn blocked_replacements(&self) -> &[BlockedReplacement] {
        &self.blocked_replacements
    }

    /// The requested targets.
    #[must_use]
    pub fn targets(&self) -> &[SolvableId] {
        &self.targets
    }

    /// Answers one [`Ambiguity`]: for this one `%DEPENDS%` entry of this one package, only
    /// `choice.chosen` satisfies it.
    ///
    /// This is `ALPM_QUESTION_SELECT_PROVIDER`'s `use_index`, carried as policy rather than
    /// asked through a callback. A library returns its questions and takes their answers, and
    /// prompts nobody. [`encode`] then compiles that requirement with the chosen candidate as
    /// its **only** satisfier.
    ///
    /// Narrowing, not reordering. `Solver::decide` skips a clause
    /// another clause has already satisfied. So a merely reordered list would leave the answer
    /// unapplied in exactly the case that motivates asking. That case: a provider selected for
    /// some unrelated requirement already answers this one.
    ///
    /// An answer naming a candidate that cannot satisfy the requirement is ignored, leaving
    /// the full candidate list. The alternative is a clause with no satisfier at all. Such a
    /// clause forbids the dependent outright, and reports itself as an unexplained
    /// impossibility.
    #[must_use]
    pub fn choose_provider(mut self, choice: ProviderChoice) -> Self {
        self.provider_choices.push(choice);
        self
    }

    /// The provider questions this request carries answers for.
    #[must_use]
    pub fn provider_choices(&self) -> &[ProviderChoice] {
        &self.provider_choices
    }

    /// Restricts one `%GROUPS%` group target to the members named in `choice`.
    ///
    /// Read by [`resolve_targets`], not by [`encode`]. A group names several targets. So the
    /// answer settles which targets exist, not which candidate satisfies a clause.
    ///
    /// A group with no answer expands to every member. That is what an unanswered
    /// `pacman -S <group>` installs too.
    ///
    /// An answer naming an id outside that group is ignored, as [`Self::choose_provider`]'s
    /// is.
    #[must_use]
    pub fn choose_group(mut self, choice: GroupChoice) -> Self {
        self.group_choices.push(choice);
        self
    }

    /// The group questions this request carries answers for.
    #[must_use]
    pub fn group_choices(&self) -> &[GroupChoice] {
        &self.group_choices
    }

    /// Whether this request only takes packages away.
    ///
    /// A pure removal must never *install* anything. Left unconstrained, the solver satisfies
    /// an orphaned dependency by pulling in some other package that provides the same name.
    /// Asked to remove `bubblewrap`, it proposes `bubblewrap-suid`, which provides
    /// `bubblewrap`, so that `glycin` and `loupe` stay satisfied. That is a correct solution
    /// to the constraints, and the wrong answer to the question. `pacman -R` removes or
    /// refuses, and never substitutes. So a removal-only request restricts the candidate set
    /// to what is already installed.
    #[must_use]
    pub fn is_removal_only(&self) -> bool {
        !self.removals.is_empty() && self.targets.is_empty()
    }
}

/// One answer to an [`Ambiguity`]: which provider satisfies one package's one dependency.
///
/// Identified by `(dependent, dependency)` rather than by the dependency's text. [`encode`]
/// emits a requirement for every `%DEPENDS%` entry of every candidate in the cone. The cone is
/// seeded with the whole installed set. So a text-keyed answer would also rewrite the same
/// dependency of an installed package this transaction never touches. It would pull a new
/// provider in for that package too. The pair is what [`Divergence`] and
/// `ClauseKind::Requires` already use.
///
/// A [`SolvableId`] is meaningful only for the [`Universe`] it came from, which is built once
/// per run. An answer that outlives a run has to be keyed by name and relation text instead.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProviderChoice {
    /// The package whose `%DEPENDS%` raised the question.
    pub dependent: SolvableId,
    /// Which of its `%DEPENDS%` entries.
    pub dependency: usize,
    /// The provider to satisfy it with.
    pub chosen: SolvableId,
}

/// One `%GROUPS%` group a target named, with the members it expands to.
///
/// Produced by [`resolve_targets`] on [`Resolution::groups`], so a frontend can ask which
/// members to install.
///
/// The members keep [`Universe::group_members`]' order. That is the order
/// [`resolve_targets`] targets them in. So numbering this list numbers what an unanswered
/// expansion installs.
///
/// A member that is already installed is listed too, and selecting it plans a reinstall.
/// `pacman -S <group>` offers the same. [`Universe::group_members`] passes over the installed
/// *candidate* and keeps the repository one, so the names it yields are
/// `alpm_find_group_pkgs`' names.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct GroupTarget {
    /// The group name, as the user spelled it or as a pattern selected it.
    pub name: String,
    /// The members the group expands to. Never empty.
    pub members: Box<[SolvableId]>,
}

/// One answer to a [`GroupTarget`]: which of a group's members to install.
///
/// Identified by the group's name, unlike [`ProviderChoice`]'s structural pair. A group name
/// is what the user typed, and it names exactly one question. So the text is the identity
/// here, and two different questions cannot share it.
///
/// A [`SolvableId`] is meaningful only for the [`Universe`] it came from, which is built once
/// per run. An answer that outlives a run has to be keyed by package name instead.
#[derive(Clone, Debug)]
pub struct GroupChoice {
    /// The group this answers, spelled as [`GroupTarget::name`] is.
    pub group: String,
    /// The members to install. Empty means the group contributes no target at all, which is
    /// not the same as the group not existing.
    pub chosen: Vec<SolvableId>,
}

/// A requirement clause, kept so the plan can tell whether the solver took the candidate
/// libalpm would have taken.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Requirement {
    /// The clause encoding this requirement.
    pub clause: ClauseId,
    /// The package that declared the dependency.
    pub dependent: SolvableId,
    /// Which of `dependent`'s `%DEPENDS%` entries this was, so a report can quote the exact
    /// relation instead of guessing at it. `ClauseKind::Requires` carries the same index.
    /// It is kept here too, so naming a requirement costs no clause lookup.
    pub dependency: usize,
    /// The candidate libalpm's greedy descent would have chosen. That is the first satisfier
    /// in preference order. `None` if the dependency has no satisfier at all.
    pub preferred: Option<SolvableId>,
}

/// A `%DEPENDS%` entry of an installed package that nothing installed satisfies.
///
/// Pre-existing system state: whatever broke it did so before this transaction was asked
/// for. Named by index rather than by rendered text, like [`Divergence`] and [`Ambiguity`].
/// So a report quotes the relation by indexing `dependent`'s `%DEPENDS%`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct BrokenDependency {
    /// The installed package whose `%DEPENDS%` declared it.
    pub dependent: SolvableId,
    /// Which of `dependent`'s `%DEPENDS%` entries this was.
    pub dependency: usize,
}

/// A compiled problem, plus what is needed to interpret its solution.
#[derive(Clone, Debug)]
pub struct Encoded {
    problem: Problem,
    requirements: Vec<Requirement>,
    broken: Vec<BrokenDependency>,
}

impl Encoded {
    #[must_use]
    pub(crate) const fn problem(&self) -> &Problem {
        &self.problem
    }

    /// Every requirement clause emitted, in emission order.
    #[must_use]
    pub(crate) fn requirements(&self) -> &[Requirement] {
        &self.requirements
    }

    /// The `%DEPENDS%` entries of installed packages that no clause was emitted for, because
    /// nothing installed satisfies them.
    ///
    /// Not bounded here. The list is at most one entry per `%DEPENDS%` entry of the installed
    /// set, which `Limits::solve_max_clauses` already bounds. A second bound would truncate
    /// the report without protecting anything. The caller turning these into diagnostics
    /// applies `Limits::max_diagnostics`.
    #[must_use]
    pub fn broken(&self) -> &[BrokenDependency] {
        &self.broken
    }

    /// Diagnoses why this compiled problem has no solution.
    ///
    /// Re-solves rather than requiring the caller to have kept the
    /// `Unsatisfiable` certificate around. This is fast, since
    /// the problem is already compiled. So a caller holding an `Encoded` from
    /// [`solve_with_removals`]'s `Err` arm can diagnose it without a second encode step.
    ///
    /// Never fails: it reports on a failure that has already happened, and replacing that
    /// with a second one tells the caller less than saying nothing would. A problem that
    /// turns out solvable after all, or a re-solve that exhausts
    /// [`Limits::solve_max_conflicts`], comes back as
    /// [`Diagnosis::gave_up`](crate::solve::Diagnosis::gave_up).
    #[must_use]
    pub fn diagnose(&self, universe: &Universe<'_>, limits: &Limits) -> crate::solve::Diagnosis {
        let Ok(crate::solve::Outcome::Unsatisfiable(unsat)) =
            crate::solve::Solver::new(&self.problem, *limits).solve()
        else {
            return crate::solve::Diagnosis::gave_up_on();
        };
        let derivation = crate::solve::Derivation::build(universe, &self.problem, &unsat, limits);
        crate::solve::Diagnosis::of(universe, &self.problem, &unsat, derivation, limits)
    }
}

/// Resolves a dependency string to the candidate `pacman -S` would install for it.
///
/// Unlike [`Universe::satisfiers`], the installed copy is skipped. Asking to install
/// something means asking for a repository package, even when a satisfying one is already
/// present. `--needed` is applied later, against the target that comes back.
#[must_use]
pub fn resolve_target(universe: &Universe<'_>, dep: &RelationOrSoname) -> Option<SolvableId> {
    universe
        .resolvable(dep)
        .into_iter()
        .find(|id| universe.get(*id).is_some_and(|solvable| !solvable.is_installed()))
}

/// Expands a target that names a `%GROUPS%` group rather than a package.
///
/// `pacman -S gnome` installs every member of the `gnome` group. The group is not a package,
/// so it resolves to nothing on its own. Returns the members in the order
/// [`Universe::group_members`] found them, one per package name, whatever the number of
/// repositories carrying it. Returns an empty vector if `name` is not a group.
///
/// Checked only *after* `resolve_target` fails. This matches pacman, which prefers a
/// package to a group of the same name rather than installing both.
#[must_use]
pub(crate) fn resolve_group(universe: &Universe<'_>, name: &str) -> Vec<SolvableId> {
    universe.group_members(name)
}

/// Why [`resolve_targets`] could not resolve one of its targets.
#[derive(Debug)]
#[non_exhaustive]
pub enum TargetResolutionFailure {
    /// A target did not parse as a dependency string (`name`, `name>=1.0`, or a soname).
    InvalidDependencyString(String),
    /// A target parsed but named neither a package nor a `%GROUPS%` group in any configured
    /// repository.
    NotFound {
        /// The target as the user spelled it.
        target: String,
        /// The closest candidate carrying that package name, when the name exists and no
        /// version of it satisfies the target.
        ///
        /// `None` when no candidate carries the name at all. The two call for different
        /// reading: one says the version asked for is not there, the other says the name is
        /// wrong.
        nearest: Option<CandidateLabel>,
    },
    /// A glob target could not be expanded into names.
    ///
    /// Wraps the expansion's own refusal. So the two commands that expand, install and
    /// removal, quote one set of messages rather than two.
    Pattern(ExpansionFailure),
    /// A target resolved to nothing only because `IgnorePkg`/`IgnoreGroup` covered every
    /// candidate for it.
    ///
    /// Distinct from [`Self::NotFound`] because the two call for opposite actions. One means
    /// the name is wrong. The other means `pacman.conf` says not to touch it. libalpm draws
    /// the same line, between `ALPM_ERR_PKG_IGNORED` and `ALPM_ERR_PKG_NOT_FOUND`
    /// (`deps.c:743`).
    Ignored {
        /// The target as the user spelled it.
        target: String,
        /// What was passed over for it. Never empty.
        candidates: Vec<IgnoredTarget>,
    },
}

/// A named target, or a member of a named group, that `IgnorePkg`/`IgnoreGroup` covered.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct IgnoredTarget {
    /// The package's name.
    pub name: Name,
    /// Its version in the repository that carried it.
    pub version: FullVersion,
    /// Which list covered it, and the pattern that matched.
    pub reason: IgnoreReason,
}

impl IgnoredTarget {
    pub(super) fn from_candidate(candidate: &crate::solve::IgnoredCandidate<'_>) -> Self {
        Self {
            name: candidate.package().name().clone(),
            version: candidate.package().version().clone(),
            reason: candidate.reason().clone(),
        }
    }
}

/// What [`resolve_targets`] produced.
#[derive(Debug)]
#[non_exhaustive]
pub struct Resolution {
    /// The request, with one target added per resolved name.
    pub request: Request,
    /// Ignored candidates that were passed over, whether by a named group or by a pattern.
    pub ignored: Vec<IgnoredTarget>,
    /// One entry per glob target, in the order the targets were given. Empty when the caller
    /// named no pattern.
    pub expansions: Vec<Expansion>,
    /// One entry per target that turned out to name a `%GROUPS%` group, in the order the loop
    /// resolved them.
    ///
    /// Reported whether or not the request carried an answer for it. A frontend can therefore
    /// ask, then resolve again with [`Request::choose_group`].
    ///
    /// The entries do not depend on the answers. A group stays a group once some of its
    /// members are set aside.
    pub groups: Vec<GroupTarget>,
}

/// Resolves `targets` against `universe`, adding each one to `request`.
///
/// A target is tried as a literal dependency string first (`resolve_target`, matching a package
/// name or a soname). A target that resolves to nothing may still name a `%GROUPS%` group, which
/// expands to its members as in pacman. The group check runs second, so a package always wins over
/// a group of the same name.
///
/// A target carrying `*`, `?` or `[` is a pattern. `expand_installable_targets` first rewrites it
/// into the names it selects. So a pattern plans exactly what naming its expansion would plan.
///
/// # `IgnorePkg` is reported, never overridden
///
/// A target every candidate of which is ignored fails with [`TargetResolutionFailure::Ignored`].
/// pacman asks `ALPM_QUESTION_INSTALL_IGNOREPKG` here and installs on a yes. piko does not ask, and
/// the answer is always no.
///
/// A group or a pattern names a set. Its non-ignored members are resolved, and the ignored ones
/// come back in the returned list. A pattern whose every candidate is ignored fails as a literal
/// does.
///
/// # A group's members can be chosen
///
/// Every group a target expanded to comes back on [`Resolution::groups`]. The caller asks which
/// members to keep, restricts the group with [`Request::choose_group`], and resolves a second time.
/// That second call returns the same groups, because expansion reads the universe and the targets,
/// never the answers.
///
/// # Errors
///
/// [`TargetResolutionFailure`], naming the first target that could not be resolved.
pub fn resolve_targets(
    universe: &Universe<'_>,
    mut request: Request,
    targets: &[String],
    limits: &Limits,
) -> Result<Resolution, TargetResolutionFailure> {
    let expanded = expand_installable_targets(universe, targets, limits).map_err(|failure| {
        match failure {
            // The pattern is right and `pacman.conf` says not to touch what it names. That is
            // the same answer a fully-ignored literal gets, so it is reported the same way.
            ExpansionFailure::AllIgnored { pattern, candidates } => {
                TargetResolutionFailure::Ignored { target: pattern, candidates }
            }
            other => TargetResolutionFailure::Pattern(other),
        }
    })?;

    let mut ignored: Vec<IgnoredTarget> = expanded.ignored;
    let mut groups: Vec<GroupTarget> = Vec::new();
    for target in &expanded.names {
        let Ok(dep) = crate::comparable::parse::<alpm_types::RelationOrSoname>(target) else {
            return Err(TargetResolutionFailure::InvalidDependencyString(target.clone()));
        };
        if let Some(id) = resolve_target(universe, &dep) {
            request = request.target(id);
            continue;
        }

        let members = resolve_group(universe, target);
        let ignored_members: Vec<IgnoredTarget> =
            universe.ignored_in_group(target).map(IgnoredTarget::from_candidate).collect();
        // Emptiness is what says "this name is not a group". So it is tested on the whole
        // member list, and an answer narrows that list only afterwards. A group whose members
        // were all set aside then contributes no target. That is a different answer from the
        // name naming no group at all.
        if !members.is_empty() {
            let selected = select_members(&request, target, &members);
            groups.push(GroupTarget { name: target.clone(), members: members.into() });
            for member in selected {
                request = request.target(member);
            }
            ignored.extend(ignored_members);
            continue;
        }

        // Nothing was resolvable. Say which of the two reasons it was.
        let mut candidates: Vec<IgnoredTarget> =
            universe.ignored_satisfiers(&dep).map(IgnoredTarget::from_candidate).collect();
        candidates.extend(ignored_members);
        if candidates.is_empty() {
            let nearest = crate::solve::explain::nearest_candidate(universe, &dep)
                .map(|id| crate::solve::describe_candidate(universe, id));
            return Err(TargetResolutionFailure::NotFound { target: target.clone(), nearest });
        }
        return Err(TargetResolutionFailure::Ignored { target: target.clone(), candidates });
    }
    Ok(Resolution { request, ignored, expansions: expanded.expansions, groups })
}

/// The members of `group` that `request`'s answer keeps, or all of them when it carries none.
///
/// The order is `members`' own. So the answer selects from the list a frontend numbered, and
/// never re-orders it.
///
/// An id the group does not carry is dropped rather than targeted. An answer restricts this
/// group. It is not a way to name a package outside it.
fn select_members(request: &Request, group: &str, members: &[SolvableId]) -> Vec<SolvableId> {
    let Some(choice) = request.group_choices().iter().find(|choice| choice.group == group) else {
        return members.to_vec();
    };
    let chosen: HashSet<SolvableId> = choice.chosen.iter().copied().collect();
    members.iter().copied().filter(|member| chosen.contains(member)).collect()
}

/// Compiles `request` against `universe`.
///
/// # Errors
///
/// [`Error::SolveBudgetExhausted`] is not raised here — that is the solver's bound.
/// [`Error::TooManyClauses`] is raised if the encoding exceeds
/// [`Limits::solve_max_clauses`](crate::Limits::solve_max_clauses), and
/// [`Error::TooManyLookups`] if it exceeds
/// [`Limits::solve_max_lookups`](crate::Limits::solve_max_lookups). Both bounds are checked
/// while clauses are emitted, not afterwards. So a pathological repository costs a comparison
/// rather than the whole encoding.
pub fn encode(
    universe: &Universe<'_>,
    request: &Request,
    limits: &Limits,
    relaxed: &HashSet<SolvableId>,
) -> Result<Encoded> {
    let mut problem = Problem::new(universe.len());
    let mut requirements = Vec::new();
    let mut broken = Vec::new();
    let mut lookups = LookupBudget::new(limits.solve_max_lookups);

    // Deliberately built *after* the cone, and never fed into it. The cone must keep every
    // candidate of every name group. Otherwise the "something called X must remain" and
    // at-most-one clauses lose members. The providers an answer sets aside also stay legitimate
    // candidates for other requirements. A cone that varied with the answers would also stop a
    // caller's ask-and-solve-again loop from being provably finite.
    let cone = reachable_cone(universe, request, limits)?;
    let choices: HashMap<(SolvableId, usize), SolvableId> = request
        .provider_choices
        .iter()
        .map(|choice| ((choice.dependent, choice.dependency), choice.chosen))
        .collect();
    // Computed for the first clause that needs it. Few packages provide their own name.
    let mut descent: Option<HashSet<SolvableId>> = None;

    // 1. Targets. A unit on the specific candidate. This distinguishes "install this" from
    //    "keep whatever is there".
    for target in &request.targets {
        if request.needed && already_current(universe, *target) {
            continue;
        }
        problem.add([Lit::positive(*target)], ClauseKind::Target { target: *target });
        check_clause_budget(&problem, limits)?;
    }

    // 1b. Removals. Nothing sharing the name may be selected. This is stronger than simply
    //     dropping the "must remain" clause below. Without these units, the solver could
    //     satisfy a dependency by *upgrading* the package the user asked to remove.
    let mut removed_names: BTreeSet<&str> = BTreeSet::new();
    for removal in &request.removals {
        let Some(solvable) = universe.get(*removal) else { continue };
        removed_names.insert(solvable.name().as_ref());
        for candidate in in_cone(&cone, universe.candidates_named(solvable.name().as_ref())) {
            problem.add([Lit::negative(candidate)], ClauseKind::Excluded { excluded: candidate });
            check_clause_budget(&problem, limits)?;
        }
    }

    // 2. Every installed package must remain, in some version. See the module documentation
    //    for why the unit is on the name rather than on the installed candidate.
    for solvable in universe.iter().filter(Solvable::is_installed) {
        if removed_names.contains(solvable.name().as_ref()) {
            continue;
        }
        // A relaxed package is one the relaxation loop found to stand in the way of the
        // request. That is the `ALPM_QUESTION_CONFLICT_PKG` case. Dropping its clause lets the
        // solver plan its removal. See `solve_with_removals`.
        if relaxed.contains(&solvable.id()) {
            continue;
        }
        let group = in_cone(&cone, universe.candidates_named(solvable.name().as_ref()));
        if group.is_empty() {
            continue;
        }
        problem.add(
            group.iter().copied().map(Lit::positive),
            ClauseKind::Installed { installed: solvable.id() },
        );
        check_clause_budget(&problem, limits)?;
    }

    // 3. At most one candidate per package name.
    let mut grouped: BTreeSet<&str> = BTreeSet::new();
    for id in &cone {
        if let Some(solvable) = universe.get(*id) {
            grouped.insert(solvable.name().as_ref());
        }
    }
    for name in grouped {
        let group = in_cone(&cone, universe.candidates_named(name));
        problem.add_at_most_one(&group);
        check_clause_budget(&problem, limits)?;
    }

    // 4. Dependencies, conflicts and replacements, for everything that could be selected.
    for id in &cone {
        let Some(solvable) = universe.get(*id) else { continue };

        for (index, dep) in solvable.depends()?.iter().enumerate() {
            let mut satisfiers = in_cone(&cone, &universe.satisfiers_within(dep, &mut lookups)?);
            // `alpm_checkdeps`' reverse pass (`deps.c:369`) raises a dependency of an
            // installed package only when the transaction itself breaks it. Its comment: "we
            // won't break this depend, if it is already broken, we ignore it". A `%DEPENDS%`
            // entry that nothing installed answers today is pre-existing state, so no clause
            // encodes it. A hard clause here has no positive literal, which reduces it to the
            // unit `¬dependent`. That contradicts "every installed package must remain". The
            // relaxation loop then plans the package away, over a dependency the transaction
            // never touched.
            //
            // The test is "some *installed* candidate satisfies it", never "some candidate".
            // So a satisfier this transaction removes or upgrades stays in the clause, which
            // is the breakage libalpm does report. A repository candidate that could satisfy
            // it is not consulted either. Repairing a dependency that was already broken is
            // not something libalpm ever does.
            if solvable.is_installed()
                && !satisfiers.iter().any(|id| universe.get(*id).is_some_and(|s| s.is_installed()))
            {
                broken.push(BrokenDependency { dependent: *id, dependency: index });
                continue;
            }
            // `resolvedep` never pulls a package in through its own name, and only a package
            // being installed asks it (`deps.c:829`). So such a candidate joins the clause of a
            // new dependent only when the transaction holds it for another reason.
            let pulls = |candidate: &SolvableId| {
                candidate != id && universe.only_provides_itself(*candidate, dep)
            };
            if !solvable.is_installed() && satisfiers.iter().any(pulls) {
                let held = match descent.take() {
                    Some(held) => held,
                    None => greedy_descent(universe, request, &choices, limits)?,
                };
                satisfiers.retain(|candidate| !pulls(candidate) || held.contains(candidate));
                descent = Some(held);
            }
            // Only the provider the caller chose for this entry satisfies it.
            // `Request::choose_provider` says why an answer that cannot satisfy it is dropped.
            let answered = choices.get(&(*id, index)).filter(|chosen| satisfiers.contains(chosen));
            if let Some(chosen) = answered {
                satisfiers = vec![*chosen];
            }
            let kind = answered
                .map_or(ClauseKind::Requires { dependent: *id, dependency: index }, |chosen| {
                    ClauseKind::Chosen { dependent: *id, dependency: index, chosen: *chosen }
                });
            let mut literals = vec![Lit::negative(*id)];
            literals.extend(satisfiers.iter().copied().map(Lit::positive));
            let clause = problem.add(literals, kind);
            requirements.push(Requirement {
                clause,
                dependent: *id,
                dependency: index,
                preferred: satisfiers.first().copied(),
            });
            check_clause_budget(&problem, limits)?;
        }

        for conflict in solvable.conflicts() {
            // `check_conflict` (`conflict.c`) uses `_alpm_depcmp`, so this matches through
            // `%PROVIDES%` as well as by name. Both directions are covered without a second
            // pass. Every installed package is in the cone, so its own conflicts are iterated
            // here too. The matches come from the name index in identifier order, which is
            // the order of the cone.
            for other in in_cone(&cone, &universe.matching(conflict, &mut lookups)?) {
                if other == *id {
                    continue;
                }
                // `_alpm_outerconflicts` compares the targets with the database, never two
                // installed packages with each other. Such a pair is pre-existing state. A
                // clause for it would refuse every transaction, and make a cascade take one of
                // the two away.
                let is_installed = |each: &Solvable<'_>| each.is_installed();
                if solvable.is_installed() && universe.get(other).as_ref().is_some_and(is_installed)
                {
                    continue;
                }
                problem.add(
                    [Lit::negative(*id), Lit::negative(other)],
                    ClauseKind::Conflicts { declarer: *id, other },
                );
                check_clause_budget(&problem, limits)?;
            }
        }

        // `%REPLACES%` matches by literal name only. `check_replacers` (`sync.c:124`) is
        // explicit: "we only want to consider literal matches at this point". So a replacement
        // never fires through `%PROVIDES%` the way a conflict does.
        if !solvable.is_installed() {
            for replaces in solvable.replaces() {
                for other in in_cone(&cone, universe.candidates_named(replaces.name.as_ref())) {
                    let Some(candidate) = universe.get(other) else { continue };
                    if candidate.is_installed()
                        && crate::depcmp::version_satisfies(candidate.version(), replaces)
                    {
                        problem.add(
                            [Lit::negative(*id), Lit::negative(other)],
                            ClauseKind::Replaces { replacement: *id, replaced: other },
                        );
                        check_clause_budget(&problem, limits)?;
                    }
                }
            }
        }
    }

    Ok(Encoded { problem, requirements, broken })
}

/// Whether the installed copy of `target`'s package is already at `target`'s version.
fn already_current(universe: &Universe<'_>, target: SolvableId) -> bool {
    let Some(candidate) = universe.get(target) else { return false };
    universe
        .installed_named(candidate.name().as_ref())
        .is_some_and(|installed| installed.version() == candidate.version())
}

/// The candidates that could take part, starting from the installed set and the targets and
/// closing over every dependency's satisfiers.
///
/// Returned sorted. That keeps the encoding independent of hash iteration order. The clause
/// order the solver scans follows the encoding, and which candidate a tie picks follows that
/// order.
fn reachable_cone(
    universe: &Universe<'_>,
    request: &Request,
    limits: &Limits,
) -> Result<Vec<SolvableId>> {
    let mut seen: HashSet<SolvableId> = HashSet::new();
    let mut queue: Vec<SolvableId> = Vec::new();

    for solvable in universe.iter().filter(Solvable::is_installed) {
        if seen.insert(solvable.id()) {
            queue.push(solvable.id());
        }
    }
    for target in request.targets.iter().chain(request.removals.iter()) {
        if seen.insert(*target) {
            queue.push(*target);
        }
    }

    // Every other candidate sharing a name with something already reachable. An upgrade or a
    // downgrade of it is a legitimate move, and at-most-one needs the whole group.
    // A pure removal may not install anything, so nothing that is not already installed is
    // even a candidate. See `Request::is_removal_only`.
    let installed_only = request.is_removal_only();
    let admit = |universe: &Universe<'_>, id: SolvableId| {
        !installed_only || universe.get(id).is_some_and(|solvable| solvable.is_installed())
    };

    let mut lookups = LookupBudget::new(limits.solve_max_lookups);
    let mut index = 0;
    while let Some(id) = queue.get(index).copied() {
        index = index.saturating_add(1);
        let Some(solvable) = universe.get(id) else { continue };

        for sibling in universe.candidates_named(solvable.name().as_ref()) {
            if admit(universe, *sibling) && seen.insert(*sibling) {
                queue.push(*sibling);
            }
        }
        for dep in solvable.depends()? {
            for satisfier in universe.satisfiers_within(dep, &mut lookups)? {
                if admit(universe, satisfier) && seen.insert(satisfier) {
                    queue.push(satisfier);
                }
            }
        }
        if seen.len() > limits.solve_max_solvables {
            return Err(Error::TooManySolvables { max: limits.solve_max_solvables });
        }
    }

    let mut cone: Vec<SolvableId> = seen.into_iter().collect();
    cone.sort_unstable();
    Ok(cone)
}

/// The packages `_alpm_resolvedeps` (`deps.c:788`) puts in the transaction: the targets, and the
/// first package `resolvedep` returns for each dependency that nothing satisfies yet.
///
/// [`encode`] reads it for one question: which package is in the transaction whether or not some
/// other package names it through its own `%PROVIDES%`. The walk does not stop at a dependency
/// that nothing answers, so the result does not depend on the order of the targets. libalpm's
/// does: with no `libvirt` installed, `pacman -S virt-install libvirt-storage-gluster` succeeds and
/// the other order fails.
fn greedy_descent(
    universe: &Universe<'_>,
    request: &Request,
    choices: &HashMap<(SolvableId, usize), SolvableId>,
    limits: &Limits,
) -> Result<HashSet<SolvableId>> {
    let mut queue: Vec<SolvableId> = request
        .targets
        .iter()
        .copied()
        .filter(|target| !(request.needed && already_current(universe, *target)))
        .collect();
    let mut held: HashSet<SolvableId> = queue.iter().copied().collect();
    // The installed packages `alpm_checkdeps` does not count: the transaction replaces or
    // removes them.
    let leaving: HashSet<&Name> = queue
        .iter()
        .chain(&request.removals)
        .filter_map(|id| universe.get(*id))
        .map(|solvable| solvable.name())
        .collect();

    let mut lookups = LookupBudget::new(limits.solve_max_lookups);
    let mut index = 0;
    while let Some(id) = queue.get(index).copied() {
        index = index.saturating_add(1);
        let Some(solvable) = universe.get(id) else { continue };
        for (position, dep) in solvable.depends()?.iter().enumerate() {
            let satisfiers = universe.satisfiers_within(dep, &mut lookups)?;
            let is_installed =
                |id: SolvableId| universe.get(id).is_some_and(|each| each.is_installed());
            let stays = |id: SolvableId| {
                universe.get(id).is_some_and(|each| !leaving.contains(each.name()))
            };
            if satisfiers.iter().any(|id| held.contains(id) || (is_installed(*id) && stays(*id))) {
                continue;
            }
            let offered =
                |id: &SolvableId| !is_installed(*id) && !universe.only_provides_itself(*id, dep);
            let chosen = choices.get(&(id, position)).filter(|id| satisfiers.contains(id));
            let next = chosen.into_iter().chain(&satisfiers).copied().find(offered);
            if let Some(next) = next
                && held.insert(next)
            {
                queue.push(next);
            }
        }
    }
    Ok(held)
}

/// Those of `ids` that are in `cone`, preserving `ids`' order — which is preference order.
fn in_cone(cone: &[SolvableId], ids: &[SolvableId]) -> Vec<SolvableId> {
    ids.iter().copied().filter(|id| cone.binary_search(id).is_ok()).collect()
}

/// Fails once the clause count exceeds [`Limits::solve_max_clauses`]. Called while clauses are
/// emitted, so that the bound stops the allocation.
fn check_clause_budget(problem: &Problem, limits: &Limits) -> Result<()> {
    if problem.len() > limits.solve_max_clauses {
        return Err(Error::TooManyClauses { max: limits.solve_max_clauses });
    }
    Ok(())
}

/// How closely a solution tracked libalpm's greedy descent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Fidelity {
    /// Every requirement was satisfied by the candidate `resolvedep` would have returned.
    ///
    /// The plan is what `pacman` would have produced.
    Greedy,
    /// Some requirement was satisfied by a lower-preference candidate.
    ///
    /// The plan is valid. It may simply not be the one `pacman -Sp` prints. **This does not mean
    /// pacman would have failed.** Two different situations produce it, and the count does not
    /// distinguish them:
    ///
    /// - libalpm's first choice was impossible, and it would have failed where this backtracked.
    /// - A provider selected for some other requirement already satisfied this one, so the
    ///   preferred candidate was never needed. pacman succeeds here too, with a plan of the same
    ///   size or larger. Its own answer depends on the order targets are named on the command line;
    ///   this one does not.
    ///
    /// The count is of requirements, not of packages. [`FidelityReport::diverged`] names them.
    Diverged {
        /// How many requirements took a candidate other than their preferred one.
        requirements: usize,
    },
}

/// One requirement that took a candidate other than the one libalpm would have taken.
///
/// Candidates are identified rather than rendered. Naming them needs a [`Universe`], which
/// the caller already has. Formatting here would also allocate for a report that may never be
/// shown. To quote the relation, index `dependent`'s `%DEPENDS%` with `dependency`. That is the
/// same resolution `solve::explain` performs for `ClauseKind::Requires`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct Divergence {
    /// The package whose `%DEPENDS%` declared the requirement.
    pub dependent: SolvableId,
    /// Which of `dependent`'s `%DEPENDS%` entries this was.
    pub dependency: usize,
    /// The candidate libalpm's greedy descent would have taken.
    pub preferred: SolvableId,
    /// The candidate that actually satisfied the requirement.
    pub selected: SolvableId,
}

/// The fidelity measure, together with the requirements it counted.
#[derive(Clone, Debug)]
pub struct FidelityReport {
    fidelity: Fidelity,
    diverged: Box<[Divergence]>,
    dropped: usize,
}

impl FidelityReport {
    /// How closely the solution tracked libalpm's greedy descent.
    #[must_use]
    pub const fn fidelity(&self) -> Fidelity {
        self.fidelity
    }

    /// The requirements that diverged, up to [`Limits::max_diagnostics`].
    ///
    /// Bounded because a pathological universe could otherwise make this list as long as the
    /// requirement set itself. [`Fidelity::Diverged`] carries the untruncated count.
    #[must_use]
    pub fn diverged(&self) -> &[Divergence] {
        &self.diverged
    }

    /// How many diverged requirements [`Limits::max_diagnostics`] withheld.
    #[must_use]
    pub const fn dropped(&self) -> usize {
        self.dropped
    }
}

/// One requirement libalpm's descent would have raised, and what answered it.
struct Raised<'a> {
    /// The candidate the descent would have taken: the first satisfier in preference order.
    preferred: SolvableId,
    /// Every candidate of the clause, in [`Universe::satisfiers`] preference order.
    satisfiers: &'a [SolvableId],
    /// The first of those the solution selected.
    satisfier: SolvableId,
}

/// Visits every requirement libalpm's descent would have raised for this solution.
///
/// [`encode`] emits a requirement for every `%DEPENDS%` entry of every candidate in the cone, which
/// holds the whole installed system. libalpm reaches the preference order only through
/// `alpm_checkdeps`, which raises a dependency **only when the package list it has already
/// accumulated does not satisfy it**. Three things are in that list before the order is ever
/// consulted. A requirement any of them answers is one libalpm never walked:
///
/// - an installed package the transaction keeps,
/// - a package the user named, which is in the list before resolution starts,
/// - a provider pulled in for an *earlier* `%DEPENDS%` entry of the same dependent. libalpm
///   resolves one package's dependencies in declaration order.
///
/// That third filter is modeled per dependent, not across the whole descent. libalpm's outer queue
/// order also decides which provider arrives first, and to reproduce that piko would have to run a
/// second resolver.
///
/// [`fidelity`] and [`ambiguities`] both walk through here, because they must agree on what the
/// descent reached.
fn visit_raised_requirements(
    universe: &Universe<'_>,
    encoded: &Encoded,
    selected: &[SolvableId],
    mut visit: impl FnMut(&Requirement, &Raised<'_>),
) {
    let chosen: HashSet<SolvableId> = selected.iter().copied().collect();
    // What the transaction actually changes. An installed candidate that was merely
    // re-selected is the status quo. Its requirements were resolved by whatever installed it,
    // not by this plan.
    let changing: HashSet<SolvableId> = selected
        .iter()
        .copied()
        .filter(|id| universe.get(*id).is_some_and(|solvable| !solvable.is_installed()))
        .collect();
    // libalpm puts every named target in its package list before resolving anything. So a
    // dependency one of them satisfies is never raised.
    let targets: HashSet<SolvableId> = encoded
        .problem
        .iter()
        .filter_map(|(_, clause)| match clause.kind() {
            ClauseKind::Target { target } => Some(target),
            _ => None,
        })
        .collect();
    // Per dependent, what the descent would have pulled in for its earlier `%DEPENDS%`
    // entries. Keyed by dependent, because that inner loop is the part of libalpm's order
    // this models. See the note on the outer queue above.
    let mut pulled: HashMap<SolvableId, HashSet<SolvableId>> = HashMap::new();
    // Reused across requirements. Most stop at the two cheap checks below and never fill it.
    // So this loop runs over the whole encoding without allocating per requirement.
    let mut satisfiers: Vec<SolvableId> = Vec::new();

    for requirement in &encoded.requirements {
        // A requirement only applies if its dependent was actually selected.
        if !chosen.contains(&requirement.dependent) {
            continue;
        }
        let Some(preferred) = requirement.preferred else {
            continue;
        };

        satisfiers.clear();
        satisfiers.extend(
            encoded
                .problem
                .literals_of(requirement.clause)
                .iter()
                .filter(|literal| !literal.is_negative())
                .map(|literal| literal.solvable()),
        );

        // The clause is `¬dependent ∨ sat₁ ∨ …` and `dependent` is selected, so at least one
        // of these is true.
        let Some(satisfier) = satisfiers.iter().copied().find(|id| chosen.contains(id)) else {
            continue;
        };

        // Already answered by an installed package the transaction keeps, or by a package the
        // user named. `alpm_checkdeps` reports no missing dependency here, so the descent
        // stops before the preference order.
        if satisfiers
            .iter()
            .filter(|id| chosen.contains(id))
            .any(|id| !changing.contains(id) || targets.contains(id))
        {
            continue;
        }
        // Already answered by what an earlier `%DEPENDS%` entry of this same dependent pulled
        // in. Tested against every satisfier, not just the selected ones. libalpm's pick for
        // that earlier entry need not be in this plan at all.
        if pulled
            .get(&requirement.dependent)
            .is_some_and(|acc| satisfiers.iter().any(|id| acc.contains(id)))
        {
            continue;
        }
        // Raised, so the descent takes its preferred candidate and carries it into the rest of
        // this dependent's dependencies. Recorded before the visit, which decides only what to
        // make of the requirement, never whether it happened.
        pulled.entry(requirement.dependent).or_default().insert(preferred);

        visit(requirement, &Raised { preferred, satisfiers: &satisfiers, satisfier });
    }
}

/// Compares a solution against the greedy choice each requirement would have made.
///
/// This is the honest fidelity measure. The solver's backjump counter is not. Unit propagation
/// can reject libalpm's first choice without any decision ever being retracted. So a run with
/// zero conflicts may still have diverged. Only the requirements themselves know which
/// candidate was preferred.
///
/// Two filters keep the measure meaningful. Without either one, it fires on every plan. The
/// second filter is "only requirements libalpm would have raised at all", which
/// `visit_raised_requirements` applies and [`ambiguities`] walks too. The first is here:
///
/// **Compared by package name, not by candidate.** Take a requirement whose preferred
/// satisfier was the installed copy of `foo`. Its selected satisfier is `foo` from a
/// repository. That has not diverged. That is what an upgrade *is*, and during `-Su` it
/// describes most of the transaction. Counting those reports 28 divergences for a clean
/// 59-package sysupgrade.
///
/// A genuine divergence is a different package answering a dependency the transaction
/// reached: `fcron` where libalpm would have taken `cronie`.
#[must_use]
pub fn fidelity(
    universe: &Universe<'_>,
    encoded: &Encoded,
    selected: &[SolvableId],
    limits: &Limits,
) -> FidelityReport {
    let chosen: HashSet<SolvableId> = selected.iter().copied().collect();
    let name_of = |id: SolvableId| universe.get(id).map(|solvable| solvable.name());

    let mut diverged = 0_usize;
    let mut sink = Sink::new(limits);
    visit_raised_requirements(universe, encoded, selected, |requirement, raised| {
        if chosen.contains(&raised.preferred) {
            return;
        }
        let Some(wanted) = name_of(raised.preferred) else { return };
        // Satisfied by a different version of the same package? Then this is an upgrade of
        // the preferred candidate, not a departure from it.
        if raised
            .satisfiers
            .iter()
            .filter(|id| chosen.contains(id))
            .any(|id| name_of(*id) == Some(wanted))
        {
            return;
        }

        diverged = diverged.saturating_add(1);
        sink.push(|| Divergence {
            dependent: requirement.dependent,
            dependency: requirement.dependency,
            preferred: raised.preferred,
            selected: raised.satisfier,
        });
    });

    let (collected, dropped) = sink.finish();
    let fidelity = if diverged == 0 {
        Fidelity::Greedy
    } else {
        Fidelity::Diverged { requirements: diverged }
    };
    FidelityReport { fidelity, diverged: collected, dropped }
}

/// A dependency several packages could answer, and that libalpm would have asked about.
///
/// This is `ALPM_QUESTION_SELECT_PROVIDER` (`deps.c:719`) expressed as data. A caller renders
/// it, asks whoever can answer, and feeds the answer back through
/// [`Request::choose_provider`]. Nothing here prompts: a library returns its questions the
/// same way it returns its diagnostics.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Ambiguity {
    /// The package whose `%DEPENDS%` declared the dependency.
    pub dependent: SolvableId,
    /// Which of `dependent`'s `%DEPENDS%` entries this was.
    ///
    /// Together with `dependent`, this names the requirement an answer applies to. Index
    /// `dependent`'s `%DEPENDS%` with it to quote the relation, the same resolution
    /// [`Encoded::diagnose`] performs.
    pub dependency: usize,
    /// The providers, in `resolvedep` preference order. Always at least two.
    ///
    /// The first is libalpm's own default: the `use_index = 0` a frontend that answers
    /// nothing gets.
    pub providers: Box<[SolvableId]>,
}

/// The provider questions a solution reached, and what the bound withheld.
///
/// [`Default`] gives the empty report: no questions, none withheld. A caller that solves a
/// request which installs nothing needs a report to pass on, and has none to compute.
#[derive(Clone, Debug, Default)]
pub struct AmbiguityReport {
    found: Box<[Ambiguity]>,
    dropped: usize,
}

impl AmbiguityReport {
    /// The questions, up to [`Limits::max_diagnostics`].
    #[must_use]
    pub fn found(&self) -> &[Ambiguity] {
        &self.found
    }

    /// How many further questions the bound withheld.
    ///
    /// Each of those keeps libalpm's own default answer. So the cost of the bound is "pacman
    /// with nobody at the keyboard", not a failure. Reported rather than swallowed, so a
    /// caller cannot mistake a truncated list for the complete one.
    #[must_use]
    pub const fn dropped(&self) -> usize {
        self.dropped
    }

    /// Whether the solution raised no question at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.found.is_empty()
    }
}

/// The `ALPM_QUESTION_SELECT_PROVIDER` questions this solution reached.
///
/// `resolvedep` (`deps.c:636`) asks in exactly one situation, and the three tests here are its
/// three escapes from asking:
///
/// 1. **A literal match ends the search.** The literal pass `return`s before `%PROVIDES%` is
///    consulted at all (`deps.c:644-675`). So a dependency some package is literally named
///    after is never a question, however many others provide it.
/// 2. **An installed provider returns early** (`deps.c:709`), before the providers list is
///    even finished. Tested against every candidate of the clause rather than only the
///    selected ones. A provider this transaction removes is still in the local database
///    `resolvedep` consults.
/// 3. **One provider is taken without asking** — `count > 1` gates the question
///    (`deps.c:719`).
///
/// Which requirements the descent would have reached at all is `visit_raised_requirements`,
/// shared with [`fidelity`].
///
/// There is no "already answered" test. An answered requirement is encoded with its chosen
/// candidate as its only satisfier. So it fails the third test on its own. That is what lets a
/// caller ask, answer and solve again, without tracking which questions it has already put.
#[must_use]
pub fn ambiguities(
    universe: &Universe<'_>,
    encoded: &Encoded,
    selected: &[SolvableId],
    limits: &Limits,
) -> AmbiguityReport {
    let mut sink = Sink::new(limits);
    visit_raised_requirements(universe, encoded, selected, |requirement, raised| {
        if raised.satisfiers.len() < 2 {
            return;
        }
        // `deps.c:709`. An installed provider is returned without the list ever being
        // completed.
        if raised
            .satisfiers
            .iter()
            .any(|id| universe.get(*id).is_some_and(|solvable| solvable.is_installed()))
        {
            return;
        }
        // The literal pass. A candidate named after the dependency answered it already.
        let named = universe
            .get(requirement.dependent)
            .and_then(|solvable| solvable.depends().ok())
            .and_then(|depends| {
                depends.get(requirement.dependency).and_then(crate::depcmp::dep_name).cloned()
            });
        if let Some(name) = named
            && raised
                .satisfiers
                .iter()
                .any(|id| universe.get(*id).is_some_and(|solvable| *solvable.name() == name))
        {
            return;
        }

        sink.push(|| Ambiguity {
            dependent: requirement.dependent,
            dependency: requirement.dependency,
            providers: raised.satisfiers.to_vec().into_boxed_slice(),
        });
    });

    let (found, dropped) = sink.finish();
    AmbiguityReport { found, dropped }
}

/// A solved request, together with the installed packages that had to go.
#[derive(Debug)]
#[non_exhaustive]
pub struct Planned {
    /// The compiled problem the solution belongs to.
    pub encoded: Encoded,
    /// The candidates selected.
    pub selected: Vec<SolvableId>,
    /// Installed packages the transaction removes, because something it must install
    /// conflicts with them.
    pub removed: Vec<SolvableId>,
    /// Why each entry of `removed` is there.
    ///
    /// `removed` merges four sources and is then sorted, which leaves no trace of which
    /// source an entry came from. This map records the answer where it is known. A caller
    /// reporting a removal reads it instead of inferring one from the plan.
    pub removal_causes: HashMap<SolvableId, RemovalCause>,
    /// The `(replacement, replaced)` pairs the request took from `%REPLACES%`.
    ///
    /// `removal_causes` names one replacement for each removed package. Several packages can
    /// replace the same one, and each takes its install reason from it.
    pub replacements: Vec<(SolvableId, SolvableId)>,
    /// How closely the solution tracked libalpm's greedy descent, and which requirements
    /// departed from it.
    pub fidelity: FidelityReport,
}

/// Why [`solve_with_removals`] takes an installed package away.
///
/// One variant per source that can add to [`Planned::removed`]. They are tested in the order
/// written here, so a package covered by two sources reports the more specific one. A
/// `%REPLACES%` pair names its replaced package through [`Request::remove`], so
/// [`Self::Replaced`] must be tested before [`Self::Requested`] or every replacement reads as
/// a request the caller never made.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum RemovalCause {
    /// A `%REPLACES%` entry of an incoming package names this one.
    Replaced {
        /// The incoming package carrying the `%REPLACES%` entry. The first one, when several
        /// replace this package: [`Planned::replacements`] has each of them.
        replacement: SolvableId,
    },
    /// The caller asked for this package to be removed.
    Requested,
    /// A `%CONFLICTS%` entry ties this package to one the transaction installs.
    Conflicts {
        /// The incoming package on the other side of the conflict. Either side may have
        /// declared it: `%CONFLICTS%` is symmetric once `depcmp` has matched it.
        with: SolvableId,
    },
    /// This package requires something the transaction removes, and `-Rc` cascades rather
    /// than refusing.
    Cascaded {
        /// One package it requires that the transaction removes.
        needed: SolvableId,
    },
    /// The request has no solution while this package stays, and no single clause names the
    /// reason.
    ///
    /// This is what relaxing a pin means, stated plainly. [`Self::Conflicts`] and
    /// [`Self::Cascaded`] are the two shapes that can be named; a solution the solver found
    /// some other way lands here.
    Blocking,
    /// `-Rs` found that nothing left installed needs this package.
    Unneeded,
}

/// The packages of `chosen` that a `%CONFLICTS%` entry of either one ties to `id`.
pub(super) fn conflicting(
    encoded: &Encoded,
    chosen: &HashSet<SolvableId>,
    id: SolvableId,
) -> impl Iterator<Item = SolvableId> {
    encoded
        .problem()
        .iter()
        .filter_map(move |(_, clause)| match clause.kind() {
            ClauseKind::Conflicts { declarer, other } if declarer == id => Some(other),
            ClauseKind::Conflicts { declarer, other } if other == id => Some(declarer),
            _ => None,
        })
        .filter(|with| chosen.contains(with))
}

/// Why a pin that [`solve_with_removals`] relaxed ended up removed.
///
/// A pin is relaxed when the unsatisfiable core blames it. Two situations reach that point. A
/// `%CONFLICTS%` clause ties the package to something the transaction installs, or the package
/// requires something the transaction takes away and `-Rc` cascades. The clause set says which,
/// so neither answer is guessed.
///
/// The conflict test runs first. A package can be both, and the conflict is the nearer cause:
/// it is what made the transaction impossible while the package stayed.
fn relaxed_cause(
    universe: &Universe<'_>,
    encoded: &Encoded,
    chosen: &HashSet<SolvableId>,
    id: SolvableId,
) -> RemovalCause {
    if let Some(with) = conflicting(encoded, chosen, id).next() {
        return RemovalCause::Conflicts { with };
    }

    // An installed satisfier the solution dropped is a package this transaction removes. That
    // is the dependency the cascade followed to reach here.
    if let Some(solvable) = universe.get(id) {
        for dep in solvable.installed_depends().unwrap_or(&[]) {
            for satisfier in universe.satisfiers(dep) {
                let installed =
                    universe.get(satisfier).is_some_and(|candidate| candidate.is_installed());
                if installed && !chosen.contains(&satisfier) {
                    return RemovalCause::Cascaded { needed: satisfier };
                }
            }
        }
    }

    RemovalCause::Blocking
}

/// Puts back each relaxed pin that the request can hold, and returns the solution that holds
/// them.
///
/// The unsatisfiable core names every pin that takes part in one proof. It does not say that
/// each of them must go. When two providers answer a dependency and each conflicts with a
/// different installed package, the core names both packages and one removal is enough. The
/// solver also leaves a package without a pin unselected when no clause asks for it, so a
/// relaxed pin that stays relaxed is a removal.
///
/// The packages `solution` keeps get their pins back first, all at once, so the first answer
/// of the solver stays as it is where it already keeps a package. Each other pin is then put
/// back alone, in identifier order, and it stays only if a solution still exists. The set
/// that remains in `relaxed` is irreducible: no single package of it can stay.
///
/// A pin is appended to a copy of the clause set, so a trial costs one solve and no second
/// encoding. An upgrade satisfies a pin, as it does in [`encode`]: the clause is on the name.
///
/// `forced` holds the pins [`forced_removals`] proved impossible. They get no trial.
fn restore_pins(
    universe: &Universe<'_>,
    request: &Request,
    limits: &Limits,
    relaxed: &mut HashSet<SolvableId>,
    forced: &HashSet<SolvableId>,
    encoded: Encoded,
    solution: Solution,
) -> Result<(Encoded, Solution)> {
    let mut order: Vec<SolvableId> = relaxed.difference(forced).copied().collect();
    if order.is_empty() {
        return Ok((encoded, solution));
    }
    order.sort_unstable();
    let cone = reachable_cone(universe, request, limits)?;
    let pin = |id: SolvableId| {
        let name = universe.get(id)?.name().as_ref();
        let group = in_cone(&cone, universe.candidates_named(name));
        (!group.is_empty()).then_some(group)
    };

    let chosen: HashSet<SolvableId> = solution.selected().iter().copied().collect();
    let (kept, dropped): (Vec<SolvableId>, Vec<SolvableId>) = order
        .into_iter()
        .partition(|id| pin(*id).is_some_and(|group| group.iter().any(|c| chosen.contains(c))));

    let mut current = (encoded, solution);
    let trials = std::iter::once(kept).chain(dropped.into_iter().map(|id| vec![id]));
    for trial in trials.filter(|trial| !trial.is_empty()) {
        let mut candidate = current.0.clone();
        for id in &trial {
            let Some(group) = pin(*id) else { continue };
            candidate.problem.add(
                group.into_iter().map(Lit::positive),
                ClauseKind::Installed { installed: *id },
            );
        }
        check_clause_budget(&candidate.problem, limits)?;
        let outcome = crate::solve::Solver::new(candidate.problem(), *limits).solve()?;
        if let crate::solve::Outcome::Satisfied(solution) = outcome {
            for id in &trial {
                relaxed.remove(id);
            }
            current = (candidate, solution);
        }
    }
    Ok(current)
}

/// The installed packages that cannot stay whatever else is removed, as unit propagation proves.
///
/// Each pin of `encoded` is tested against the problem with no pin at all. A pin refuted there is
/// refuted in every round of [`solve_with_removals`], which only drops pins. A removal that
/// cascades condemns its dependents this way in one pass. The unsatisfiable core names one of
/// them, so the rounds alone cost one encoding for each package: 8.9 s instead of 30 ms for the
/// 1259 packages that need `glibc`.
///
/// A package missing here can still have to go, and the rounds then find it.
fn forced_removals(encoded: &Encoded, limits: &Limits) -> HashSet<SolvableId> {
    let problem = encoded.problem();
    let free = problem.without_pins();
    let pins = problem.iter().filter_map(|(id, clause)| match clause.kind() {
        ClauseKind::Installed { installed } => Some((installed, problem.literals_of(id))),
        _ => None,
    });
    crate::solve::Solver::new(&free, *limits).refuted(pins).into_iter().collect()
}

/// Solves `request`, removing installed packages that stand in the way when policy allows.
///
/// This is `_alpm_sync_prepare`'s conflict step (`sync.c:367`) expressed as a loop rather
/// than as a callback. libalpm asks `ALPM_QUESTION_CONFLICT_PKG` in the middle of resolution.
/// If the answer is yes, it appends the offending local package to `sync->removes` and
/// carries on. Its own default answer is **no**. That is why a library caller sees
/// `ALPM_ERR_CONFLICTING_DEPS` where `pacman` proceeds, since pacman's frontend asks the user.
///
/// piko cannot prompt from a library. Diagnostics are returned to the caller, never printed
/// or logged. So the question becomes a policy on the [`Request`], and the retry becomes
/// explicit. Solve with every installed package pinned. If that is unsatisfiable, relax every pin
/// that no solution can hold (`forced_removals`). If it still is, relax exactly the pins the
/// unsatisfiable core blames, then solve again. Once a solution exists, put back each relaxed pin
/// that the request can hold. A package is removed only when the solver has
/// proved the request impossible while it stays with the packages that do stay.
///
/// # Errors
///
/// As [`encode`], plus [`crate::Error::SolveBudgetExhausted`] and
/// [`crate::Error::SolveInconsistent`] from the solver.
pub fn solve_with_removals(
    universe: &Universe<'_>,
    request: &Request,
    limits: &Limits,
) -> Result<std::result::Result<Planned, Encoded>> {
    let mut relaxed: HashSet<SolvableId> = HashSet::new();
    // Computed after the first failure only: a request that removes nothing pays nothing.
    let mut forced: Option<HashSet<SolvableId>> = None;

    // Each pass relaxes at least one pin. There are finitely many installed packages, so this
    // terminates without needing a bound of its own.
    loop {
        let encoded = encode(universe, request, limits, &relaxed)?;
        let outcome = crate::solve::Solver::new(encoded.problem(), *limits).solve()?;

        let unsat = match outcome {
            crate::solve::Outcome::Satisfied(solution) => {
                let forced = forced.unwrap_or_default();
                let (encoded, solution) = restore_pins(
                    universe,
                    request,
                    limits,
                    &mut relaxed,
                    &forced,
                    encoded,
                    solution,
                )?;
                let mut selected: Vec<SolvableId> = solution.selected().to_vec();
                let chosen: HashSet<SolvableId> = selected.iter().copied().collect();

                // Anything pinned-then-relaxed that the solution did not keep is gone. So is
                // anything the user named for removal.
                let mut removed: Vec<SolvableId> = relaxed
                    .iter()
                    .copied()
                    .chain(request.removals.iter().copied())
                    .filter(|id| !chosen.contains(id))
                    .collect();
                removed.sort_unstable();
                removed.dedup();

                // Each source records its own entries as it contributes them. `or_insert`
                // gives the first source that claims a package, so the order below is the
                // precedence `RemovalCause` documents.
                let mut causes: HashMap<SolvableId, RemovalCause> = HashMap::new();
                for (replacement, replaced) in &request.sysupgrade_replacements {
                    causes
                        .entry(*replaced)
                        .or_insert(RemovalCause::Replaced { replacement: *replacement });
                }
                for id in &request.removals {
                    causes.entry(*id).or_insert(RemovalCause::Requested);
                }
                for id in &relaxed {
                    causes
                        .entry(*id)
                        .or_insert_with(|| relaxed_cause(universe, &encoded, &chosen, *id));
                }

                if request.recursive {
                    // `-s` sweeps orphans out of what survives; those then become removals
                    // too. Run against the installed survivors only. A package this
                    // transaction is *installing* was asked for, directly or transitively,
                    // and is by definition not an orphan.
                    let survivors: Vec<SolvableId> = selected
                        .iter()
                        .copied()
                        .filter(|id| {
                            universe.get(*id).is_some_and(|solvable| solvable.is_installed())
                        })
                        .collect();
                    // Seeded from *everything* being removed, not just what the user named, as
                    // `_alpm_remove_prepare` does (`remove.c:249`): "`-Rcs` == `-Rc` then `-Rs`".
                    // Seeded from the named targets alone, `piko remove -cs phonon-qt6` would take
                    // 4 packages where `pacman -Rcs` takes 35.
                    let orphans = recurse_unneeded(universe, &removed, &survivors, false);
                    let gone: HashSet<SolvableId> = orphans.iter().copied().collect();
                    selected.retain(|id| !gone.contains(id));
                    for id in &orphans {
                        causes.entry(*id).or_insert(RemovalCause::Unneeded);
                    }
                    removed.extend(orphans);
                }

                removed.sort_unstable();
                removed.dedup();
                // A relaxed pin the solution kept is not a removal, and the loop above
                // recorded it anyway. Trimming here keeps the map and the list in step.
                let surviving: HashSet<SolvableId> = removed.iter().copied().collect();
                causes.retain(|id, _| surviving.contains(id));
                let fidelity = fidelity(universe, &encoded, &selected, limits);
                return Ok(Ok(Planned {
                    encoded,
                    selected,
                    removed,
                    removal_causes: causes,
                    replacements: request.sysupgrade_replacements.clone(),
                    fidelity,
                }));
            }
            crate::solve::Outcome::Unsatisfiable(unsat) => unsat,
        };

        if !request.allow_removals {
            return Ok(Err(encoded));
        }

        if forced.is_none() {
            let found = forced.insert(forced_removals(&encoded, limits));
            if !found.is_empty() {
                relaxed.extend(found.iter().copied());
                continue;
            }
        }

        let newly: Vec<SolvableId> = unsat
            .core()
            .iter()
            .filter_map(|id| encoded.problem().get(*id))
            .filter_map(|clause| match clause.kind() {
                ClauseKind::Installed { installed } => Some(installed),
                _ => None,
            })
            .filter(|id| !relaxed.contains(id))
            .collect();

        if newly.is_empty() {
            // Nothing left to give. The request is impossible however much is removed.
            return Ok(Err(encoded));
        }
        relaxed.extend(newly);
    }
}

/// `-s`: drops installed packages that only existed to satisfy the packages being removed.
///
/// A faithful transcription of `_alpm_recursedeps` (`deps.c:579`), whose three phases matter
/// individually:
///
/// 1. `keep` starts as everything still installed once the targets are gone.
/// 2. Everything the **targets** depend on, then, transitively, everything the newly-doomed depend
///    on, moves from `keep` into `rem`. This is filtered to `ALPM_PKG_REASON_DEPEND` unless
///    `include_explicit` (`-Rss`).
/// 3. **Re-widen**: anything a surviving `keep` package still needs moves back out of `rem`. Run to
///    a fixpoint, because rescuing one package can rescue its dependencies too.
///
/// Phase 2 starts from the targets, never from every orphan on the system: `pacman -Rs amberol`
/// removes one package where a whole-system sweep removes eighty-one.
#[must_use]
pub(crate) fn recurse_unneeded(
    universe: &Universe<'_>,
    removing: &[SolvableId],
    surviving: &[SolvableId],
    include_explicit: bool,
) -> Vec<SolvableId> {
    let mut keep: HashSet<SolvableId> = surviving.iter().copied().collect();
    let mut rem: HashSet<SolvableId> = HashSet::new();

    // Phase 2: pull the targets' dependencies out of `keep`, transitively.
    let mut frontier: Vec<SolvableId> = removing.to_vec();
    while let Some(id) = frontier.pop() {
        let Some(solvable) = universe.get(id) else { continue };
        // Installed by construction. `removing` and `surviving` both come from a removal
        // plan, which can only name packages that are on the system.
        let Some(depends) = solvable.installed_depends() else { continue };
        for dep in depends {
            for satisfier in universe.satisfiers(dep) {
                if !keep.contains(&satisfier) {
                    continue;
                }
                let Some(candidate) = universe.get(satisfier) else { continue };
                let sweepable = include_explicit
                    || candidate.install_reason() == Some(alpm_types::PackageInstallReason::Depend);
                if !sweepable {
                    continue;
                }
                keep.remove(&satisfier);
                rem.insert(satisfier);
                frontier.push(satisfier);
            }
        }
    }

    // Phase 3: rescue anything a survivor still needs, to a fixpoint.
    loop {
        let mut rescued: Vec<SolvableId> = Vec::new();
        for id in &keep {
            let Some(solvable) = universe.get(*id) else { continue };
            let Some(depends) = solvable.installed_depends() else { continue };
            for dep in depends {
                for satisfier in universe.satisfiers(dep) {
                    if rem.contains(&satisfier) {
                        rescued.push(satisfier);
                    }
                }
            }
        }
        if rescued.is_empty() {
            break;
        }
        for id in rescued {
            rem.remove(&id);
            keep.insert(id);
        }
    }

    let mut dropped: Vec<SolvableId> = rem.into_iter().collect();
    dropped.sort_unstable();
    dropped
}

/// What a full system upgrade would target.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct Sysupgrade {
    /// Repository candidates to install, in installed-set order.
    pub upgrades: Vec<SolvableId>,
    /// `(replacement, replaced)` pairs from `%REPLACES%`. One package can be replaced by
    /// several, and one can replace several.
    pub replacements: Vec<(SolvableId, SolvableId)>,
    /// What `IgnorePkg`/`IgnoreGroup` kept out, in the same order.
    pub ignored: Vec<IgnoredUpgrade>,
    /// The replacements left out because the transaction already holds their name, in the same
    /// order.
    pub blocked: Vec<BlockedReplacement>,
}

/// A `%REPLACES%` pair a full system upgrade left out: the transaction already holds another
/// package of the name of the replacement, from another repository or from a package file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct BlockedReplacement {
    /// The installed package that is not replaced.
    pub installed: SolvableId,
    /// The repository package that would have replaced it.
    pub replacement: SolvableId,
    /// The package the transaction already holds under that name.
    pub held: SolvableId,
}

/// Which change `IgnorePkg`/`IgnoreGroup` prevented.
///
/// One variant per warning libalpm prints: `check_literal`'s two (`sync.c:96`, `sync.c:106`)
/// and `check_replacers`' one (`sync.c:156`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IgnoredChange {
    /// A newer repository version was available.
    Upgrade,
    /// An older repository version would have been taken, `-Suu` having been asked for.
    Downgrade,
    /// Another package's `%REPLACES%` named the installed one.
    Replacement,
}

/// A change a full system upgrade would have made, had `IgnorePkg`/`IgnoreGroup` not covered
/// one of the two packages involved.
///
/// The available side is carried by value rather than as a [`SolvableId`]. An ignored
/// repository candidate is never interned, so no id names it. `installed` still is one. The
/// installed set is interned unconditionally.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct IgnoredUpgrade {
    /// The installed package that stays as it is.
    pub installed: SolvableId,
    /// The name of the repository package that was passed over. Equal to the installed name
    /// except for [`IgnoredChange::Replacement`].
    pub name: Name,
    /// That package's version.
    pub version: FullVersion,
    /// Which list covered it, and the pattern that matched. Either side of the pair can be
    /// the covered one: `check_literal` tests
    /// `alpm_pkg_should_ignore(spkg) || alpm_pkg_should_ignore(lpkg)`.
    pub reason: IgnoreReason,
    /// What was prevented.
    pub kind: IgnoredChange,
}

/// Chooses what `-Su` would do, mirroring `alpm_sync_sysupgrade` (`sync.c:200`).
///
/// For each installed package, repositories are walked in `pacman.conf` order. The **first
/// one that carries the name at all** decides the outcome. That holds even if it carries the
/// same version and so yields no upgrade. That is libalpm's `found = 1; break`. It is what
/// makes repository priority mean something here, rather than "whichever repo happens to have
/// the newest build".
///
/// Within a repository, `%REPLACES%` is checked **before** the literal name. A replacement
/// matches by `_alpm_depcmp_literal` only. `check_replacers` is explicit: "we only want to
/// consider literal matches at this point". So unlike a conflict it never fires through
/// `%PROVIDES%`.
///
/// The `Usage` gate here is `Upgrade` **alone** (`sync.c:229`). That is a different mask from
/// the `Install|Upgrade` that `resolvedep` applies when the resulting targets' dependencies are
/// resolved. The universe is built with the wider mask, and this applies the narrower one. A
/// repository marked `Usage = Install` may satisfy a dependency, but must not volunteer
/// upgrades.
///
/// `enable_downgrade` is `-Suu`. Without it, a repository version older than the installed one
/// is left alone. libalpm warns "local (%s) is newer than %s (%s)" there. This function simply
/// does not select it.
///
/// # `IgnorePkg`/`IgnoreGroup` is tested on both sides, and an ignored copy still settles the
/// repository
///
/// `check_literal` and `check_replacers` both test
/// `alpm_pkg_should_ignore(spkg) || alpm_pkg_should_ignore(lpkg)`. Only the repository side
/// can be filtered while the universe is interned. An installed package is always interned,
/// because `IgnorePkg` means "do not upgrade it", not "pretend it is not there". So the
/// installed side is tested here, through [`Universe::ignores`]. Without that test, one case
/// is silently bypassed: an `IgnoreGroup` the installed `desc` carries and the repository
/// `desc` does not. piko then upgrades a package pacman leaves alone.
///
/// The repository walk also has to *see* an ignored candidate. `_alpm_db_get_pkgfromcache`
/// finds a package whatever its ignore status, and the caller then `break`s (`sync.c:239-246`).
/// So the first repository carrying the name settles the outcome, even when that outcome is
/// "nothing, it is ignored". Skipping ignored candidates here instead would let a
/// lower-priority repository volunteer an upgrade that pacman never offers.
/// [`Universe::ignored_named`] is what makes them visible again.
///
/// What was passed over is returned in [`Sysupgrade::ignored`]. This one walk decides it. A
/// second pass would have to reproduce the same priority rules.
///
/// # A name the transaction already holds is skipped
///
/// `settled` names the candidates the request already targets or removes. An installed package
/// carrying one of their names is skipped, as `alpm_sync_sysupgrade` skips a package already
/// in `trans->add` or `trans->remove` (`sync.c:211-219`). What this walk adds counts too,
/// because libalpm appends it to `trans->add` before it reaches the next installed package.
/// Without the skip, `piko update 'foo<3'` targets both the named `foo` and the upgrade's
/// `foo`, and the request is unsatisfiable.
///
/// A replacer is tested the same way. When the transaction holds another package of its name, it
/// replaces nothing, and is returned in [`Sysupgrade::blocked`]. This is the `cannot replace %s
/// by %s` of `check_replacers` (`sync.c:170-176`). The walk then goes on as if the repository had
/// no such replacer, so the installed package can still get its own upgrade.
///
/// # Every replacer of one repository is taken
///
/// A package split in several names each part as its replacement, and `check_replacers` returns
/// all of them (`sync.c:124`). Two replacers can also be alternatives that conflict with one
/// another, such as `kodi` and `kodi-gles`. Targeting both makes the request unsatisfiable, so a
/// replacer that conflicts with one already taken is left out. A replacer `settled` names comes
/// first, then repository order: the caller chooses an alternative when it targets it.
#[must_use]
pub fn sysupgrade(
    universe: &Universe<'_>,
    enable_downgrade: bool,
    settled: &[SolvableId],
) -> Sysupgrade {
    let mut result = Sysupgrade::default();
    let mut held: HashMap<String, SolvableId> = HashMap::new();
    for candidate in settled.iter().filter_map(|id| universe.get(*id)) {
        held.entry(candidate.name().to_string()).or_insert(candidate.id());
    }

    for installed in universe.iter().filter(Solvable::is_installed) {
        let name = installed.name().as_ref();
        if held.contains_key(name) {
            continue;
        }
        // The `lpkg` half of the test, which no filter upstream of here can apply.
        let local = universe.ignores().reason(name, installed.groups());

        for index in 0.. {
            let Some(usage) = universe.repository_usage(index) else { break };
            if !usage.contains(crate::config::DbUsage::UPGRADE) {
                continue;
            }

            // `%REPLACES%` first. An ignored replacer is reported and skipped rather than
            // ending the search, matching `check_replacers`' `continue`. So a second replacer
            // in the same repository is still considered, and so is the literal name below. An
            // ignored installed package passes over each of its replacers the same way.
            let replaces_installed = |entry: &alpm_types::PackageRelation| {
                entry.name.as_ref() == name
                    && crate::depcmp::version_satisfies(installed.version(), entry)
            };
            let ignored_replacers = universe
                .ignored_in(index)
                .filter(|candidate| candidate.package().replaces().iter().any(replaces_installed));
            for candidate in ignored_replacers {
                result.ignored.push(IgnoredUpgrade {
                    installed: installed.id(),
                    name: candidate.package().name().clone(),
                    version: candidate.package().version().clone(),
                    reason: candidate.reason().clone(),
                    kind: IgnoredChange::Replacement,
                });
            }
            let (mut replacers, others): (Vec<Solvable<'_>>, Vec<Solvable<'_>>) = universe
                .replacers_of(name)
                .iter()
                .filter_map(|id| universe.get(*id))
                .filter(|candidate| {
                    candidate.origin() == Origin::Repository(index)
                        && candidate.replaces().iter().any(replaces_installed)
                })
                .partition(|candidate| settled.contains(&candidate.id()));
            replacers.extend(others);
            if let Some(reason) = &local {
                for replacer in replacers.drain(..) {
                    result.ignored.push(IgnoredUpgrade {
                        installed: installed.id(),
                        name: replacer.name().clone(),
                        version: replacer.version().clone(),
                        reason: reason.clone(),
                        kind: IgnoredChange::Replacement,
                    });
                }
            }
            replacers.retain(|replacer| match held.get(replacer.name().as_ref()) {
                Some(holder) if *holder != replacer.id() => {
                    result.blocked.push(BlockedReplacement {
                        installed: installed.id(),
                        replacement: replacer.id(),
                        held: *holder,
                    });
                    false
                }
                _ => true,
            });
            if !replacers.is_empty() {
                let mut taken: Vec<Solvable<'_>> = Vec::new();
                for replacer in replacers {
                    if !taken.iter().any(|other| in_conflict(&replacer, other)) {
                        held.insert(replacer.name().to_string(), replacer.id());
                        result.replacements.push((replacer.id(), installed.id()));
                        taken.push(replacer);
                    }
                }
                break;
            }

            // Then the literal name. A match settles the matter for this package. That holds
            // whether or not it is newer, and whether or not it is ignored.
            let literal = universe.candidates_named(name).iter().copied().find(|id| {
                universe.get(*id).is_some_and(|c| c.origin() == Origin::Repository(index))
            });
            if let Some((id, candidate)) = literal.and_then(|id| Some((id, universe.get(id)?))) {
                let change =
                    ignored_change(installed.version(), candidate.version(), enable_downgrade);
                match (change, local.clone()) {
                    (Some(kind), Some(reason)) => result.ignored.push(IgnoredUpgrade {
                        installed: installed.id(),
                        name: candidate.name().clone(),
                        version: candidate.version().clone(),
                        reason,
                        kind,
                    }),
                    (Some(_), None) => {
                        held.insert(name.to_owned(), id);
                        result.upgrades.push(id);
                    }
                    (None, _) => {}
                }
                break;
            }

            // No usable candidate. The repository may still carry an ignored copy, which
            // settles the search the same way an ordinary one would.
            let mut ignored_here = universe.ignored_named(name).filter(|c| c.repository() == index);
            if let Some(candidate) = ignored_here.next() {
                if let Some(kind) = ignored_change(
                    installed.version(),
                    candidate.package().version(),
                    enable_downgrade,
                ) {
                    result.ignored.push(IgnoredUpgrade {
                        installed: installed.id(),
                        name: candidate.package().name().clone(),
                        version: candidate.package().version().clone(),
                        reason: candidate.reason().clone(),
                        kind,
                    });
                }
                break;
            }
        }
    }

    result
}

/// Whether `%CONFLICTS%` keeps `a` and `b` apart, whichever of the two declares it.
fn in_conflict(a: &Solvable<'_>, b: &Solvable<'_>) -> bool {
    a.conflicts().iter().any(|conflict| b.satisfies(conflict))
        || b.conflicts().iter().any(|conflict| a.satisfies(conflict))
}

/// Which change a version pair would have produced, or `None` when it would have produced
/// none.
///
/// The ignore test is nested inside the version comparison, never the other way round. An
/// ignored package already at the repository version has had nothing prevented. Neither has one
/// whose repository copy is older while `-Suu` was not asked for. `check_literal` nests them
/// the same way, which is why it stays silent in both cases.
fn ignored_change(
    installed: &FullVersion,
    available: &FullVersion,
    enable_downgrade: bool,
) -> Option<IgnoredChange> {
    if available > installed {
        Some(IgnoredChange::Upgrade)
    } else if available < installed && enable_downgrade {
        Some(IgnoredChange::Downgrade)
    } else {
        None
    }
}

#[cfg(test)]
#[expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a failing assertion in a test should abort it loudly"
)]
mod tests {
    use super::*;
    use crate::config::DbUsage;
    use crate::fixture::{BuiltScenario, PackageSpec, Scenario};
    use crate::resolve::IgnoreList;
    use crate::solve::UniverseOptions;

    fn universe_of(scenario: &BuiltScenario, usage: DbUsage) -> Universe<'_> {
        Universe::build(
            scenario.local(),
            scenario.repos().iter().map(|db| (usage, db)),
            UniverseOptions::new().usage(DbUsage::ALL),
        )
        .unwrap()
    }

    fn named<'a>(universe: &Universe<'a>, ids: &[SolvableId]) -> Vec<&'a str> {
        ids.iter().filter_map(|id| universe.get(*id)).map(|s| s.name().as_ref()).collect()
    }

    /// The repository build of `name`. A target named on the command line resolves to this
    /// one.
    fn from_repository(universe: &Universe<'_>, name: &str) -> SolvableId {
        universe
            .candidates_named(name)
            .iter()
            .copied()
            .find(|id| universe.get(*id).is_some_and(|candidate| !candidate.is_installed()))
            .unwrap()
    }

    /// `--needed` drops the target's unit clause. Nothing then forces the solver to pick the
    /// repository build, and "every installed package must remain" keeps the installed copy.
    /// That is the reinstall `pacman -S --needed` skips.
    #[test]
    fn a_needed_target_already_at_the_repository_version_keeps_the_installed_copy() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("app", "1.0.0-1"))
            .repo("core", [PackageSpec::new("app", "1.0.0-1")])
            .build();
        let universe = universe_of(&scenario, DbUsage::ALL);
        let limits = Limits::default();
        let target = from_repository(&universe, "app");

        let plain = solve_with_removals(&universe, &Request::new().target(target), &limits)
            .unwrap()
            .expect("reinstalling a package at its own version must solve");
        assert!(
            plain.selected.contains(&target),
            "without --needed the target clause forces the repository build"
        );

        let request = Request::new().needed(true).target(target);
        let planned = solve_with_removals(&universe, &request, &limits)
            .unwrap()
            .expect("a skipped target leaves a solvable request");
        assert!(!planned.selected.contains(&target), "--needed must not reinstall app");
    }

    /// The test compares versions. A target the repository has moved on from is still
    /// upgraded.
    #[test]
    fn a_needed_target_the_repository_has_moved_on_from_is_still_upgraded() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("app", "1.0.0-1"))
            .repo("core", [PackageSpec::new("app", "2.0.0-1")])
            .build();
        let universe = universe_of(&scenario, DbUsage::ALL);
        let target = from_repository(&universe, "app");

        let request = Request::new().needed(true).target(target);
        let planned = solve_with_removals(&universe, &request, &Limits::default())
            .unwrap()
            .expect("an upgrade must solve");
        assert!(planned.selected.contains(&target), "--needed must not hold back an upgrade");
    }

    #[test]
    fn a_newer_repository_version_is_an_upgrade() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("app", "1.0.0-1"))
            .repo("core", [PackageSpec::new("app", "2.0.0-1")])
            .build();
        let universe = universe_of(&scenario, DbUsage::ALL);

        let result = sysupgrade(&universe, false, &[]);
        assert_eq!(named(&universe, &result.upgrades), ["app"]);
    }

    #[test]
    fn an_identical_version_is_not_an_upgrade() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("app", "1.0.0-1"))
            .repo("core", [PackageSpec::new("app", "1.0.0-1")])
            .build();
        let universe = universe_of(&scenario, DbUsage::ALL);

        assert!(sysupgrade(&universe, false, &[]).upgrades.is_empty());
    }

    /// libalpm warns "local (%s) is newer than %s (%s)" and leaves it alone unless
    /// `enable_downgrade`. Real repositories are never behind a synced system, so this path
    /// gets only fixture coverage.
    #[test]
    fn an_older_repository_version_is_taken_only_with_downgrade() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("app", "2.0.0-1"))
            .repo("core", [PackageSpec::new("app", "1.0.0-1")])
            .build();
        let universe = universe_of(&scenario, DbUsage::ALL);

        assert!(sysupgrade(&universe, false, &[]).upgrades.is_empty());
        assert_eq!(named(&universe, &sysupgrade(&universe, true, &[]).upgrades), ["app"]);
    }

    /// `-Su` gates on `Upgrade` alone (`sync.c:229`), a narrower mask than the
    /// `Install|Upgrade` used when resolving the resulting targets' dependencies.
    #[test]
    fn a_repository_without_upgrade_usage_volunteers_nothing() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("app", "1.0.0-1"))
            .repo("core", [PackageSpec::new("app", "2.0.0-1")])
            .build();
        let universe = universe_of(&scenario, DbUsage::INSTALL);

        assert!(
            sysupgrade(&universe, false, &[]).upgrades.is_empty(),
            "Usage = Install may satisfy a dependency but must not offer upgrades"
        );
    }

    #[test]
    fn a_replaces_entry_produces_a_replacement_pair() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("old-name", "1.0.0-1"))
            .repo("core", [PackageSpec::new("new-name", "2.0.0-1").replaces(["old-name"])])
            .build();
        let universe = universe_of(&scenario, DbUsage::ALL);

        let result = sysupgrade(&universe, false, &[]);
        assert_eq!(result.replacements.len(), 1);
        let (replacement, replaced) = result.replacements[0];
        assert_eq!(universe.get(replacement).unwrap().name().as_ref(), "new-name");
        assert_eq!(universe.get(replaced).unwrap().name().as_ref(), "old-name");
    }

    /// The names of the replacements `result` took, in order.
    fn replacement_names<'a>(universe: &Universe<'a>, result: &Sysupgrade) -> Vec<&'a str> {
        named(universe, &result.replacements.iter().map(|(by, _)| *by).collect::<Vec<_>>())
    }

    /// A package split in several: `check_replacers` returns each part, and the plan installs
    /// all of them in place of the old one.
    #[test]
    fn every_replacer_of_a_repository_is_taken() {
        let part = |name: &str| PackageSpec::new(name, "2.0.0-1").replaces(["sasl-plugins"]);
        let scenario = Scenario::new()
            .installed(PackageSpec::new("sasl-plugins", "1.0.0-1"))
            .repo("core", [part("sasl-gssapi"), part("sasl-ldap"), part("sasl-sql")])
            .repo("extra", [part("sasl-other")])
            .build();
        let universe = universe_of(&scenario, DbUsage::ALL);

        let result = sysupgrade(&universe, false, &[]);
        assert_eq!(
            replacement_names(&universe, &result),
            ["sasl-gssapi", "sasl-ldap", "sasl-sql"],
            "the first repository with a replacer settles the search"
        );

        let request = Request::new().with_sysupgrade(&universe, false);
        let planned =
            solve_with_removals(&universe, &request, &Limits::default()).unwrap().unwrap();
        assert_eq!(named(&universe, &planned.selected), ["sasl-gssapi", "sasl-ldap", "sasl-sql"]);
        assert_eq!(named(&universe, &planned.removed), ["sasl-plugins"]);
        let first = result.replacements[0].0;
        assert_eq!(
            planned.removal_causes.get(&planned.removed[0]),
            Some(&RemovalCause::Replaced { replacement: first })
        );
    }

    /// Two replacers that conflict are alternatives. Taking both leaves no solution, so the
    /// first one is taken, or the one the request already targets.
    #[test]
    fn a_replacer_in_conflict_with_one_already_taken_is_left_out() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("kodi-x11", "1.0.0-1"))
            .repo(
                "extra",
                [
                    PackageSpec::new("kodi", "2.0.0-1").replaces(["kodi-x11"]),
                    PackageSpec::new("kodi-gles", "2.0.0-1")
                        .replaces(["kodi-x11"])
                        .provides(["kodi"])
                        .conflicts(["kodi"]),
                    PackageSpec::new("kodi-tools", "2.0.0-1").replaces(["kodi-x11"]),
                ],
            )
            .build();
        let universe = universe_of(&scenario, DbUsage::ALL);
        let gles = universe.candidates_named("kodi-gles")[0];

        for (request, expected) in [
            (Request::new(), ["kodi", "kodi-tools"]),
            (Request::new().target(gles), ["kodi-gles", "kodi-tools"]),
        ] {
            let request = request.with_sysupgrade(&universe, false);
            let planned =
                solve_with_removals(&universe, &request, &Limits::default()).unwrap().unwrap();
            assert_eq!(named(&universe, &planned.selected), expected);
            assert_eq!(named(&universe, &planned.removed), ["kodi-x11"]);
        }
    }

    /// `extra` replaces `old` by a `new` the transaction already takes from `core`: as a named
    /// target, then as the upgrade of an installed `new`, which the walk reaches first. Targeting
    /// both leaves no solution. `old` gets its own upgrade, if a repository has one.
    #[test]
    fn a_replacer_whose_name_another_repository_fills_is_left_out() {
        for (named_target, upgrade_of_old) in [(true, false), (true, true), (false, false)] {
            let mut extra = vec![PackageSpec::new("new", "3.0.0-1").replaces(["old"])];
            if upgrade_of_old {
                extra.push(PackageSpec::new("old", "2.0.0-1"));
            }
            let mut scenario = Scenario::new().installed(PackageSpec::new("old", "1.0.0-1"));
            if !named_target {
                scenario = scenario.installed(PackageSpec::new("new", "1.0.0-1"));
            }
            let scenario = scenario
                .repo("core", [PackageSpec::new("new", "2.0.0-1")])
                .repo("extra", extra)
                .build();
            let universe = universe_of(&scenario, DbUsage::ALL);
            let from = |index| {
                let wanted = Origin::Repository(index);
                let mut all = universe.candidates_named("new").iter().copied();
                all.find(|id| universe.get(*id).unwrap().origin() == wanted).unwrap()
            };
            let mut request = Request::new();
            if named_target {
                request = request.target(from(0));
            }

            let request = request.with_sysupgrade(&universe, false);

            let old = universe.installed_named("old").unwrap().id();
            assert_eq!(
                request.blocked_replacements(),
                [BlockedReplacement { installed: old, replacement: from(1), held: from(0) }]
            );
            assert!(request.sysupgrade_replacements().is_empty());
            let planned =
                solve_with_removals(&universe, &request, &Limits::default()).unwrap().unwrap();
            assert!(planned.selected.contains(&from(0)));
            assert!(planned.removed.is_empty(), "{:?}", named(&universe, &planned.removed));
            assert_eq!(planned.selected.contains(&old), !upgrade_of_old);
        }
    }

    /// `IgnorePkg` on the installed package holds back each of its replacers, and each one is
    /// reported.
    #[test]
    fn every_replacer_of_an_ignored_package_is_reported() {
        let part = |name: &str| PackageSpec::new(name, "2.0.0-1").replaces(["old"]);
        let scenario = Scenario::new()
            .installed(PackageSpec::new("old", "1.0.0-1"))
            .repo("core", [part("new-a"), part("new-b")])
            .build();
        let ignored = vec!["old".to_owned()];
        let ignores = IgnoreList::new(&ignored, &[]);
        let universe = ignoring(&scenario, &ignores);

        let result = sysupgrade(&universe, false, &[]);
        assert!(result.replacements.is_empty());
        let names: Vec<&str> = result.ignored.iter().map(|entry| entry.name.as_ref()).collect();
        assert_eq!(names, ["new-a", "new-b"]);
    }

    /// A replacement held back does not end the walk: `check_replacers` returns nothing, so
    /// `alpm_sync_sysupgrade` looks at the literal name, then at the next repository.
    #[test]
    fn a_held_back_replacement_does_not_hide_the_upgrade_held_back_too() {
        let replacer = || PackageSpec::new("new", "2.0.0-1").replaces(["old"]);
        let upgrade = || PackageSpec::new("old", "1.5.0-1");
        for repositories in
            [vec![vec![replacer(), upgrade()]], vec![vec![replacer()], vec![upgrade()]]]
        {
            let mut scenario = Scenario::new().installed(PackageSpec::new("old", "1.0.0-1"));
            for (index, packages) in repositories.into_iter().enumerate() {
                scenario = scenario.repo(["core", "extra"][index], packages);
            }
            let scenario = scenario.build();
            let ignored = vec!["old".to_owned()];
            let ignores = IgnoreList::new(&ignored, &[]);
            let universe = ignoring(&scenario, &ignores);

            let result = sysupgrade(&universe, false, &[]);
            assert!(result.replacements.is_empty() && result.upgrades.is_empty());
            let held: Vec<_> =
                result.ignored.iter().map(|entry| (entry.name.as_ref(), entry.kind)).collect();
            assert_eq!(
                held,
                [("new", IgnoredChange::Replacement), ("old", IgnoredChange::Upgrade)]
            );
        }
    }

    /// Each package provides and needs one name, so the clauses are few and each one is long. Only
    /// the count of lookups sees it. A conflict costs the same lookups, and one that matches
    /// nothing adds no clause at all.
    #[test]
    fn packages_that_all_answer_one_relation_are_stopped_by_the_lookup_bound() {
        let limits = Limits { solve_max_lookups: 1000, ..Limits::default() };
        let spec = |index: usize| {
            PackageSpec::new(&format!("pkg{index}"), "1.0.0-1").provides(["shared=1"])
        };
        let depends: Vec<_> = (0..100).map(|index| spec(index).depends(["shared"])).collect();
        let conflicts: Vec<_> = (0..100)
            .map(|index| spec(index).depends(["shared=2"]).conflicts(["shared=2"]))
            .collect();
        for packages in [depends, conflicts] {
            let scenario = Scenario::new().repo("core", packages).build();
            let universe = universe_of(&scenario, DbUsage::ALL);
            let all: Vec<SolvableId> = universe.iter().map(|each| each.id()).collect();
            let request = all.into_iter().fold(Request::new(), Request::target);

            let error = encode(&universe, &request, &limits, &HashSet::new()).unwrap_err();
            assert!(matches!(error, Error::TooManyLookups { max: 1000 }), "got {error:?}");
            encode(&universe, &request, &Limits::default(), &HashSet::new()).unwrap();
        }
    }

    /// `check_replacers` matches with `_alpm_depcmp_literal` only, so a version constraint on
    /// the `%REPLACES%` entry is honoured.
    #[test]
    fn a_replaces_entry_honours_its_version_constraint() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("old-name", "3.0.0-1"))
            .repo("core", [PackageSpec::new("new-name", "2.0.0-1").replaces(["old-name<2.0"])])
            .build();
        let universe = universe_of(&scenario, DbUsage::ALL);

        assert!(
            sysupgrade(&universe, false, &[]).replacements.is_empty(),
            "installed 3.0.0-1 does not satisfy `old-name<2.0`"
        );
    }

    /// Replacers are checked before literals, so a repository offering both settles on the
    /// replacement.
    #[test]
    fn a_replacement_wins_over_a_literal_upgrade_in_the_same_repository() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("app", "1.0.0-1"))
            .repo(
                "core",
                [
                    PackageSpec::new("app", "2.0.0-1"),
                    PackageSpec::new("app-ng", "2.0.0-1").replaces(["app"]),
                ],
            )
            .build();
        let universe = universe_of(&scenario, DbUsage::ALL);

        let result = sysupgrade(&universe, false, &[]);
        assert!(result.upgrades.is_empty(), "the replacement settles it");
        assert_eq!(result.replacements.len(), 1);
        assert_eq!(universe.get(result.replacements[0].0).unwrap().name().as_ref(), "app-ng");
    }

    /// The first repository carrying the name decides, even when it offers no upgrade and a
    /// later repository would have. This is libalpm's `found = 1; break`. It is what makes
    /// repository priority mean something.
    #[test]
    fn the_first_repository_carrying_the_name_settles_it() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("app", "1.0.0-1"))
            .repo("core", [PackageSpec::new("app", "1.0.0-1")])
            .repo("extra", [PackageSpec::new("app", "9.0.0-1")])
            .build();
        let universe = universe_of(&scenario, DbUsage::ALL);

        assert!(
            sysupgrade(&universe, false, &[]).upgrades.is_empty(),
            "core carries app at the installed version, so extra is never consulted"
        );
    }
    /// A universe built with `ignores` as its `IgnorePkg` and `IgnoreGroup` lists.
    fn ignoring<'a>(scenario: &'a BuiltScenario, ignores: &'a IgnoreList) -> Universe<'a> {
        Universe::build(
            scenario.local(),
            scenario.repos().iter().map(|db| (DbUsage::ALL, db)),
            UniverseOptions::new().usage(DbUsage::ALL).ignores(ignores),
        )
        .unwrap()
    }

    #[test]
    fn an_ignored_upgrade_is_reported_instead_of_taken() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("gedit", "46.2-1"))
            .repo("core", [PackageSpec::new("gedit", "47.0-1")])
            .build();
        let ignored = vec!["gedit".to_owned()];
        let ignores = IgnoreList::new(&ignored, &[]);
        let universe = ignoring(&scenario, &ignores);

        let result = sysupgrade(&universe, false, &[]);
        assert!(result.upgrades.is_empty());
        assert_eq!(result.ignored.len(), 1);
        assert_eq!(result.ignored[0].kind, IgnoredChange::Upgrade);
        assert_eq!(result.ignored[0].version.to_string(), "47.0-1");
    }

    /// The ignore test is nested inside the version comparison. A held-back package that has
    /// nothing to be held back from has had nothing prevented, and libalpm stays silent.
    #[test]
    fn an_ignored_package_already_at_the_repository_version_reports_nothing() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("gedit", "47.0-1"))
            .repo("core", [PackageSpec::new("gedit", "47.0-1")])
            .build();
        let ignored = vec!["gedit".to_owned()];

        let ignores = IgnoreList::new(&ignored, &[]);
        assert!(sysupgrade(&ignoring(&scenario, &ignores), false, &[]).ignored.is_empty());
    }

    /// Without `-Suu` an older repository version was never going to be taken, so nothing was
    /// prevented. With it, the downgrade is what `IgnorePkg` held back.
    #[test]
    fn an_older_ignored_version_is_reported_only_under_downgrade() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("gedit", "47.0-1"))
            .repo("core", [PackageSpec::new("gedit", "46.2-1")])
            .build();
        let ignored = vec!["gedit".to_owned()];
        let ignores = IgnoreList::new(&ignored, &[]);
        let universe = ignoring(&scenario, &ignores);

        assert!(sysupgrade(&universe, false, &[]).ignored.is_empty());
        let downgraded = sysupgrade(&universe, true, &[]);
        assert_eq!(downgraded.ignored.len(), 1);
        assert_eq!(downgraded.ignored[0].kind, IgnoredChange::Downgrade);
    }

    /// `check_replacers` warns and `continue`s rather than replacing.
    #[test]
    fn an_ignored_replacer_is_reported_and_not_applied() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("old", "1.0.0-1"))
            .repo("core", [PackageSpec::new("new", "2.0.0-1").replaces(["old"])])
            .build();
        let ignored = vec!["new".to_owned()];
        let ignores = IgnoreList::new(&ignored, &[]);
        let universe = ignoring(&scenario, &ignores);

        let result = sysupgrade(&universe, false, &[]);
        assert!(result.replacements.is_empty());
        assert_eq!(result.ignored.len(), 1);
        assert_eq!(result.ignored[0].kind, IgnoredChange::Replacement);
        assert_eq!(result.ignored[0].name.as_ref(), "new");
    }

    /// `check_literal` tests `should_ignore(spkg) || should_ignore(lpkg)`. Only the repository
    /// side can be filtered while interning. So an `IgnoreGroup` that only the installed `desc`
    /// carries is the case a candidate-side filter alone lets through.
    #[test]
    fn an_ignore_group_carried_only_by_the_installed_package_still_holds_the_upgrade_back() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("app", "1.0.0-1").groups(["held"]))
            .repo("core", [PackageSpec::new("app", "2.0.0-1")])
            .build();
        let groups = vec!["held".to_owned()];
        let ignores = IgnoreList::new(&[], &groups);
        let universe = ignoring(&scenario, &ignores);

        let result = sysupgrade(&universe, false, &[]);
        assert!(
            result.upgrades.is_empty(),
            "the installed side of the test must hold the upgrade back, as `lpkg` does"
        );
        assert_eq!(result.ignored.len(), 1);
        assert_eq!(result.ignored[0].kind, IgnoredChange::Upgrade);
    }

    /// `_alpm_db_get_pkgfromcache` finds a package whatever its ignore status, so the first
    /// repository carrying the name settles the outcome. A lower-priority repository must not
    /// volunteer an upgrade pacman never offers.
    #[test]
    fn an_ignored_copy_in_the_first_repository_settles_the_search() {
        // Only `core`'s copy carries the ignored group. So `extra`'s newer copy is a perfectly
        // ordinary candidate. It must still never be reached.
        let scenario = Scenario::new()
            .installed(PackageSpec::new("app", "1.0.0-1"))
            .repo("core", [PackageSpec::new("app", "2.0.0-1").groups(["held"])])
            .repo("extra", [PackageSpec::new("app", "3.0.0-1")])
            .build();
        let groups = vec!["held".to_owned()];
        let ignores = IgnoreList::new(&[], &groups);
        let universe = ignoring(&scenario, &ignores);

        let result = sysupgrade(&universe, false, &[]);
        assert!(
            result.upgrades.is_empty(),
            "core carries the name, ignored or not, so extra is never consulted"
        );
        assert_eq!(result.ignored.len(), 1);
        assert_eq!(result.ignored[0].version.to_string(), "2.0.0-1", "core's copy, not extra's");
    }

    /// The names `resolve_targets` put on `request`, in the order it added them.
    fn resolved<'a>(universe: &Universe<'a>, targets: &[&str]) -> Vec<&'a str> {
        let owned: Vec<String> = targets.iter().map(|target| (*target).to_owned()).collect();
        let resolution =
            resolve_targets(universe, Request::new(), &owned, &Limits::default()).unwrap();
        named(universe, resolution.request.targets())
    }

    #[test]
    fn a_group_target_expands_to_every_member() {
        let scenario = Scenario::new()
            .repo(
                "core",
                [
                    PackageSpec::new("editor", "1.0.0-1").groups(["tools"]),
                    PackageSpec::new("linker", "1.0.0-1").groups(["tools"]),
                    PackageSpec::new("unrelated", "1.0.0-1"),
                ],
            )
            .build();
        let universe = universe_of(&scenario, DbUsage::ALL);

        let mut members = resolved(&universe, &["tools"]);
        members.sort_unstable();
        assert_eq!(members, ["editor", "linker"]);
    }

    /// pacman tries the name as a package first. So a package and a group sharing a name
    /// install the package alone, rather than both.
    #[test]
    fn a_package_wins_over_a_group_of_the_same_name() {
        let scenario = Scenario::new()
            .repo(
                "core",
                [
                    PackageSpec::new("tools", "1.0.0-1"),
                    PackageSpec::new("member", "1.0.0-1").groups(["tools"]),
                ],
            )
            .build();
        let universe = universe_of(&scenario, DbUsage::ALL);

        assert_eq!(resolved(&universe, &["tools"]), ["tools"]);
    }

    /// A target whose name exists and whose version does not must name the version that is
    /// there. Reported together with the refusal, because the two answer different questions
    /// and only one of them is about spelling.
    #[test]
    fn a_target_whose_version_is_unavailable_names_the_closest_candidate() {
        let scenario = Scenario::new().repo("core", [PackageSpec::new("app", "1.0.0-1")]).build();
        let universe = universe_of(&scenario, DbUsage::ALL);

        let failure = resolve_targets(
            &universe,
            Request::new(),
            &["app>=2.0".to_owned()],
            &Limits::default(),
        )
        .unwrap_err();
        assert!(
            matches!(
                &failure,
                TargetResolutionFailure::NotFound { target, nearest: Some(nearest) }
                    if target == "app>=2.0" && nearest.to_string() == "app 1.0.0-1 (core)"
            ),
            "{failure:?}"
        );
    }

    /// A name no candidate carries has nothing to name, and must not borrow some other
    /// package's.
    #[test]
    fn a_target_naming_nothing_at_all_has_no_closest_candidate() {
        let scenario = Scenario::new().repo("core", [PackageSpec::new("app", "1.0.0-1")]).build();
        let universe = universe_of(&scenario, DbUsage::ALL);

        let failure =
            resolve_targets(&universe, Request::new(), &["absent".to_owned()], &Limits::default())
                .unwrap_err();
        assert!(
            matches!(
                &failure,
                TargetResolutionFailure::NotFound { target, nearest: None } if target == "absent"
            ),
            "{failure:?}"
        );
    }

    /// A member both enabled repositories carry expands to one target. So the at-most-one
    /// clause on its name has one unit to agree with, not two to contradict. Offering both
    /// candidates makes this request unsatisfiable.
    #[test]
    fn a_member_carried_by_two_repositories_still_solves() {
        let scenario = Scenario::new()
            .repo("core", [PackageSpec::new("shared", "1.0.0-1").groups(["tools"])])
            .repo("extra", [PackageSpec::new("shared", "2.0.0-1").groups(["tools"])])
            .build();
        let universe = universe_of(&scenario, DbUsage::ALL);

        let resolution =
            resolve_targets(&universe, Request::new(), &["tools".to_owned()], &Limits::default())
                .unwrap();
        let planned = solve_with_removals(&universe, &resolution.request, &Limits::default())
            .unwrap()
            .expect("a group target must not encode an unsatisfiable request");

        let selected: Vec<String> = planned
            .selected
            .iter()
            .filter_map(|id| universe.get(*id))
            .filter(|candidate| candidate.name().as_ref() == "shared")
            .map(|candidate| candidate.version().to_string())
            .collect();
        assert_eq!(selected, ["1.0.0-1"], "core's build, and only it");
    }

    /// A scenario with a three-member group in `core`, plus one package outside it.
    fn three_member_group() -> BuiltScenario {
        Scenario::new()
            .repo(
                "core",
                [
                    PackageSpec::new("editor", "1.0.0-1").groups(["tools"]),
                    PackageSpec::new("linker", "1.0.0-1").groups(["tools"]),
                    PackageSpec::new("viewer", "1.0.0-1").groups(["tools"]),
                    PackageSpec::new("unrelated", "1.0.0-1"),
                ],
            )
            .build()
    }

    /// The question is reported whether or not it was answered, so a frontend can ask and then
    /// resolve again.
    #[test]
    fn a_group_target_is_reported_with_its_members() {
        let scenario = three_member_group();
        let universe = universe_of(&scenario, DbUsage::ALL);

        let resolution =
            resolve_targets(&universe, Request::new(), &["tools".to_owned()], &Limits::default())
                .unwrap();
        assert_eq!(resolution.groups.len(), 1);
        assert_eq!(resolution.groups[0].name, "tools");
        let mut members = named(&universe, &resolution.groups[0].members);
        members.sort_unstable();
        assert_eq!(members, ["editor", "linker", "viewer"]);
    }

    /// A literal target is not a group, so it raises no question.
    #[test]
    fn a_literal_target_reports_no_group() {
        let scenario = three_member_group();
        let universe = universe_of(&scenario, DbUsage::ALL);

        let resolution = resolve_targets(
            &universe,
            Request::new(),
            &["unrelated".to_owned()],
            &Limits::default(),
        )
        .unwrap();
        assert!(resolution.groups.is_empty());
    }

    #[test]
    fn an_answered_group_targets_only_the_members_it_names() {
        let scenario = three_member_group();
        let universe = universe_of(&scenario, DbUsage::ALL);

        let first =
            resolve_targets(&universe, Request::new(), &["tools".to_owned()], &Limits::default())
                .unwrap();
        let chosen: Vec<SolvableId> = first.groups[0]
            .members
            .iter()
            .copied()
            .filter(|id| universe.get(*id).is_some_and(|m| m.name().as_ref() != "linker"))
            .collect();
        let request =
            Request::new().choose_group(GroupChoice { group: "tools".to_owned(), chosen });

        let answered =
            resolve_targets(&universe, request, &["tools".to_owned()], &Limits::default()).unwrap();
        let mut targets = named(&universe, answered.request.targets());
        targets.sort_unstable();
        assert_eq!(targets, ["editor", "viewer"]);
    }

    /// Keeping nothing is an answer, not a target that failed to resolve. The group still
    /// exists. So the emptiness test that says "this name is not a group" must run before the
    /// answer is applied.
    #[test]
    fn a_group_answered_with_nothing_resolves_to_no_target() {
        let scenario = three_member_group();
        let universe = universe_of(&scenario, DbUsage::ALL);

        let request = Request::new()
            .choose_group(GroupChoice { group: "tools".to_owned(), chosen: Vec::new() });
        let resolution =
            resolve_targets(&universe, request, &["tools".to_owned()], &Limits::default())
                .expect("an empty answer is not a resolution failure");

        assert!(resolution.request.targets().is_empty());
        assert_eq!(resolution.groups.len(), 1, "the question is still reported");
    }

    /// An answer restricts one group. It is not a second way of naming a package.
    #[test]
    fn an_answer_naming_a_package_outside_the_group_is_ignored() {
        let scenario = three_member_group();
        let universe = universe_of(&scenario, DbUsage::ALL);

        let outsider = universe.candidates_named("unrelated").first().copied().unwrap();
        let request = Request::new()
            .choose_group(GroupChoice { group: "tools".to_owned(), chosen: vec![outsider] });
        let resolution =
            resolve_targets(&universe, request, &["tools".to_owned()], &Limits::default()).unwrap();

        assert!(resolution.request.targets().is_empty());
    }

    /// An answer names one group. Another group on the same command line is untouched by it.
    #[test]
    fn an_answer_applies_to_its_own_group_only() {
        let scenario = Scenario::new()
            .repo(
                "core",
                [
                    PackageSpec::new("editor", "1.0.0-1").groups(["tools"]),
                    PackageSpec::new("linker", "1.0.0-1").groups(["tools"]),
                    PackageSpec::new("viewer", "1.0.0-1").groups(["media"]),
                ],
            )
            .build();
        let universe = universe_of(&scenario, DbUsage::ALL);

        let editor = universe.candidates_named("editor").first().copied().unwrap();
        let request = Request::new()
            .choose_group(GroupChoice { group: "tools".to_owned(), chosen: vec![editor] });
        let targets = ["tools".to_owned(), "media".to_owned()];
        let resolution = resolve_targets(&universe, request, &targets, &Limits::default()).unwrap();

        let mut named = named(&universe, resolution.request.targets());
        named.sort_unstable();
        assert_eq!(named, ["editor", "viewer"]);
    }

    // --- `ALPM_QUESTION_SELECT_PROVIDER` -------------------------------------------------

    /// Solves `target` against `scenario`. Returns what it would install and the questions it
    /// raised, both as names, so no id outlives the universe it belongs to.
    fn ask(scenario: &BuiltScenario, target: &str) -> (Vec<String>, Vec<(String, Vec<String>)>) {
        let limits = Limits::default();
        let universe = universe_of(scenario, DbUsage::ALL);
        let id = resolve_target(&universe, &target.parse().unwrap()).expect("target resolves");
        let request = Request::new().target(id);
        let planned = solve_with_removals(&universe, &request, &limits).unwrap().unwrap();

        let installing = planned
            .selected
            .iter()
            .filter_map(|id| universe.get(*id))
            .filter(|solvable| !solvable.is_installed())
            .map(|solvable| solvable.name().to_string())
            .collect();
        let report = ambiguities(&universe, &planned.encoded, &planned.selected, &limits);
        assert_eq!(report.dropped(), 0);
        let questions = report
            .found()
            .iter()
            .map(|ambiguity| {
                let relation = universe
                    .get(ambiguity.dependent)
                    .and_then(|solvable| solvable.depends().ok())
                    .and_then(|depends| depends.get(ambiguity.dependency).map(ToString::to_string))
                    .unwrap();
                let providers = named(&universe, &ambiguity.providers)
                    .into_iter()
                    .map(ToOwned::to_owned)
                    .collect();
                (relation, providers)
            })
            .collect();
        (installing, questions)
    }

    /// Two providers, nothing installed answering it: `count > 1` at `deps.c:719`.
    #[test]
    fn two_providers_raise_one_question() {
        let scenario = Scenario::new()
            .repo(
                "core",
                [
                    PackageSpec::new("app", "1.0.0-1").depends(["virtual"]),
                    PackageSpec::new("impl-a", "1.0.0-1").provides(["virtual"]),
                    PackageSpec::new("impl-b", "1.0.0-1").provides(["virtual"]),
                ],
            )
            .build();

        let (installing, questions) = ask(&scenario, "app");
        assert!(
            installing.contains(&"impl-a".to_owned()),
            "the default is the head: {installing:?}"
        );
        assert_eq!(questions.len(), 1, "{questions:?}");
        assert_eq!(questions[0].0, "virtual");
        assert_eq!(questions[0].1, ["impl-a", "impl-b"], "in preference order");
    }

    /// The literal pass `return`s before `%PROVIDES%` is read at all (`deps.c:644-675`). So a
    /// dependency some package is literally named after is never a question, however many
    /// other packages provide it.
    #[test]
    fn a_literal_match_is_never_a_question() {
        let scenario = Scenario::new()
            .repo(
                "core",
                [
                    PackageSpec::new("app", "1.0.0-1").depends(["virtual"]),
                    PackageSpec::new("virtual", "1.0.0-1"),
                    PackageSpec::new("impl-a", "1.0.0-1").provides(["virtual"]),
                    PackageSpec::new("impl-b", "1.0.0-1").provides(["virtual"]),
                ],
            )
            .build();

        let (installing, questions) = ask(&scenario, "app");
        assert!(installing.contains(&"virtual".to_owned()), "{installing:?}");
        assert!(questions.is_empty(), "the literal match ended the search: {questions:?}");
    }

    /// `deps.c:709` returns an already-installed provider without ever finishing the list.
    #[test]
    fn an_installed_provider_is_never_a_question() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("impl-b", "1.0.0-1").provides(["virtual"]))
            .repo(
                "core",
                [
                    PackageSpec::new("app", "1.0.0-1").depends(["virtual"]),
                    PackageSpec::new("impl-a", "1.0.0-1").provides(["virtual"]),
                ],
            )
            .build();

        let (_installing, questions) = ask(&scenario, "app");
        assert!(questions.is_empty(), "{questions:?}");
    }

    /// `count == 1` is taken without asking.
    #[test]
    fn a_single_provider_is_never_a_question() {
        let scenario = Scenario::new()
            .repo(
                "core",
                [
                    PackageSpec::new("app", "1.0.0-1").depends(["virtual"]),
                    PackageSpec::new("impl-a", "1.0.0-1").provides(["virtual"]),
                ],
            )
            .build();

        let (_installing, questions) = ask(&scenario, "app");
        assert!(questions.is_empty(), "{questions:?}");
    }

    /// The scope filter, shared with [`fidelity`]. `encode` emits a requirement for every
    /// `%DEPENDS%` entry of every candidate in the cone. Without the filter, an unrelated
    /// installed package's ambiguous dependency would be asked about on every plan.
    #[test]
    fn an_untouched_installed_package_raises_no_question() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("impl-b", "1.0.0-1").provides(["virtual"]))
            .installed(PackageSpec::new("host", "1.0.0-1").depends(["virtual"]))
            .repo(
                "core",
                [
                    PackageSpec::new("unrelated", "1.0.0-1"),
                    PackageSpec::new("impl-a", "1.0.0-1").provides(["virtual"]),
                    PackageSpec::new("impl-c", "1.0.0-1").provides(["virtual"]),
                ],
            )
            .build();

        let (_installing, questions) = ask(&scenario, "unrelated");
        assert!(
            questions.is_empty(),
            "installing `unrelated` decides nothing about `host`: {questions:?}"
        );
    }

    /// Answering selects the named provider instead of the head of the list.
    #[test]
    fn an_answer_selects_the_provider_it_names() {
        let scenario = Scenario::new()
            .repo(
                "core",
                [
                    PackageSpec::new("app", "1.0.0-1").depends(["virtual"]),
                    PackageSpec::new("impl-a", "1.0.0-1").provides(["virtual"]),
                    PackageSpec::new("impl-b", "1.0.0-1").provides(["virtual"]),
                ],
            )
            .build();

        let limits = Limits::default();
        let universe = universe_of(&scenario, DbUsage::ALL);
        let app = resolve_target(&universe, &"app".parse().unwrap()).unwrap();
        let impl_b = resolve_target(&universe, &"impl-b".parse().unwrap()).unwrap();
        let request = Request::new().target(app).choose_provider(ProviderChoice {
            dependent: app,
            dependency: 0,
            chosen: impl_b,
        });
        let planned = solve_with_removals(&universe, &request, &limits).unwrap().unwrap();

        let installing = named(&universe, &planned.selected);
        assert!(installing.contains(&"impl-b"), "{installing:?}");
        assert!(!installing.contains(&"impl-a"), "the answer excludes the head: {installing:?}");

        // An answered requirement has one satisfier, so it fails `count > 1` and is never
        // asked again. That is what lets a caller loop without tracking what it has asked.
        let report = ambiguities(&universe, &planned.encoded, &planned.selected, &limits);
        assert!(report.is_empty(), "{:?}", report.found().len());
        // The answer is what the descent would now have taken, so it is not a divergence.
        assert_eq!(
            planned.fidelity.fidelity(),
            Fidelity::Greedy,
            "{:?}",
            planned.fidelity.diverged()
        );
    }

    /// The answer narrows the clause instead of reordering it. Here `impl-b`, selected for
    /// `helper`'s `asdf`, already satisfies `app`'s `virtual`, so `Solver::decide` never reads the
    /// order.
    #[test]
    fn an_answer_binds_even_when_another_requirement_already_answered_it() {
        let scenario = Scenario::new()
            .repo(
                "core",
                [
                    PackageSpec::new("app", "1.0.0-1").depends(["helper", "virtual"]),
                    PackageSpec::new("helper", "1.0.0-1").depends(["asdf"]),
                    PackageSpec::new("impl-a", "1.0.0-1").provides(["virtual"]),
                    PackageSpec::new("impl-b", "1.0.0-1").provides(["virtual", "asdf"]),
                ],
            )
            .build();

        let limits = Limits::default();
        let universe = universe_of(&scenario, DbUsage::ALL);
        let app = resolve_target(&universe, &"app".parse().unwrap()).unwrap();
        let impl_a = resolve_target(&universe, &"impl-a".parse().unwrap()).unwrap();

        // Unanswered, `impl-b` answers both requirements and `impl-a` is never needed.
        let plain =
            solve_with_removals(&universe, &Request::new().target(app), &limits).unwrap().unwrap();
        let installing = named(&universe, &plain.selected);
        assert!(installing.contains(&"impl-b"), "{installing:?}");
        assert!(!installing.contains(&"impl-a"), "{installing:?}");

        // Answered, `impl-a` satisfies `virtual` and `impl-b` still satisfies `asdf`.
        let request = Request::new().target(app).choose_provider(ProviderChoice {
            dependent: app,
            // `virtual` is the second `%DEPENDS%` entry.
            dependency: 1,
            chosen: impl_a,
        });
        let answered = solve_with_removals(&universe, &request, &limits).unwrap().unwrap();
        let installing = named(&universe, &answered.selected);
        assert!(installing.contains(&"impl-a"), "the answer must bind: {installing:?}");
        assert!(installing.contains(&"impl-b"), "and `asdf` still needs it: {installing:?}");
    }

    /// The answer is keyed by `(dependent, dependency)`, so it does not reach `host`'s identical
    /// requirement.
    #[test]
    fn an_answer_does_not_reach_an_untouched_installed_package() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("impl-b", "1.0.0-1").provides(["virtual"]))
            .installed(PackageSpec::new("host", "1.0.0-1").depends(["virtual"]))
            .repo(
                "core",
                [
                    PackageSpec::new("app", "1.0.0-1").depends(["virtual"]),
                    PackageSpec::new("impl-a", "1.0.0-1").provides(["virtual"]),
                    PackageSpec::new("impl-c", "1.0.0-1").provides(["virtual"]),
                ],
            )
            .build();

        let limits = Limits::default();
        let universe = universe_of(&scenario, DbUsage::ALL);
        let app = resolve_target(&universe, &"app".parse().unwrap()).unwrap();
        let impl_c = resolve_target(&universe, &"impl-c".parse().unwrap()).unwrap();
        let request = Request::new().target(app).choose_provider(ProviderChoice {
            dependent: app,
            dependency: 0,
            chosen: impl_c,
        });
        let planned = solve_with_removals(&universe, &request, &limits).unwrap().unwrap();

        let installing: Vec<&str> = planned
            .selected
            .iter()
            .filter_map(|id| universe.get(*id))
            .filter(|solvable| !solvable.is_installed())
            .map(|solvable| solvable.name().as_ref())
            .collect();
        assert_eq!(installing, ["app", "impl-c"], "`host` keeps `impl-b`: {installing:?}");
    }

    /// A stale answer — one naming a candidate that cannot satisfy the requirement — leaves
    /// the full candidate list. Narrowing to nothing would forbid the dependent outright and
    /// report an impossibility with no stated cause.
    #[test]
    fn a_stale_answer_is_ignored() {
        let scenario = Scenario::new()
            .repo(
                "core",
                [
                    PackageSpec::new("app", "1.0.0-1").depends(["virtual"]),
                    PackageSpec::new("impl-a", "1.0.0-1").provides(["virtual"]),
                    PackageSpec::new("impl-b", "1.0.0-1").provides(["virtual"]),
                    PackageSpec::new("stranger", "1.0.0-1"),
                ],
            )
            .build();

        let limits = Limits::default();
        let universe = universe_of(&scenario, DbUsage::ALL);
        let app = resolve_target(&universe, &"app".parse().unwrap()).unwrap();
        let stranger = resolve_target(&universe, &"stranger".parse().unwrap()).unwrap();
        let request = Request::new().target(app).choose_provider(ProviderChoice {
            dependent: app,
            dependency: 0,
            chosen: stranger,
        });
        let planned = solve_with_removals(&universe, &request, &limits).unwrap().unwrap();

        let installing = named(&universe, &planned.selected);
        assert!(installing.contains(&"impl-a"), "the list stands: {installing:?}");
        assert!(!installing.contains(&"stranger"), "{installing:?}");
    }

    /// Two providers answer the dependency of the target, and each conflicts with a different
    /// installed package. The unsatisfiable core names both installed packages, and one
    /// removal is enough.
    #[test]
    fn a_conflict_one_removal_settles_removes_one_package() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("a", "1.0.0-1"))
            .installed(PackageSpec::new("b", "1.0.0-1"))
            .repo(
                "core",
                [
                    PackageSpec::new("t", "1.0.0-1").depends(["x"]),
                    PackageSpec::new("p1", "1.0.0-1").provides(["x"]).conflicts(["a"]),
                    PackageSpec::new("p2", "1.0.0-1").provides(["x"]).conflicts(["b"]),
                ],
            )
            .build();
        let universe = universe_of(&scenario, DbUsage::ALL);
        let target = from_repository(&universe, "t");

        let planned =
            solve_with_removals(&universe, &Request::new().target(target), &Limits::default())
                .unwrap()
                .unwrap();

        let removed = named(&universe, &planned.removed);
        assert_eq!(removed.len(), 1, "{removed:?}");
        let provider = if removed == ["a"] { "p1" } else { "p2" };
        let selected = named(&universe, &planned.selected);
        assert!(selected.contains(&provider), "{selected:?} with {removed:?} removed");
        assert!(
            matches!(
                planned.removal_causes.get(&planned.removed[0]),
                Some(RemovalCause::Conflicts { .. })
            ),
            "{:?}",
            planned.removal_causes
        );
    }

    /// The target conflicts with the installed `foo`, whose upgrade conflicts with `baz`. The
    /// core names `x` too, because `x` requires `foo`. The upgrade of `foo` still satisfies
    /// `x`, so `x` stays.
    #[test]
    fn a_dependent_of_an_upgraded_package_is_not_removed() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("foo", "1-1").conflicts(["t"]))
            .installed(PackageSpec::new("baz", "1-1"))
            .installed(PackageSpec::new("x", "1-1").depends(["foo"]))
            .repo(
                "core",
                [PackageSpec::new("t", "1-1"), PackageSpec::new("foo", "2-1").conflicts(["baz"])],
            )
            .build();
        let universe = universe_of(&scenario, DbUsage::ALL);
        let target = from_repository(&universe, "t");

        let planned =
            solve_with_removals(&universe, &Request::new().target(target), &Limits::default())
                .unwrap()
                .unwrap();

        let removed = named(&universe, &planned.removed);
        assert!(!removed.contains(&"x"), "{removed:?}");
        let selected = named(&universe, &planned.selected);
        assert!(selected.contains(&"x"), "{selected:?}");
    }

    /// A package that conflicts with the target has no solution that keeps it, so its pin
    /// stays relaxed and the package is removed.
    #[test]
    fn a_package_the_request_cannot_hold_is_still_removed() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("old", "1-1"))
            .installed(PackageSpec::new("bystander", "1-1"))
            .repo("core", [PackageSpec::new("new", "1-1").conflicts(["old"])])
            .build();
        let universe = universe_of(&scenario, DbUsage::ALL);
        let target = from_repository(&universe, "new");

        let planned =
            solve_with_removals(&universe, &Request::new().target(target), &Limits::default())
                .unwrap()
                .unwrap();

        assert_eq!(named(&universe, &planned.removed), ["old"]);
    }

    /// A cascade is found in one pass, through a dependency with two providers that both go. A
    /// package with another provider stays, and every removal names what it needed.
    #[test]
    fn a_cascade_is_found_without_a_round_for_each_package() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("base", "1-1"))
            .installed(PackageSpec::new("left", "1-1").depends(["base"]).provides(["side"]))
            .installed(PackageSpec::new("right", "1-1").depends(["base"]).provides(["side"]))
            .installed(PackageSpec::new("top", "1-1").depends(["side"]))
            .installed(PackageSpec::new("spare", "1-1").provides(["base-like"]))
            .installed(PackageSpec::new("stays", "1-1").depends(["base-like"]))
            .build();
        let universe = universe_of(&scenario, DbUsage::ALL);
        let base = universe.installed_named("base").unwrap().id();
        let request = Request::new().remove(base).allow_removals(true);

        let encoded = encode(&universe, &request, &Limits::default(), &HashSet::new()).unwrap();
        let mut forced: Vec<SolvableId> =
            forced_removals(&encoded, &Limits::default()).into_iter().collect();
        forced.sort_unstable();
        assert_eq!(named(&universe, &forced), ["left", "right", "top"]);

        let planned =
            solve_with_removals(&universe, &request, &Limits::default()).unwrap().unwrap();
        assert_eq!(named(&universe, &planned.removed), ["base", "left", "right", "top"]);
        for id in &forced {
            let cause = planned.removal_causes.get(id);
            assert!(matches!(cause, Some(RemovalCause::Cascaded { .. })), "got {cause:?}");
        }
    }

    /// A scenario with `broken` installed and depending on `absent`, which nothing installed
    /// provides. That is the state a `pacman -Rdd` of `absent` leaves behind.
    ///
    /// `absent_in_repository` decides whether a repository could supply it. `broken` always
    /// has a repository copy at its own version. That copy gives the relaxation loop a clause
    /// to relax. So this shape costs one package rather than the whole transaction.
    fn broken_scenario(absent_in_repository: bool) -> BuiltScenario {
        let mut core = vec![PackageSpec::new("app", "1.0.0-1")];
        if absent_in_repository {
            core.push(PackageSpec::new("absent", "1.0.0-1"));
        }
        Scenario::new()
            .installed(PackageSpec::new("broken", "26.04-1").depends(["absent"]))
            .installed(PackageSpec::new("bystander", "1.0.0-1"))
            .repo("core", core)
            .repo("third", [PackageSpec::new("broken", "26.04-1").depends(["absent"])])
            .build()
    }

    /// Installing something unrelated leaves alone a package whose dependency was already
    /// unsatisfiable, as `alpm_checkdeps` does (`deps.c:369`).
    #[test]
    fn an_already_broken_dependency_of_an_untouched_installed_package_is_not_a_removal() {
        let scenario = broken_scenario(false);
        let universe = universe_of(&scenario, DbUsage::ALL);
        let target = from_repository(&universe, "app");

        let planned =
            solve_with_removals(&universe, &Request::new().target(target), &Limits::default())
                .unwrap()
                .expect("a pre-existing broken dependency must not make the request impossible");

        assert!(
            planned.removed.is_empty(),
            "nothing was asked to be removed: {:?}",
            named(&universe, &planned.removed)
        );
        assert!(named(&universe, &planned.selected).contains(&"app"), "the target was dropped");
    }

    /// The dependency is left broken, not repaired.
    ///
    /// pacman does not install a satisfier for a dependency that was already unmet. So a
    /// candidate that could supply one must not be pulled into the transaction either.
    #[test]
    fn an_already_broken_dependency_is_not_repaired_either() {
        let scenario = broken_scenario(true);
        let universe = universe_of(&scenario, DbUsage::ALL);
        let target = from_repository(&universe, "app");

        let planned =
            solve_with_removals(&universe, &Request::new().target(target), &Limits::default())
                .unwrap()
                .expect("an available satisfier must not change the answer");

        let selected = named(&universe, &planned.selected);
        assert!(planned.removed.is_empty(), "{:?}", named(&universe, &planned.removed));
        assert!(!selected.contains(&"absent"), "the broken dependency was repaired: {selected:?}");
    }

    /// Without a repository copy of the broken package, no `ClauseKind::Installed` clause is
    /// available to relax. An encoded clause would then fail the whole transaction.
    #[test]
    fn an_already_broken_dependency_without_a_repository_copy_still_solves() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("broken", "26.04-1").depends(["absent"]))
            .repo("core", [PackageSpec::new("app", "1.0.0-1")])
            .build();
        let universe = universe_of(&scenario, DbUsage::ALL);
        let target = from_repository(&universe, "app");

        let planned =
            solve_with_removals(&universe, &Request::new().target(target), &Limits::default())
                .unwrap()
                .expect("the request has a solution: leave the broken package alone");
        assert!(planned.removed.is_empty(), "{:?}", named(&universe, &planned.removed));
    }

    /// The skip is for installed candidates only. A repository build's `%DEPENDS%` stays hard,
    /// so upgrading a package whose dependency is unsatisfiable is still refused.
    ///
    /// `alpm_checkdeps`' forward pass runs over `trans->add` and raises exactly this, which is
    /// the `ALPM_ERR_UNSATISFIED_DEPS` a `pacman -Su` reports.
    #[test]
    fn upgrading_a_package_whose_dependency_is_unsatisfiable_is_still_refused() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("broken", "26.04-1").depends(["absent"]))
            .repo("third", [PackageSpec::new("broken", "27.01-1").depends(["absent"])])
            .build();
        let universe = universe_of(&scenario, DbUsage::ALL);
        let target = from_repository(&universe, "broken");

        let outcome =
            solve_with_removals(&universe, &Request::new().target(target), &Limits::default())
                .unwrap();
        assert!(outcome.is_err(), "the upgrade cannot be planned; its dependency has no satisfier");
    }

    /// A requirement no clause encodes is also a requirement neither self-report may count.
    ///
    /// Both read `Encoded::requirements`. So dropping the entry keeps a broken dependency out
    /// of the fidelity measure and out of the provider question at once.
    #[test]
    fn an_already_broken_dependency_reaches_neither_self_report() {
        let scenario = broken_scenario(true);
        let universe = universe_of(&scenario, DbUsage::ALL);
        let limits = Limits::default();
        let target = from_repository(&universe, "app");

        let planned = solve_with_removals(&universe, &Request::new().target(target), &limits)
            .unwrap()
            .unwrap();

        assert_eq!(planned.fidelity.fidelity(), Fidelity::Greedy, "{:?}", planned.fidelity);
        let questions = ambiguities(&universe, &planned.encoded, &planned.selected, &limits);
        assert!(questions.found().is_empty(), "{:?}", questions.found());
    }

    /// The skipped entry is reported rather than dropped, naming the package and which of its
    /// `%DEPENDS%` entries went unanswered.
    #[test]
    fn an_already_broken_dependency_is_recorded_on_the_encoding() {
        let scenario = broken_scenario(false);
        let universe = universe_of(&scenario, DbUsage::ALL);
        let target = from_repository(&universe, "app");

        let planned =
            solve_with_removals(&universe, &Request::new().target(target), &Limits::default())
                .unwrap()
                .unwrap();

        let installed_broken = universe.installed_named("broken").unwrap().id();
        assert_eq!(
            planned.encoded.broken(),
            [BrokenDependency { dependent: installed_broken, dependency: 0 }],
            "the encoding must name what it left out"
        );
    }

    /// An installed package the request already targets or removes by name is skipped, and
    /// so is one named like a replacement this walk added before it. The walk runs in name
    /// order, so `aold` adds `znew` before the installed `znew` is reached.
    #[test]
    fn a_name_the_request_or_a_replacement_holds_is_skipped() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("held", "1.0.0-1"))
            .installed(PackageSpec::new("znew", "1.0.0-1"))
            .installed(PackageSpec::new("aold", "1.0.0-1"))
            .installed(PackageSpec::new("free", "1.0.0-1"))
            .repo(
                "core",
                [
                    PackageSpec::new("held", "2.0.0-1"),
                    PackageSpec::new("free", "2.0.0-1"),
                    PackageSpec::new("znew", "2.0.0-1").replaces(["aold"]),
                ],
            )
            .build();
        let universe = universe_of(&scenario, DbUsage::ALL);
        let installed_held = universe
            .candidates_named("held")
            .iter()
            .copied()
            .find(|id| universe.get(*id).unwrap().is_installed())
            .unwrap();

        let result = sysupgrade(&universe, false, &[installed_held]);

        assert_eq!(named(&universe, &result.upgrades), ["free"]);
        let replacements: Vec<(String, String)> = result
            .replacements
            .iter()
            .map(|(by, of)| {
                (
                    universe.get(*by).unwrap().name().to_string(),
                    universe.get(*of).unwrap().name().to_string(),
                )
            })
            .collect();
        assert_eq!(replacements, [("znew".to_owned(), "aold".to_owned())]);
    }

    /// `libvirt` provides its own name without its epoch, and `gluster` needs that version.
    fn own_provider(version: &str) -> PackageSpec {
        PackageSpec::new("libvirt", version).provides(["libvirt=12"])
    }

    fn gluster() -> PackageSpec {
        PackageSpec::new("gluster", "1:12-1").depends(["libvirt=12"])
    }

    /// The names selected for `targets`, sorted, or `None` when the request has no solution.
    fn solved(scenario: &BuiltScenario, targets: &[&str]) -> Option<Vec<String>> {
        let universe = universe_of(scenario, DbUsage::ALL);
        let request = targets.iter().fold(Request::new(), |request, target| {
            request.target(resolve_target(&universe, &target.parse().unwrap()).unwrap())
        });
        let planned = solve_with_removals(&universe, &request, &Limits::default()).unwrap().ok()?;
        assert!(planned.removed.is_empty(), "{:?}", named(&universe, &planned.removed));
        assert_eq!(planned.fidelity.fidelity(), Fidelity::Greedy);
        let mut names: Vec<String> =
            named(&universe, &planned.selected).into_iter().map(str::to_owned).collect();
        names.sort_unstable();
        Some(names)
    }

    /// `alpm_checkdeps` tests an installed package with `_alpm_depcmp`, which has no guard on the
    /// name. So the installed copy answers, and nothing replaces it.
    #[test]
    fn an_installed_package_answers_through_its_own_name() {
        let scenario = Scenario::new()
            .installed(own_provider("1:12-1"))
            .repo("core", [own_provider("1:12-2"), gluster()])
            .build();
        let universe = universe_of(&scenario, DbUsage::ALL);
        let request = Request::new().target(from_repository(&universe, "gluster"));

        let planned = solve_with_removals(&universe, &request, &Limits::default())
            .unwrap()
            .expect("the installed libvirt answers libvirt=12");

        let installed = universe.installed_named("libvirt").unwrap().id();
        assert!(planned.selected.contains(&installed), "libvirt stays as it is");
        assert_eq!(named(&universe, &planned.selected).len(), 2);
        assert_eq!(planned.fidelity.fidelity(), Fidelity::Greedy);
    }

    /// `resolvedep` pulls no package in through its own name, whether the package is absent or
    /// its installed version does not answer. `libvirt=12` is no target either.
    #[test]
    fn a_dependency_pulls_no_package_in_through_its_own_name() {
        let absent = Scenario::new().repo("core", [own_provider("1:12-1"), gluster()]).build();
        assert_eq!(solved(&absent, &["gluster"]), None);

        let outdated = Scenario::new()
            .installed(PackageSpec::new("libvirt", "1:11-1").provides(["libvirt=11"]))
            .repo("core", [own_provider("1:12-1"), gluster()])
            .build();
        assert_eq!(solved(&outdated, &["gluster"]), None);

        let universe = universe_of(&absent, DbUsage::ALL);
        assert!(resolve_target(&universe, &"libvirt=12".parse().unwrap()).is_none());
    }

    /// A package the transaction already holds is tested with `_alpm_depcmp`: a target, or a
    /// package that another dependency pulled in, at any depth. The order of the targets, and of
    /// the dependencies of one package, does not change the answer.
    #[test]
    fn a_package_of_the_transaction_answers_through_its_own_name() {
        let scenario = Scenario::new()
            .repo(
                "core",
                [
                    own_provider("1:12-1"),
                    gluster(),
                    PackageSpec::new("virt-install", "5-1").depends(["libvirt-python"]),
                    PackageSpec::new("libvirt-python", "12-1").depends(["libvirt"]),
                    PackageSpec::new("both", "1-1").depends(["libvirt=12", "libvirt"]),
                ],
            )
            .build();

        for targets in [["gluster", "libvirt"], ["libvirt", "gluster"]] {
            assert_eq!(solved(&scenario, &targets).unwrap(), ["gluster", "libvirt"]);
        }
        for targets in [["gluster", "virt-install"], ["virt-install", "gluster"]] {
            assert_eq!(
                solved(&scenario, &targets).unwrap(),
                ["gluster", "libvirt", "libvirt-python", "virt-install"]
            );
        }
        assert_eq!(solved(&scenario, &["both"]).unwrap(), ["both", "libvirt"]);
    }

    /// A dependency that an installed package answers pulls nothing in, so the repository copy of
    /// `libvirt` is not in the transaction, and the installed one does not answer `libvirt=12`.
    #[test]
    fn a_dependency_already_answered_holds_no_package_in_the_transaction() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("libvirt", "1:11-1").provides(["libvirt=11"]))
            .repo(
                "core",
                [
                    own_provider("1:12-1"),
                    gluster(),
                    PackageSpec::new("client", "1-1").depends(["libvirt"]),
                    PackageSpec::new("recent", "1-1").depends(["libvirt>=1:12"]),
                ],
            )
            .build();

        assert_eq!(solved(&scenario, &["client", "gluster"]), None);
        assert_eq!(
            solved(&scenario, &["gluster", "recent"]).unwrap(),
            ["gluster", "libvirt", "recent"]
        );
    }

    /// A package file that is a target answers as a repository target does.
    #[test]
    fn a_package_file_answers_through_its_own_name() {
        let (name, version) = ("libvirt".parse().unwrap(), "1:12-1".parse().unwrap());
        let file = crate::solve::FilePackage::new(
            crate::EntryName::new(&name, &version).unwrap(),
            "libvirt-1:12-1-x86_64.pkg.tar.zst".parse().unwrap(),
            Vec::new(),
            vec!["libvirt=12".parse().unwrap()],
            Vec::new(),
            Vec::new(),
            Vec::new(),
            4096,
        );
        let files = [&file];
        let scenario = Scenario::new().repo("core", [gluster()]).build();
        let universe = Universe::build(
            scenario.local(),
            scenario.repos().iter().map(|db| (DbUsage::ALL, db)),
            UniverseOptions::new().files(&files),
        )
        .unwrap();
        let gluster = Request::new().target(from_repository(&universe, "gluster"));
        let solve = |request: &Request| {
            solve_with_removals(&universe, request, &Limits::default()).unwrap().is_ok()
        };

        assert!(!solve(&gluster), "a file that is no target is not pulled in");
        assert!(solve(&gluster.target(universe.file_candidates()[0])));
    }

    /// A package that needs its own name in the version it provides needs nothing else.
    #[test]
    fn a_package_answers_its_own_dependency_through_its_own_name() {
        let scenario = Scenario::new()
            .repo(
                "core",
                [
                    own_provider("1:12-1").depends(["libvirt=12"]),
                    PackageSpec::new("app", "1-1").depends(["libvirt"]),
                ],
            )
            .build();

        assert_eq!(solved(&scenario, &["libvirt"]).unwrap(), ["libvirt"]);
        assert_eq!(solved(&scenario, &["app"]).unwrap(), ["app", "libvirt"]);
    }

    /// The reverse pass of `alpm_checkdeps` has no guard either: an upgrade that still provides
    /// the version keeps the installed dependent, and one that does not breaks it.
    #[test]
    fn an_installed_dependent_accepts_an_upgrade_through_its_own_name() {
        for (upgrade, holds) in [("libvirt=12", true), ("libvirt=13", false)] {
            let scenario = Scenario::new()
                .installed(own_provider("1:12-1"))
                .installed(gluster())
                .repo("core", [PackageSpec::new("libvirt", "1:12-2").provides([upgrade])])
                .build();
            let universe = universe_of(&scenario, DbUsage::ALL);
            let request =
                Request::new().target(from_repository(&universe, "libvirt")).allow_removals(false);

            let outcome = solve_with_removals(&universe, &request, &Limits::default()).unwrap();
            assert_eq!(outcome.is_ok(), holds, "{upgrade}");
        }
    }

    /// Removing `libvirt` breaks `gluster`, so `-R` refuses and `-Rc` takes both.
    #[test]
    fn a_removal_breaks_a_dependent_through_the_name_of_the_package() {
        let scenario =
            Scenario::new().installed(own_provider("1:12-1")).installed(gluster()).build();
        let universe = universe_of(&scenario, DbUsage::ALL);
        let request = Request::new().remove(universe.installed_named("libvirt").unwrap().id());
        let limits = Limits::default();

        let refused = request.clone().allow_removals(false);
        assert!(solve_with_removals(&universe, &refused, &limits).unwrap().is_err());
        let cascade = request.allow_removals(true);
        let cascade = solve_with_removals(&universe, &cascade, &limits).unwrap().unwrap();
        assert_eq!(named(&universe, &cascade.removed), ["gluster", "libvirt"]);
    }
}
