//! What each step of a plan does, as a frontend shows it before the user confirms.
//!
//! [`Plan::steps`] names packages by [`SolvableId`], which only the universe that built the
//! plan can read. A frontend in another process, a service's client, has no universe. This
//! module reads each step once, with its versions, its sizes and its cause, so every frontend
//! shows the same values.

use crate::solve::plan::pending_download;
use crate::solve::{
    Cause, Change, Origin, PackageCache, Plan, PlanExplanation, RemovalCause, SolvableId, Step,
    Universe,
};

/// What one step does to the system.
///
/// A closed set: a new kind of step changes what every frontend shows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StepKind {
    /// A package that is not installed is installed.
    Install,
    /// An installed package is replaced by a newer version.
    Upgrade,
    /// An installed package is replaced by an older version.
    Downgrade,
    /// An installed package is installed again, at the same version.
    Reinstall,
    /// An installed package is removed.
    Remove,
}

/// One step of a plan, read for a frontend.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct StepDetail {
    /// The package the step is about, as [`Step::subject`] names it. Only a frontend that holds
    /// the universe can read it, for what [`PlanExplanation`] says beside the cause.
    pub package: SolvableId,
    /// What the step does.
    pub kind: StepKind,
    /// The package name.
    pub name: String,
    /// The version the step installs, or the version a removal takes away.
    pub version: String,
    /// The installed version a change replaces. `None` for an install and a removal.
    pub from: Option<String>,
    /// The repository the package comes from. `None` for a package file, and for a removal.
    pub repository: Option<String>,
    /// The bytes still to download for this step: 0 when the package is already in the cache,
    /// for a package file, and for a removal.
    pub download: u64,
    /// The space the package takes once installed: the incoming version's, or the space a
    /// removal frees.
    pub installed_size: u64,
    /// The space the version a change replaces took. 0 for an install and a removal.
    pub replaced_size: u64,
    /// Why the step is in the plan. `None` when the plan was not explained.
    pub cause: Option<Cause>,
    /// The name of the package [`StepDetail::cause`] names: the package that requires this
    /// one, the package it replaces, the package that replaces it, the package it conflicts
    /// with, or the removed package it needs. `None` for a cause that names no package.
    pub cause_package: Option<String>,
}

/// Each step of `plan`, in [`Plan::steps`] order.
///
/// `explanation` is what [`crate::solve::explain_plan`] said about the plan, when the caller
/// asked for it. `cache` answers what is already downloaded, as it did for
/// [`Plan::assemble`], so the download sizes add up to [`Plan::download_size`].
#[must_use]
pub fn describe_steps(
    universe: &Universe<'_>,
    plan: &Plan,
    explanation: Option<&PlanExplanation>,
    cache: &dyn PackageCache,
) -> Vec<StepDetail> {
    plan.steps()
        .iter()
        .filter_map(|step| {
            let subject = universe.get(step.subject())?;
            let (kind, from) = match step {
                Step::Install { .. } => (StepKind::Install, None),
                Step::Remove { .. } => (StepKind::Remove, None),
                Step::Change { from, kind, .. } => {
                    let kind = match kind {
                        Change::Upgrade => StepKind::Upgrade,
                        Change::Downgrade => StepKind::Downgrade,
                        Change::Reinstall => StepKind::Reinstall,
                    };
                    (kind, universe.get(*from))
                }
            };
            let download =
                if kind == StepKind::Remove { 0 } else { pending_download(&subject, cache) };
            let cause = explanation.and_then(|explanation| explanation.cause(step.subject()));
            Some(StepDetail {
                package: step.subject(),
                kind,
                name: subject.name().to_string(),
                version: subject.version().to_string(),
                from: from.as_ref().map(|from| from.version().to_string()),
                repository: match subject.origin() {
                    Origin::Repository(index) => {
                        universe.repository_name(index).map(ToString::to_string)
                    }
                    Origin::Installed | Origin::File(_) => None,
                },
                download,
                installed_size: subject.installed_size(),
                replaced_size: from.as_ref().map_or(0, |from| from.installed_size()),
                cause,
                cause_package: cause
                    .and_then(named_package)
                    .and_then(|id| universe.get(id))
                    .map(|package| package.name().to_string()),
            })
        })
        .collect()
}

/// The package `cause` names, if it names one.
fn named_package(cause: Cause) -> Option<SolvableId> {
    match cause {
        Cause::Required { dependent, .. } => Some(dependent),
        Cause::Replaces { replaced } => Some(replaced),
        Cause::Removed { cause: RemovalCause::Replaced { replacement } } => Some(replacement),
        Cause::Removed { cause: RemovalCause::Conflicts { with } } => Some(with),
        Cause::Removed { cause: RemovalCause::Cascaded { needed } } => Some(needed),
        _ => None,
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;
    use crate::Limits;
    use crate::config::DbUsage;
    use crate::fixture::{PackageSpec, Scenario};
    use crate::solve::{
        NoCache, Request, UniverseOptions, ambiguities, explain_plan, resolve_target,
        solve_with_removals,
    };

    #[test]
    fn each_step_has_its_versions_its_sizes_and_the_package_its_cause_names() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("lib", "1.0.0-1").installed_size(100))
            .repo(
                "core",
                [
                    PackageSpec::new("app", "1.0.0-1")
                        .depends(["lib>=2.0"])
                        .installed_size(500)
                        .compressed_size(50),
                    PackageSpec::new("lib", "2.0.0-1").installed_size(300).compressed_size(30),
                ],
            )
            .build();
        let universe = crate::solve::Universe::build(
            scenario.local(),
            scenario.repos().iter().map(|db| (DbUsage::ALL, db)),
            UniverseOptions::new(),
        )
        .unwrap();
        let limits = Limits::default();
        let app = resolve_target(&universe, &"app".parse().unwrap()).unwrap();
        let request = Request::new().target(app);
        let planned = solve_with_removals(&universe, &request, &limits).unwrap().unwrap();
        let plan = Plan::assemble(&universe, &planned, request.targets(), &limits, &NoCache);
        let asked = ambiguities(&universe, &planned.encoded, &planned.selected, &limits);
        let explanation = explain_plan(&universe, &planned, &request, &asked);

        let steps = describe_steps(&universe, &plan, Some(&explanation), &NoCache);

        let lib = steps.iter().find(|step| step.name == "lib").unwrap();
        assert_eq!(lib.kind, StepKind::Upgrade);
        assert_eq!((lib.from.as_deref(), lib.version.as_str()), (Some("1.0.0-1"), "2.0.0-1"));
        assert_eq!(lib.repository.as_deref(), Some("core"));
        assert_eq!((lib.download, lib.installed_size, lib.replaced_size), (30, 300, 100));
        assert!(matches!(lib.cause, Some(Cause::Required { .. })));
        assert_eq!(lib.cause_package.as_deref(), Some("app"));
        let app = steps.iter().find(|step| step.name == "app").unwrap();
        assert_eq!((app.kind, app.from.as_deref()), (StepKind::Install, None));
        assert_eq!((app.cause, app.cause_package.as_deref()), (Some(Cause::Requested), None));
        let subjects: Vec<_> = steps.iter().map(|step| step.package).collect();
        assert_eq!(subjects, plan.steps().iter().map(Step::subject).collect::<Vec<_>>());
        let downloads: u64 = steps.iter().map(|step| step.download).sum();
        assert_eq!(downloads, plan.download_size());

        let unexplained = describe_steps(&universe, &plan, None, &NoCache);
        assert!(unexplained.iter().all(|step| step.cause.is_none()));
    }
}
