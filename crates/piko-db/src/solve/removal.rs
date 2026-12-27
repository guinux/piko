//! Planning a removal — the algorithm shared by `piko plan -R` and `piko remove`.
//!
//! One function, every caller, on purpose. `piko plan -R` is the *oracle* for `piko remove`. It
//! is what has been diffed against `pacman -R/-Rs/-Rc --print` across 85 real packages with
//! zero disagreements. If the two computed their plans separately, that verification would
//! stop applying to the operation that actually deletes files. The first divergence between
//! them would then appear as data loss rather than as a failing test. Living here rather than
//! in a frontend crate keeps that property true for any future frontend, not just the CLI's two
//! commands.
//!
//! # No repository is needed to remove something
//!
//! The universe a removal is solved against can be built from the local database alone. This
//! is not an optimisation taken on faith. `Request::is_removal_only` restricts the candidate
//! set to what is already installed, so repository candidates are inert. The test
//! `a_removal_plan_is_the_same_with_and_without_repositories` in
//! `crates/piko-db/tests/plan_real_system.rs` checks this against the real database over `-R`,
//! `-Rs`, and `-Rc` alike. This matters in practice. A chroot being torn down may have no
//! sync database at all. Requiring one would fail a removal there for no reason.
//!
//! # `HoldPkg` does not live here
//!
//! `HoldPkg` is a **pacman frontend** guard, not a libalpm rule. It sits at
//! `src/pacman/remove.c:133`, with nothing corresponding in `lib/libalpm/`.
//! [`removal_names`] exists so a frontend can
//! apply that guard against the *prepared* removal list (`alpm_trans_get_remove`, not the names
//! the user typed). The guard itself, its prompt, and its `pacman.conf` parsing are a
//! frontend's concern.

use std::collections::HashSet;

use crate::solve::glob::{
    Expansion, ExpansionFailure, expand_installed_names, expand_installed_targets,
};
use crate::solve::{
    AmbiguityReport, Diagnosis, Plan, PlanExplanation, Request, Step, Universe, explain_plan,
    solve_with_removals,
};
use crate::{EntryName, Error, Limits, local::LocalDatabase};

/// Which flavour of removal to plan.
#[derive(Clone, Copy, Debug, Default)]
pub struct RemovalOptions {
    /// `-s`: also remove dependencies that nothing needs once the targets are gone.
    pub recursive: bool,
    /// `-c`: remove dependents too, instead of refusing.
    pub cascade: bool,
    /// Also say why each package is removed.
    ///
    /// An option rather than always-on work. The explanation walks the clause set, which a
    /// caller that only prints the plan never needs.
    pub explain: bool,
}

/// Why a removal could not be planned.
#[derive(Debug)]
#[non_exhaustive]
pub enum RemovalFailure {
    /// A target names neither an installed package nor a group any installed package
    /// belongs to.
    NotInstalled(String),
    /// Removing the targets would break the system, and `-c` was not given.
    ///
    /// Carries the diagnosis: what kind of failure it is, and the chain of facts that makes
    /// the refusal actionable rather than a bare "cannot remove". Left as data, because
    /// rendering it is the frontend's half.
    ///
    /// Boxed, like [`Self::Planner`]: a diagnosis carries a fact listing and a remedy list,
    /// and this enum is returned by value from every removal that succeeds.
    WouldBreakSystem(Box<Diagnosis>),
    /// The planner itself failed.
    Planner(Box<Error>),
}

/// A removal plan, with what the glob targets selected to reach it.
///
/// The expansions are here rather than inside [`Removal::outcome`] because a caller needs them
/// on both branches. A refusal names packages the user may never have typed. The pattern that
/// pulled them in is the one thing the refusal itself cannot show.
#[derive(Debug)]
#[non_exhaustive]
pub struct Removal {
    /// One entry per glob target, in the order the targets were given. Empty when the caller
    /// named no pattern.
    pub expansions: Vec<Expansion>,
    /// The plan, or why there is none.
    pub outcome: Result<Plan, RemovalFailure>,
    /// Why each removed package is removed. `None` unless [`RemovalOptions::explain`] asked
    /// for it, or when there is no plan to explain.
    pub explanation: Option<PlanExplanation>,
}

/// Plans removing `targets`, exactly as `piko plan -R` does.
///
/// A target carrying `*`, `?` or `[` is a glob pattern. It expands against installed package
/// names, and against the `%GROUPS%` groups installed packages carry. The expansion is a
/// rewrite of the target list and nothing more. So a pattern plans exactly what naming what
/// it selects would have planned. The returned expansions say what each pattern chose. That
/// serves a caller wanting to show the cause of a plan it is about to print.
///
/// A target names an installed package, or a `%GROUPS%` group. A group expands to every
/// installed member, since `pacman -R <group>` "will remove every package in that group". A
/// member also named on its own costs nothing. The plan is read back from the solution, not
/// from the request's list.
///
/// # Errors
///
/// [`ExpansionFailure`], when a glob target could not be expanded. Every other refusal is a
/// [`RemovalFailure`] on [`Removal::outcome`], reported beside the expansions that led to it.
pub fn plan_removal(
    local: &LocalDatabase,
    universe: &Universe<'_>,
    targets: &[String],
    options: RemovalOptions,
    limits: &Limits,
) -> Result<Removal, ExpansionFailure> {
    // A glob target is rewritten into the installed names it selects before anything is
    // planned. So the loop below sees only names the user could have typed. This is the one
    // failure that leaves no plan to report against, which is why it is the outer error.
    let (targets, expansions) = expand_installed_targets(universe, targets, limits)?;

    // `-R` refuses when something still depends on the target. `-Rc` cascades instead, using
    // exactly the relax-and-retry loop conflict resolution already uses.
    let mut request = Request::new().recursive(options.recursive).allow_removals(options.cascade);

    for target in &targets {
        // A package first, a `%GROUPS%` group second. That is `remove_target`'s order in
        // `src/pacman/remove.c`. `resolve_targets` applies the same preference on the
        // install side. So a name that is both means the package in either direction.
        match local.get_str(target).and_then(|_| universe.installed_named(target)) {
            Some(installed) => request = request.remove(installed.id()),
            None => {
                let members = universe.installed_group_members(target);
                if members.is_empty() {
                    return Ok(Removal {
                        expansions,
                        outcome: Err(RemovalFailure::NotInstalled(target.clone())),
                        explanation: None,
                    });
                }
                for member in members {
                    request = request.remove(member);
                }
            }
        }
    }

    let mut explanation = None;
    let outcome = match solve_with_removals(universe, &request, limits) {
        Ok(Ok(planned)) => {
            if options.explain {
                // The empty report is the whole answer here. A removal plan selects no
                // repository candidate, so no provider question was ever reached.
                explanation =
                    Some(explain_plan(universe, &planned, &request, &AmbiguityReport::default()));
            }
            // `NoCache`, not any caller-supplied cache directories: a removal plan selects no
            // repository candidate at all (verified by
            // `a_removal_plan_is_the_same_with_and_without_repositories`). So the oracle is
            // never consulted, and its download size is zero either way.
            Ok(Plan::assemble(
                universe,
                &planned,
                request.targets(),
                limits,
                &crate::solve::NoCache,
            ))
        }
        Ok(Err(encoded)) => {
            Err(RemovalFailure::WouldBreakSystem(Box::new(encoded.diagnose(universe, limits))))
        }
        Err(error) => Err(RemovalFailure::Planner(Box::new(error))),
    };
    Ok(Removal { expansions, outcome, explanation })
}

/// Why a `--nodeps` removal could not name its entries.
#[derive(Debug)]
#[non_exhaustive]
pub enum NamedRemovalFailure {
    /// A target names no installed package.
    NotInstalled(String),
}

/// The entries a `--nodeps` removal takes away, with what the glob targets selected.
///
/// The expansions sit beside the outcome, as on [`Removal`]: a caller needs them on both
/// branches.
#[derive(Debug)]
#[non_exhaustive]
pub struct NamedRemoval {
    /// One entry per glob target, in the order the targets were given.
    pub expansions: Vec<Expansion>,
    /// The entries, each one once, in the order the targets first named them, or the first
    /// target that has none.
    pub outcome: Result<Vec<EntryName>, NamedRemovalFailure>,
}

/// Names the installed entries `targets` designate, and checks nothing else.
///
/// This is `piko remove --nodeps`, pacman's `-Rdd`: exactly the packages named, in the order
/// named, with no dependency checked. A package that two targets name is one entry. It can leave the system with unsatisfied dependencies,
/// which is the stated intent of the flag.
///
/// A glob target expands against installed package names only
/// (`expand_installed_names`). A target resolves through [`LocalDatabase::get_str`] and
/// nothing else, so no group name is accepted. A pattern must not become the one spelling that
/// does.
///
/// # Errors
///
/// [`ExpansionFailure`], when a glob target could not be expanded. A target that names no
/// entry is a [`NamedRemovalFailure`] on [`NamedRemoval::outcome`].
pub fn named_removal(
    local: &LocalDatabase,
    targets: &[String],
    limits: &Limits,
) -> Result<NamedRemoval, ExpansionFailure> {
    let (names, expansions) = expand_installed_names(local, targets, limits)?;
    // A name given twice, or selected by two patterns, is one entry. `alpm_remove_pkg`
    // (`remove.c:68`) skips a duplicate target the same way. An entry listed twice is a second
    // removal of a directory the first one already took away.
    let mut seen: HashSet<&str> = HashSet::new();
    let outcome = names
        .iter()
        .filter(|name| seen.insert(name.as_str()))
        .map(|name| {
            local
                .get_str(name)
                .map(|package| package.entry().clone())
                .ok_or_else(|| NamedRemovalFailure::NotInstalled(name.clone()))
        })
        .collect();
    Ok(NamedRemoval { expansions, outcome })
}

/// The package names `plan_removal`'s removal steps refer to, in plan order.
///
/// This is `alpm_trans_get_remove`, the *prepared* removal list rather than the names the user
/// typed. pacman defines a `HoldPkg`-style guard over that same list. That is what makes such
/// a guard fire on a `-Rc` cascade reaching a held package it never named.
///
/// A step the universe cannot resolve is skipped rather than reported. This list is meant to
/// feed a guard. A caller walking the same steps again immediately afterwards gets a real
/// error for that case. Failing twice for one cause would only bury the message that explains
/// it.
#[must_use]
pub fn removal_names(universe: &Universe<'_>, plan: &Plan) -> Vec<String> {
    plan.steps()
        .iter()
        .filter_map(|step| match step {
            Step::Remove { package } => Some(universe.get(*package)?.name().to_string()),
            _ => None,
        })
        .collect()
}
#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;
    use crate::config::DbUsage;
    use crate::fixture::{BuiltScenario, PackageSpec, Scenario};
    use crate::solve::UniverseOptions;

    /// The names a plain `-R` of `targets` takes away from `scenario`, sorted.
    fn removed(scenario: &BuiltScenario, targets: &[&str]) -> Result<Vec<String>, RemovalFailure> {
        removed_with(scenario, targets, RemovalOptions::default())
    }

    /// The names a removal of `targets` takes away from `scenario`, sorted.
    fn removed_with(
        scenario: &BuiltScenario,
        targets: &[&str],
        options: RemovalOptions,
    ) -> Result<Vec<String>, RemovalFailure> {
        let universe = Universe::build(
            scenario.local(),
            scenario.repos().iter().map(|db| (DbUsage::ALL, db)),
            UniverseOptions::new(),
        )
        .unwrap();
        let owned: Vec<String> = targets.iter().map(|target| (*target).to_owned()).collect();
        let plan = plan_removal(scenario.local(), &universe, &owned, options, &Limits::default())
            .unwrap()
            .outcome?;

        let mut names = removal_names(&universe, &plan);
        names.sort();
        Ok(names)
    }

    /// The names a `-Rs` of `targets` takes away from `scenario`, in plan order.
    fn removed_in_plan_order(scenario: &BuiltScenario, targets: &[&str]) -> Vec<String> {
        let universe = Universe::build(
            scenario.local(),
            scenario.repos().iter().map(|db| (DbUsage::ALL, db)),
            UniverseOptions::new(),
        )
        .unwrap();
        let owned: Vec<String> = targets.iter().map(|target| (*target).to_owned()).collect();
        let plan = plan_removal(
            scenario.local(),
            &universe,
            &owned,
            RemovalOptions { recursive: true, ..RemovalOptions::default() },
            &Limits::default(),
        )
        .unwrap()
        .outcome
        .unwrap();

        removal_names(&universe, &plan)
    }

    /// Two installed packages that conflict are not what the removal is about: it takes the named
    /// package only, and a cascade takes neither of the two.
    #[test]
    fn a_removal_leaves_two_installed_packages_that_conflict_alone() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("aa", "1.0.0-1").conflicts(["bb"]))
            .installed(PackageSpec::new("bb", "1.0.0-1"))
            .installed(PackageSpec::new("old", "1.0.0-1"))
            .build();
        for cascade in [false, true] {
            let options = RemovalOptions { cascade, ..RemovalOptions::default() };
            assert_eq!(removed_with(&scenario, &["old"], options).unwrap(), ["old"], "{cascade}");
        }
    }

    /// A dependent is taken away before the packages it depends on. Its `pre_remove` scriptlet
    /// then still finds their files. This is `_alpm_sortbydeps(handle, rem_orig, NULL, 1)`
    /// (`trans.c:157`).
    ///
    /// The chain is named so that the correct order and the order of the package names differ.
    /// A plan sorted by name reads `app`, `base`, `mid`.
    #[test]
    fn a_dependent_is_removed_before_its_dependencies() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("app", "1.0.0-1").depends(["mid"]))
            .installed(
                PackageSpec::new("mid", "1.0.0-1")
                    .depends(["base"])
                    .reason(alpm_types::PackageInstallReason::Depend),
            )
            .installed(
                PackageSpec::new("base", "1.0.0-1")
                    .reason(alpm_types::PackageInstallReason::Depend),
            )
            .build();

        assert_eq!(removed_in_plan_order(&scenario, &["app"]), ["app", "mid", "base"]);
    }

    /// `pacman(8)` says this of `-R`: "Groups can also be specified to be removed, in which
    /// case every package in that group will be removed".
    #[test]
    fn a_group_target_removes_every_installed_member() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("editor", "1.0.0-1").groups(["tools"]))
            .installed(PackageSpec::new("linker", "1.0.0-1").groups(["tools"]))
            .installed(PackageSpec::new("unrelated", "1.0.0-1"))
            .build();

        assert_eq!(removed(&scenario, &["tools"]).unwrap(), ["editor", "linker"]);
    }

    /// `remove_target` looks the name up as a package before it looks it up as a group. So a
    /// system carrying both takes away the package alone.
    #[test]
    fn a_package_wins_over_a_group_of_the_same_name() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("tools", "1.0.0-1"))
            .installed(PackageSpec::new("member", "1.0.0-1").groups(["tools"]))
            .build();

        assert_eq!(removed(&scenario, &["tools"]).unwrap(), ["tools"]);
    }

    /// A removal reads the *local* database's groups. A group only a repository defines is
    /// something to install and nothing to remove.
    #[test]
    fn a_group_no_installed_package_belongs_to_is_not_a_target() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("unrelated", "1.0.0-1"))
            .repo("core", [PackageSpec::new("member", "1.0.0-1").groups(["tools"])])
            .build();

        let failure = removed(&scenario, &["tools"]).unwrap_err();
        assert!(matches!(failure, RemovalFailure::NotInstalled(name) if name == "tools"));
    }

    /// `_alpm_remove_pkg` skips a duplicate target rather than refusing it. piko needs no
    /// check of its own. The plan is read back from the solution. So naming a package twice,
    /// as itself and through its group, describes the same removal.
    #[test]
    fn naming_a_group_and_one_of_its_members_removes_each_package_once() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("editor", "1.0.0-1").groups(["tools"]))
            .installed(PackageSpec::new("linker", "1.0.0-1").groups(["tools"]))
            .build();

        assert_eq!(removed(&scenario, &["tools", "editor"]).unwrap(), ["editor", "linker"]);
    }

    fn named(scenario: &BuiltScenario, targets: &[&str]) -> NamedRemoval {
        let owned: Vec<String> = targets.iter().map(|target| (*target).to_owned()).collect();
        named_removal(scenario.local(), &owned, &Limits::default()).unwrap()
    }

    /// `--nodeps` names exactly the targets, in the order given, and checks no dependency.
    #[test]
    fn nodeps_names_the_targets_in_order_and_checks_nothing() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("app", "1.0.0-1").depends(["lib"]))
            .installed(PackageSpec::new("lib", "2.0.0-1"))
            .build();

        let entries = named(&scenario, &["lib", "app"]).outcome.unwrap();
        let spelled: Vec<&str> = entries.iter().map(EntryName::as_str).collect();
        assert_eq!(spelled, ["lib-2.0.0-1", "app-1.0.0-1"], "`app` still needs `lib`");
    }

    /// A name given twice, and a name that a pattern also selects, is one entry. A second
    /// entry is a second removal of the same directory, which stops the transaction part-way.
    #[test]
    fn nodeps_names_an_entry_once_however_many_targets_name_it() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("lib-a", "1.0.0-1"))
            .installed(PackageSpec::new("lib-b", "1.0.0-1"))
            .build();

        for targets in [&["lib-b", "lib-a", "lib-b"][..], &["lib-b", "lib-*", "l*"][..]] {
            let removal = named(&scenario, targets);
            let entries = removal.outcome.unwrap();
            let spelled: Vec<&str> = entries.iter().map(EntryName::as_str).collect();
            assert_eq!(spelled, ["lib-b-1.0.0-1", "lib-a-1.0.0-1"], "{targets:?}");
        }
    }

    /// A pattern expands against installed names, and says what it selected.
    #[test]
    fn nodeps_expands_a_pattern_against_installed_names() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("lib-a", "1.0.0-1"))
            .installed(PackageSpec::new("lib-b", "1.0.0-1"))
            .installed(PackageSpec::new("app", "1.0.0-1"))
            .build();

        let removal = named(&scenario, &["lib-*"]);
        let mut entries: Vec<String> =
            removal.outcome.unwrap().iter().map(|entry| entry.as_str().to_owned()).collect();
        entries.sort();
        assert_eq!(entries, ["lib-a-1.0.0-1", "lib-b-1.0.0-1"]);
        assert_eq!(removal.expansions.len(), 1);
    }

    /// `--nodeps` has never accepted a group name, so a group is not installed.
    #[test]
    fn nodeps_accepts_no_group_and_no_missing_name() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("editor", "1.0.0-1").groups(["tools"]))
            .build();

        for target in ["tools", "absent"] {
            let outcome = named(&scenario, &[target]).outcome;
            assert!(
                matches!(&outcome, Err(NamedRemovalFailure::NotInstalled(name)) if name == target),
                "{target}: got {outcome:?}"
            );
        }
    }
}
