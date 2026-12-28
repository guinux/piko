//! Turns a solved [`piko_db::solve::Plan`] into a transaction: commit-engine steps, where
//! each incoming package can be downloaded from, and under what signature policy.
//!
//! `piko install foo` is `piko plan foo` turned into a transaction. This module is that
//! translation. It lives here rather than in a frontend. So any caller building a transaction
//! on top of `piko-db`'s solver gets it once, checked. Nobody re-derives
//! `_alpm_sync_prepare`'s install-reason rule or the repository/`SigLevel` lookup by hand.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
};

use alpm_types::{Architecture, PackageFileName, PackageInstallReason};
use piko_db::EntryName;
use piko_db::compression;
use piko_db::config::RepositoryConfig;
use piko_db::repo::RepoName;
use piko_db::solve::{Origin, Plan, SolvableId, Step as SolveStep, Universe};
use piko_sig::Policy;

use crate::ahead::{self, Candidate};
use crate::parallel;
use crate::source::{CacheDirSource, DownloadTarget, DownloadingSource, PackageSource, PlanSource};
use crate::transaction::{Expected, Published, Rules, Validation, Verification};
use crate::{Error, Result, Step};

/// How each incoming package's install reason is decided.
///
/// libalpm settles this in three stages, and the last one wins. A pulled-in package is
/// `Depend` (`sync.c:492`). An upgrade copies the reason the installed copy had
/// (`add.c:476`). An `ALPM_TRANS_FLAG_ALLDEPS` or `ALLEXPLICIT` flag then overwrites whatever
/// the first two produced (`add.c:499`).
///
/// That third stage runs per package in `trans->add`, which holds the resolved dependencies
/// as well as the named targets. So a flag covers the whole transaction, not the command
/// line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReasonPolicy {
    /// No flag. A named target is `Explicit`, an upgrade keeps the reason it had, and a fresh
    /// dependency is `Depend`.
    #[default]
    AsResolved,
    /// `--asdeps`: record every incoming package as a dependency.
    AllDeps,
    /// `--asexplicit`: record every incoming package as explicitly installed.
    AllExplicit,
}

/// What `pacman.conf` and the command line say about where each incoming package comes from,
/// and what its signature is checked against.
///
/// [`TransactionPlan::new`] reads it to decide, for every package the plan installs, where it
/// is downloaded from and which signature policy it is held to, and opens the keyring when a
/// policy asks for one.
#[derive(Clone, Copy, Debug)]
pub struct PackageOrigins<'a> {
    /// Every configured repository, with its `Server`, `CacheServer` and `SigLevel`.
    pub repos: &'a [RepositoryConfig],
    /// `[options]`' `SigLevel`, which a repository with no `SigLevel` of its own inherits.
    pub sig_level: piko_db::config::SigLevel,
    /// The package files named on the command line, each with the `LocalFileSigLevel` or
    /// `RemoteFileSigLevel` policy its spelling selected.
    pub files: &'a [crate::file_target::FileTarget],
    /// `GPGDir`: the GnuPG keyring signatures are checked against, pacman's
    /// `/etc/pacman.d/gnupg`. Opened only when a policy asks for a check.
    pub gpg_dir: &'a Path,
    /// `Architecture`: what a repository package must be built for. Empty admits every
    /// architecture, as libalpm does. See [`check_architecture`].
    pub architectures: &'a [Architecture],
}

/// A solved plan, turned into what a transaction needs: its steps, what the plan says each
/// incoming package is, and how each one is fetched and checked.
///
/// [`crate::Transaction::from_plan`] takes it. The parts are built together, from one plan and
/// one [`PackageOrigins`], so a transaction cannot get the steps without the rest. `verify`
/// compares:
///
/// - every archive's `.PKGINFO` with the fields the plan was solved from, as
///   `check_pkg_matches_db` does (`sync.c:1113`);
/// - every repository package with its database's `%SHA256SUM%` and `%PGPSIG%`, as
///   `_alpm_pkg_validate_internal` does (`be_package.c:279`);
/// - every package's signature under the policy of the repository it comes from, or of the
///   `LocalFileSigLevel`/`RemoteFileSigLevel` a named file was given.
///
/// The plan also holds the keyring those signatures are checked against, opened only when a
/// policy asks for one. So [`crate::Transaction::from_plan`] takes nothing else: no signature
/// check can be left off, or changed, apart from the configuration the plan was built from.
/// `SigLevel = Never` is how a transaction checks no signature, as with pacman.
///
/// A transaction built from bare steps with [`crate::Transaction::new`] gets none of these. It
/// gets the name and version check, and the `.sig` beside each file under one policy.
#[derive(Debug)]
pub struct TransactionPlan {
    steps: Vec<Step>,
    expectations: HashMap<String, Expected>,
    published: HashMap<String, Published>,
    downloads: HashMap<String, DownloadTarget>,
    policies: HashMap<String, Policy>,
    named: HashMap<String, PathBuf>,
    verification: Verification,
    undoes: Option<Undoing>,
    /// See [`reasons_read`].
    reasons_read: HashMap<String, PackageInstallReason>,
    /// The installed and named packages that no repository holds. `None` when the plan was solved
    /// over no repository.
    foreign: Option<BTreeSet<String>>,
    /// Whether it updates the whole system.
    updates_system: bool,
}

/// What an undo was planned on.
#[derive(Clone, Debug)]
pub(crate) struct Undoing {
    /// The id of the transaction it undoes.
    pub(crate) id: String,
    /// Every package that was installed, by name.
    pub(crate) installed: HashMap<alpm_types::Name, EntryName>,
}

/// A [`TransactionPlan`] taken apart, for [`crate::Transaction::from_plan`].
pub(crate) struct Parts {
    pub(crate) steps: Vec<Step>,
    pub(crate) expectations: HashMap<String, Expected>,
    pub(crate) published: HashMap<String, Published>,
    pub(crate) policies: HashMap<String, Policy>,
    pub(crate) verification: Verification,
    pub(crate) undoes: Option<Undoing>,
    pub(crate) reasons_read: HashMap<String, PackageInstallReason>,
    pub(crate) foreign: Option<BTreeSet<String>>,
    pub(crate) updates_system: bool,
}

impl TransactionPlan {
    /// Turns `built` into commit-engine steps, and records what each incoming package must be,
    /// where it is downloaded from, and which signature policy it is held to.
    ///
    /// `targets` are the candidates the user named, which `reasons` records as explicit. See
    /// [`ReasonPolicy`]. `origins` supplies the repositories and the named files.
    ///
    /// # Errors
    ///
    /// [`Error::PlanInconsistent`], [`Error::NoRepositoryCandidate`],
    /// or [`Error::RepositoryPackageUnreadable`] if `built` and
    /// `universe` disagree about what a step names. This should not happen, since `built` was
    /// assembled from `universe`. It is checked rather than assumed.
    /// [`Error::RepositoryPackageUnreadable`] also if a candidate's `desc` or `%DEPENDS%` cannot
    /// be read. [`Error::UnsupportedPackageCompression`] as [`check_compression`].
    /// [`Error::WrongArchitecture`] as [`check_architecture`]. [`Error::UnconfiguredSource`] if
    /// a package comes from a repository `origins` does not configure, or is a named file
    /// `origins` does not list. [`Error::KeyringUnusable`] if
    /// a policy asks for a signature check and the keyring at `origins.gpg_dir` cannot be
    /// opened.
    ///
    /// # The keyring
    ///
    /// It is opened when *any* package's policy, or the global one, asks for checking. It is
    /// never decided by the global policy alone. A global `SigLevel = Never` with one repository
    /// overriding to `PackageRequired` must still verify that repository's packages. A plan
    /// that asks for nothing anywhere opens no keyring at all, so a system without one still
    /// works. But the moment anything *does* ask, an unusable keyring is an error rather than a
    /// silent pass. Failing open here would make every package install unverified the day the
    /// keyring broke.
    pub fn new(
        universe: &Universe<'_>,
        built: &Plan,
        targets: &[SolvableId],
        reasons: ReasonPolicy,
        origins: PackageOrigins<'_>,
    ) -> Result<Self> {
        check_compression(universe, built)?;
        check_architecture(universe, built, origins.architectures)?;
        let Sources { downloads, policies, named } = sources(universe, built, origins)?;
        let steps = install_steps(universe, built, targets, reasons)?;
        let expectations = expectations(universe, built)?;
        let published = published(universe, built)?;
        let verification = verification(origins, &policies)?;
        Ok(Self {
            steps,
            expectations,
            published,
            downloads,
            policies,
            named,
            verification,
            undoes: None,
            reasons_read: reasons_read(universe, built, targets, reasons),
            foreign: foreign(universe),
            updates_system: false,
        })
    }

    /// A transaction that removes `entries` and installs nothing.
    ///
    /// A removal reads no archive, so it needs nothing from a plan but the entries. `no_save`
    /// is pacman's `--nosave`, for every entry.
    #[must_use]
    pub fn removal(entries: impl IntoIterator<Item = EntryName>, no_save: bool) -> Self {
        Self {
            steps: entries.into_iter().map(|entry| Step::Remove { entry, no_save }).collect(),
            expectations: HashMap::new(),
            published: HashMap::new(),
            downloads: HashMap::new(),
            policies: HashMap::new(),
            named: HashMap::new(),
            verification: Verification::Disabled,
            undoes: None,
            reasons_read: HashMap::new(),
            foreign: None,
            updates_system: false,
        }
    }

    /// A transaction that removes what `plan` removes, and installs nothing.
    ///
    /// `plan` is a removal plan, as [`piko_db::solve::plan_removal`] returns it, solved over
    /// `universe`. Each step becomes the entry of the package it removes, in plan order.
    /// `no_save` is pacman's `--nosave`, for every entry.
    ///
    /// # Errors
    ///
    /// [`Error::NotARemoval`] if a step installs or changes a package.
    /// [`Error::PlanInconsistent`] if a step names a package `universe` does not know.
    pub fn from_removal(universe: &Universe<'_>, plan: &Plan, no_save: bool) -> Result<Self> {
        let mut entries = Vec::with_capacity(plan.steps().len());
        for step in plan.steps() {
            let piko_db::solve::Step::Remove { package } = step else {
                return Err(Error::NotARemoval);
            };
            let Some(solvable) = universe.get(*package) else {
                return Err(Error::PlanInconsistent { id: *package });
            };
            entries.push(solvable.entry().clone());
        }
        Ok(Self::removal(entries, no_save))
    }

    /// This removal as one that swept the dependencies nothing needs any more, which `plan` names. A
    /// package that was marked as explicit since is not one of them, so its transaction refuses.
    pub(crate) fn sweeping(mut self, universe: &Universe<'_>, plan: &Plan) -> Self {
        self.reasons_read = reasons_read(universe, plan, &[], ReasonPolicy::AsResolved);
        self
    }

    /// This plan as the undo that `undoes` describes: with the install reason of each package
    /// `reasons` names, and with every package file read from the source, never from a private
    /// copy of it. Its transaction is recorded as an undo, and refuses installed packages other
    /// than the ones in `undoes`.
    ///
    /// A private copy guards a file anyone could write. The cache directories pass the trust check
    /// of [`CacheDirSource`], and an undo can install hundreds of packages.
    pub(crate) fn undoing(
        mut self,
        undoes: Undoing,
        reasons: &HashMap<String, PackageInstallReason>,
    ) -> Self {
        self.undoes = Some(undoes);
        self.named.clear();
        for step in &mut self.steps {
            if let Step::Install { package, reason } = step
                && let Some(recorded) = reasons.get(package.name().as_ref())
            {
                *reason = *recorded;
            }
        }
        self
    }

    /// The steps, in the order the transaction runs them.
    #[must_use]
    pub fn steps(&self) -> &[Step] {
        &self.steps
    }

    /// The package source this plan's transaction reads from.
    ///
    /// The named files go in front of the cache: the plan chose them, so the source must serve
    /// them. Each is served from a private `0700` copy, staged under the directory downloads go
    /// to, so the bytes the signature check reads are the bytes extraction writes. A repository
    /// package is found in `cache_dirs`, searched in order, or downloaded into the first usable
    /// one from the servers this plan recorded, `concurrency` at a time.
    ///
    /// `check_space` is `pacman.conf`'s `CheckSpace` on the download side: see
    /// [`DownloadingSource::check_space`]. Every download is confined and bounded by
    /// `downloads`. `progress` is called for every download event, and `cancel` stops the
    /// downloads.
    ///
    /// The source must outlive the commit. The staged copies are removed when it is dropped.
    ///
    /// # Errors
    ///
    /// As [`DownloadingSource::new`], and [`Error::Io`] if the staging directory cannot be
    /// created.
    pub fn source(
        &self,
        cache_dirs: impl IntoIterator<Item = PathBuf>,
        cancel: piko_net::Cancel,
        concurrency: piko_net::Concurrency,
        check_space: bool,
        downloads: piko_net::DownloadSettings,
        progress: impl Fn(piko_net::Event) + Send + Sync + 'static,
    ) -> Result<PlanSource> {
        let downloading = DownloadingSource::new(
            cache_dirs,
            self.downloads.clone(),
            cancel,
            concurrency,
            downloads,
            progress,
        )?
        .check_space(check_space);
        PlanSource::new(self.named.clone(), downloading)
    }

    /// The signature check this plan was built with.
    pub(crate) const fn verification(&self) -> &Verification {
        &self.verification
    }

    /// What each incoming repository package's database publishes, keyed by cache file name.
    pub(crate) const fn published(&self) -> &HashMap<String, Published> {
        &self.published
    }

    /// The signature policy each incoming package is held to, keyed by cache file name.
    pub(crate) const fn policies(&self) -> &HashMap<String, Policy> {
        &self.policies
    }

    /// The parts, for [`crate::Transaction::from_plan`].
    pub(crate) fn into_parts(self) -> Parts {
        Parts {
            steps: self.steps,
            expectations: self.expectations,
            published: self.published,
            policies: self.policies,
            verification: self.verification,
            undoes: self.undoes,
            reasons_read: self.reasons_read,
            foreign: self.foreign,
            updates_system: self.updates_system,
        }
    }

    /// Records that the plan updates the whole system, so that a refusal does not advise it.
    pub(crate) const fn updating_system(mut self, updates: bool) -> Self {
        self.updates_system = updates;
        self
    }
}

/// The installed packages and the named files of `universe` that none of its repositories holds, by
/// name. `None` when it has no repository, because then every package would be one.
///
/// A package that `IgnorePkg` or `IgnoreGroup` keeps out of the plan is still in its repository.
fn foreign(universe: &Universe<'_>) -> Option<BTreeSet<String>> {
    let ignored: HashSet<&str> =
        universe.ignored().iter().map(|candidate| candidate.package().name().as_ref()).collect();
    let mut any = false;
    let mut in_repository = |name: &str| {
        let selectable = || {
            universe.candidates_named(name).iter().any(|id| {
                universe.get(*id).is_some_and(|solvable| solvable.as_repository().is_some())
            })
        };
        let held = ignored.contains(name) || selectable();
        any |= held;
        held
    };
    let files = universe.file_candidates();
    let files = files.iter().filter_map(|id| universe.get(*id)).map(|file| file.name().to_string());
    let foreign = universe
        .installed_names()
        .map(str::to_owned)
        .chain(files)
        .filter(|name| !in_repository(name))
        .collect();
    any.then_some(foreign)
}

/// Turns a solved plan into commit-engine steps, resolving each incoming candidate's cache
/// file name from its repository `desc`.
///
/// # Errors
///
/// As [`TransactionPlan::new`].
fn install_steps(
    universe: &Universe<'_>,
    built: &Plan,
    targets: &[SolvableId],
    reasons: ReasonPolicy,
) -> Result<Vec<Step>> {
    let mut steps = Vec::with_capacity(built.steps().len());
    for step in built.steps() {
        match step {
            SolveStep::Remove { package } => {
                steps.push(Step::Remove {
                    entry: entry_name_of(universe, *package)?,
                    no_save: false,
                });
            }
            SolveStep::Install { candidate, reason } => {
                let reason = match reasons {
                    ReasonPolicy::AllDeps => PackageInstallReason::Depend,
                    ReasonPolicy::AllExplicit => PackageInstallReason::Explicit,
                    ReasonPolicy::AsResolved => *reason,
                };
                steps.push(Step::Install { package: file_name_of(universe, *candidate)?, reason });
            }
            SolveStep::Change { from, to, .. } => {
                let previous = universe.get(*from).and_then(|solvable| solvable.install_reason());
                let reason = reason_for(*to, targets, reasons, previous);
                steps.push(Step::Install { package: file_name_of(universe, *to)?, reason });
            }
        }
    }
    Ok(steps)
}

/// The install reason of each installed package whose reason decides what a step does, by name.
///
/// An upgraded package keeps its reason, a package that replaces another takes it over, and a sweep
/// removes only dependencies. A named target is explicit whatever it was, and an override reads no
/// reason at all.
fn reasons_read(
    universe: &Universe<'_>,
    built: &Plan,
    targets: &[SolvableId],
    reasons: ReasonPolicy,
) -> HashMap<String, PackageInstallReason> {
    if reasons != ReasonPolicy::AsResolved {
        return HashMap::new();
    }
    let read = built.steps().iter().filter_map(|step| match step {
        SolveStep::Remove { package } => Some(*package),
        SolveStep::Change { from, to, .. } => (!targets.contains(to)).then_some(*from),
        SolveStep::Install { .. } => None,
    });
    read.filter_map(|id| universe.get(id))
        .filter_map(|package| Some((package.name().to_string(), package.install_reason()?)))
        .collect()
}

/// What the plan says each incoming package is, keyed by the cache file name its step installs.
///
/// [`TransactionPlan`] carries this, and `verify` compares every archive's
/// `.PKGINFO` with it: the installed size and `%DEPENDS%`, `%CONFLICTS%`, `%REPLACES%`,
/// `%PROVIDES%` and `%GROUPS%`, as `check_pkg_matches_db` does (`sync.c:1113`), and a
/// repository package's `%ARCH%`, which libalpm does not compare. A repository
/// candidate's entry comes from its `desc`. A package file named on the command line gets one
/// too, from the `.PKGINFO` the plan read; libalpm checks no such file.
///
/// # Errors
///
/// As [`install_steps`], and [`Error::RepositoryPackageUnreadable`] if a candidate's
/// `%DEPENDS%` cannot be read.
fn expectations(universe: &Universe<'_>, built: &Plan) -> Result<HashMap<String, Expected>> {
    let mut expectations = HashMap::new();
    for step in built.steps() {
        let Some(candidate) = step.incoming() else { continue };
        let file_name = file_name_of(universe, candidate)?;
        let Some(solvable) = universe.get(candidate) else {
            return Err(Error::PlanInconsistent { id: candidate });
        };
        let mut expected =
            Expected::of(&solvable).map_err(|source| Error::RepositoryPackageUnreadable {
                name: solvable.name().to_string(),
                source: std::sync::Arc::new(source),
            })?;
        if let Some(repo_package) = solvable.as_repository() {
            let desc = repo_package.desc().map_err(|source| {
                Error::RepositoryPackageUnreadable { name: solvable.name().to_string(), source }
            })?;
            expected = expected.built_for(desc.architecture().clone());
        }
        if let SolveStep::Change { from, .. } = step {
            expected = expected.replacing(entry_name_of(universe, *from)?);
        }
        expectations.insert(file_name.to_string(), expected);
    }
    Ok(expectations)
}

/// What each incoming repository package's database publishes about its file, keyed by the cache
/// file name its step installs. A package file named on the command line has no entry.
///
/// # Errors
///
/// [`Error::RepositoryPackageUnreadable`] if a candidate's `desc` cannot be read.
fn published(universe: &Universe<'_>, built: &Plan) -> Result<HashMap<String, Published>> {
    let mut published = HashMap::new();
    for step in built.steps() {
        let Some(candidate) = step.incoming() else { continue };
        let Some(solvable) = universe.get(candidate) else {
            return Err(Error::PlanInconsistent { id: candidate });
        };
        let Some(repo_package) = solvable.as_repository() else { continue };
        let desc = repo_package.desc().map_err(|source| Error::RepositoryPackageUnreadable {
            name: solvable.name().to_string(),
            source,
        })?;
        let Origin::Repository(index) = solvable.origin() else { continue };
        let Some(repository) = universe.repository_name(index) else {
            return Err(Error::PlanInconsistent { id: candidate });
        };
        published.insert(
            desc.file_name().to_string(),
            Published::of(&desc).in_repository(repository.clone()),
        );
    }
    Ok(published)
}

/// The reason recorded for an upgrade of an installed package.
///
/// A fresh install takes the reason its `solve::Step::Install` carries, which
/// `piko_db::solve::Plan::assemble` decides, `%REPLACES%` included. `solve::Step::Change`
/// carries no reason of its own. So under [`ReasonPolicy::AsResolved`] an upgrade is
/// `Explicit` when the command line named it, as `_alpm_sync_prepare` rules (`sync.c`), and
/// otherwise keeps whatever reason it already had, rather than falling to `Depend`.
///
/// Either override replaces that answer outright. It reaches every incoming package, and it
/// outranks the reason an upgraded package carried.
fn reason_for(
    candidate: SolvableId,
    targets: &[SolvableId],
    reasons: ReasonPolicy,
    previous: Option<PackageInstallReason>,
) -> PackageInstallReason {
    match reasons {
        ReasonPolicy::AllDeps => PackageInstallReason::Depend,
        ReasonPolicy::AllExplicit => PackageInstallReason::Explicit,
        ReasonPolicy::AsResolved if targets.contains(&candidate) => PackageInstallReason::Explicit,
        ReasonPolicy::AsResolved => previous.unwrap_or(PackageInstallReason::Depend),
    }
}

/// Refuses a plan that installs a repository package whose `%FILENAME%` declares a
/// compression format piko does not decode.
///
/// The archive's own bytes decide how it is decoded (`extract::archive`). This check reads the
/// name the repository publishes instead, so the refusal comes before the download rather than
/// after it. Every refused package is named, not only the first. A package file named on the
/// command line is skipped: [`crate::file_target::load`] already sniffed its bytes, and its
/// name is only the one rendered from its path.
///
/// [`TransactionPlan::new`] runs it. A frontend that previews a plan without building a
/// [`TransactionPlan`] runs it too, so the preview refuses what the install refuses.
///
/// # Errors
///
/// [`Error::UnsupportedPackageCompression`] naming every refused file. As [`TransactionPlan::new`]
/// if `built` and `universe` disagree about what a step names.
pub fn check_compression(universe: &Universe<'_>, built: &Plan) -> Result<()> {
    let mut refused = Vec::new();
    for step in built.steps() {
        let Some(id) = step.incoming() else { continue };
        if universe.get(id).is_some_and(|candidate| candidate.as_file().is_some()) {
            continue;
        }
        let file_name = file_name_of(universe, id)?;
        if let Err(format) = compression::from_extension(file_name.compression()) {
            refused.push((file_name.to_string(), format));
        }
    }
    if refused.is_empty() {
        Ok(())
    } else {
        Err(Error::UnsupportedPackageCompression { packages: refused })
    }
}

/// Refuses a plan that installs a repository package built for an architecture this machine is
/// not configured to run.
///
/// This is `check_arch` (`trans.c:69`), which libalpm runs over the whole add list in
/// `alpm_trans_prepare`, repository packages included. It reads each package's `%ARCH%`. A
/// `Server` URL that names `$arch` does not settle the question: the database is the mirror's
/// claim, and a repository without `$arch` serves whatever it lists. Every refused package is
/// named, not only the first. A package file named on the command line is skipped:
/// [`crate::file_target::check_architecture`] already refused it, before the plan was solved.
///
/// Skipped entirely when `configured` is empty, as libalpm skips it. `any` always passes.
/// Otherwise the match is literal — `x86_64` does not admit `i686`.
///
/// [`TransactionPlan::new`] runs it. A frontend that previews a plan without building a
/// [`TransactionPlan`] runs it too, so the preview refuses what the install refuses.
///
/// # Errors
///
/// [`Error::WrongArchitecture`] naming every refused package. As [`TransactionPlan::new`] if
/// `built` and `universe` disagree about what a step names, or a candidate's `desc` cannot be
/// read.
pub fn check_architecture(
    universe: &Universe<'_>,
    built: &Plan,
    configured: &[Architecture],
) -> Result<()> {
    if configured.is_empty() {
        return Ok(());
    }
    let mut refused = Vec::new();
    for step in built.steps() {
        let Some(id) = step.incoming() else { continue };
        let Some(candidate) = universe.get(id) else {
            return Err(Error::PlanInconsistent { id });
        };
        let Some(repo_package) = candidate.as_repository() else { continue };
        let desc = repo_package.desc().map_err(|source| Error::RepositoryPackageUnreadable {
            name: candidate.name().to_string(),
            source,
        })?;
        let architecture = desc.architecture();
        if !crate::file_target::is_admitted(configured, architecture) {
            refused.push(format!("{} ({architecture})", desc.file_name()));
        }
    }
    if refused.is_empty() {
        return Ok(());
    }
    Err(Error::WrongArchitecture {
        packages: refused,
        configured: configured.iter().map(ToString::to_string).collect(),
    })
}

/// The name a candidate's package file is addressed by.
///
/// For a repository candidate that is `%FILENAME%`, the name it is cached and downloaded
/// under. For a package file named on the command line there is no `desc` to ask. The name is
/// rebuilt from the file's own `.PKGINFO` instead. That is the same rendering
/// [`crate::file_target::load`] produced, so [`crate::source::FileSource`] finds the path
/// again.
fn file_name_of(universe: &Universe<'_>, id: SolvableId) -> Result<PackageFileName> {
    let Some(candidate) = universe.get(id) else {
        return Err(Error::PlanInconsistent { id });
    };
    if let Some(file) = candidate.as_file() {
        return Ok(file.file_name().clone());
    }
    let Some(repo_package) = candidate.as_repository() else {
        // Unreachable: `Plan::assemble` emits `Install`/`Change` only for a candidate that is not
        // the installed copy.
        return Err(Error::NoRepositoryCandidate { name: candidate.name().to_string() });
    };
    repo_package.desc().map(|desc| desc.file_name().clone()).map_err(|source| {
        Error::RepositoryPackageUnreadable { name: candidate.name().to_string(), source }
    })
}

/// The installed entry a removal step names.
fn entry_name_of(universe: &Universe<'_>, id: SolvableId) -> Result<EntryName> {
    let Some(candidate) = universe.get(id) else {
        return Err(Error::PlanInconsistent { id });
    };
    Ok(candidate.entry().clone())
}

/// Where each incoming package is downloaded from, and which signature policy it is held to,
/// both keyed by cache file name.
///
/// A repository package's repository is resolved through `Origin`/
/// [`Universe::repository_name`], then matched by name against `origins.repos`. It is not
/// matched by index. `Universe`'s repository index counts only the repositories that actually
/// opened, while `repos` may be longer. Matching prefers `CacheServer` over `Server`, as
/// pacman.conf(5) documents. Its policy is the repository's own `SigLevel`, resolved through
/// [`RepositoryConfig::effective_sig_level`], not read off `RepositoryConfig::sig_level`
/// directly. That field can still carry the parser's `SigLevel::USE_DEFAULT` sentinel for a
/// repository that never set one at all.
///
/// A named file is held to its `FileTarget`'s policy, `LocalFileSigLevel` or
/// `RemoteFileSigLevel`. That holds even when a repository carries a package of the same name,
/// because it is not that package.
///
/// A package with no configured source is an error, never the global policy. A repository
/// missing from `origins.repos`, or a named file missing from `origins.files`, would otherwise
/// be checked under `[options]`' `SigLevel`, which may check nothing.
///
/// # Errors
///
/// [`Error::UnconfiguredSource`], [`Error::PlanInconsistent`], or
/// [`Error::RepositoryPackageUnreadable`].
fn sources(universe: &Universe<'_>, built: &Plan, origins: PackageOrigins<'_>) -> Result<Sources> {
    // The first section of a name wins, as `alpm_register_syncdb` registers only the first.
    let mut by_name: HashMap<&RepoName, &RepositoryConfig> = HashMap::new();
    for repo in origins.repos {
        by_name.entry(&repo.name).or_insert(repo);
    }

    let mut downloads = HashMap::new();
    let mut policies = HashMap::new();
    let mut named = HashMap::new();
    for step in built.steps() {
        let Some(candidate) = step.incoming() else { continue };
        let Some(solvable) = universe.get(candidate) else {
            return Err(Error::PlanInconsistent { id: candidate });
        };
        let unconfigured = |reason: String| Error::UnconfiguredSource {
            package: solvable.name().to_string(),
            reason,
        };

        if let Some(file) = solvable.as_file() {
            let file_name = file.file_name();
            let Some(target) = origins.files.iter().find(|target| target.file_name() == file_name)
            else {
                return Err(unconfigured(format!("{file_name} is not among the named files")));
            };
            policies.insert(file_name.to_string(), target.policy());
            named.insert(file_name.to_string(), target.path().to_path_buf());
            continue;
        }

        let (Origin::Repository(index), Some(repo_package)) =
            (solvable.origin(), solvable.as_repository())
        else {
            return Err(Error::NoRepositoryCandidate { name: solvable.name().to_string() });
        };
        let Some(repo_name) = universe.repository_name(index) else {
            return Err(Error::PlanInconsistent { id: candidate });
        };
        let Some(config) = by_name.get(repo_name).copied() else {
            return Err(unconfigured(format!("repository {repo_name} is not configured")));
        };
        let desc = repo_package.desc().map_err(|source| Error::RepositoryPackageUnreadable {
            name: solvable.name().to_string(),
            source,
        })?;

        let file_name = desc.file_name().to_string();
        let policy = Policy::for_package(config.effective_sig_level(origins.sig_level));
        // Every `CacheServer`, then every `Server`: `payload_next_server` (`dload.c:224`) falls
        // through to the mirrors once each cache server has failed.
        let servers = config.cache_servers.iter().chain(&config.servers).cloned().collect();
        downloads.insert(
            file_name.clone(),
            DownloadTarget {
                repo_name: repo_name.to_string(),
                servers,
                cache_servers: config.cache_servers.len(),
                // `%PGPSIG%` is verified in place of the `.sig`, so a repository that publishes
                // it need not serve one.
                policy: Policy {
                    optional: policy.optional || desc.pgp_signature().is_some(),
                    ..policy
                },
                size: repo_package.compressed_size(),
            },
        );
        policies.insert(file_name, policy);
    }
    Ok(Sources { downloads, policies, named })
}

/// The signature check `policies` and `[options]`' `SigLevel` ask for, with the keyring at
/// `origins.gpg_dir` opened only if one of them asks. See [`TransactionPlan::new`].
///
/// # Errors
///
/// [`Error::KeyringUnusable`] if a keyring is needed and could not be opened.
fn verification(
    origins: PackageOrigins<'_>,
    policies: &HashMap<String, Policy>,
) -> Result<Verification> {
    let fallback = Policy::for_package(origins.sig_level);
    let needs_keyring = fallback.check || policies.values().any(|policy| policy.check);
    if !needs_keyring {
        return Ok(Verification::Disabled);
    }
    let keyring = piko_sig::Keyring::open(origins.gpg_dir)
        .map_err(|source| Error::KeyringUnusable { path: origins.gpg_dir.to_path_buf(), source })?;
    Ok(Verification::Enabled { keyring, policy: fallback })
}

/// Where each incoming package comes from, keyed by cache file name.
struct Sources {
    /// A repository package's servers and `%CSIZE%`.
    downloads: HashMap<String, DownloadTarget>,
    /// Every package's signature policy.
    policies: HashMap<String, Policy>,
    /// A named file's path.
    named: HashMap<String, PathBuf>,
}

/// One package [`download_only`] located, with everything it learned about it.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct DownloadOnlyOutcome {
    /// The package's cache file name.
    pub package: PackageFileName,
    /// Whether it was already in a cache directory rather than freshly downloaded.
    pub was_cached: bool,
    /// The file's size in bytes.
    pub size: u64,
    /// What its validation checked. The signature is unchecked under
    /// `Verification::Disabled`, or when the effective policy asks for nothing.
    pub validation: Validation,
}

/// Downloads every missing package `plan` installs into the cache, installing nothing: pacman's
/// `-Sw`. It takes no lock and writes no journal.
///
/// Each package is validated as [`crate::Transaction::verify`] validates it, under the same
/// per-repository policy and against what its database publishes. A file that is refused is removed
/// from the cache. libalpm does this too: `check_validity` (`sync.c:1275`) runs *before*
/// `_alpm_sync_load` returns on `ALPM_TRANS_FLAG_DOWNLOADONLY` (`sync.c:1279`).
///
/// A package is checked as it arrives, while the others are still downloaded. A refusal found that
/// way waits for the downloads to end.
///
/// `on_outcome` is called once per package, in step order, as soon as it and every package before
/// it are checked. `cache` is asked *before* each lookup, so that the outcome tells a hit from a
/// download.
///
/// # Errors
///
/// The [`Error`] of the first package, in step order, that fails validation or cannot be located.
/// `on_outcome` is not called for it, nor for a package after it.
pub fn download_only(
    source: &dyn PackageSource,
    cache: &CacheDirSource,
    plan: &TransactionPlan,
    on_outcome: impl FnMut(DownloadOnlyOutcome),
) -> Result<()> {
    self::download_only_with(source, cache, plan, &piko_net::Cancel::new(), on_outcome)
}

/// As [`download_only`], stopping when `cancel` is raised.
///
/// The flag is read before each check. The packages already in the cache need no download, so
/// the flag that `source` reads does not stop their checks.
///
/// # Errors
///
/// As [`download_only`], and [`Error::Cancelled`] once `cancel` is raised.
pub fn download_only_with(
    source: &dyn PackageSource,
    cache: &CacheDirSource,
    plan: &TransactionPlan,
    cancel: &piko_net::Cancel,
    mut on_outcome: impl FnMut(DownloadOnlyOutcome),
) -> Result<()> {
    let installs: Vec<PackageFileName> = plan
        .steps
        .iter()
        .filter_map(|step| match step {
            Step::Install { package, .. } => Some(package.clone()),
            Step::Remove { .. } => None,
        })
        .collect();
    // This is asked *before* anything is fetched. `prefetch` fills the cache, so a `contains`
    // call inside the loop below would answer "yes" for every package. A run that downloaded
    // the whole transaction would then report downloading nothing. That is the failure above,
    // in reverse.
    let cached: Vec<bool> = installs.iter().map(|package| cache.contains(package)).collect();
    let candidates: Vec<Candidate<'_>> = installs.iter().map(Candidate::new).collect();
    let rules = Rules {
        verification: plan.verification(),
        policies: plan.policies(),
        published: plan.published(),
    };
    // Each package is checked as it arrives, and its refusal waits for its place in the order.
    let early = |index: usize| {
        if let Some(candidate) = candidates.get(index)
            && !cancel.is_requested()
            && source.contains(candidate.package)
            && candidate.locate(source).is_ok()
        {
            let _ = candidate.validate(&rules);
        }
    };
    let threads = crate::transaction::verify_threads();
    let checked = ahead::during_prefetch(source, &installs, threads, early, |fetched| {
        fetched?;
        // The first package that cannot be located stops this pass. Its error waits until the
        // packages before it are checked, so that the failure of one of them comes first.
        let located = candidates.iter().map(|candidate| candidate.locate(source));
        let (located, missing) = match located.enumerate().find(|(_, found)| found.is_err()) {
            Some((index, found)) => (index, found.err()),
            None => (candidates.len(), None),
        };

        let mut reported = candidates.iter().zip(cached).take(located).peekable();
        let report_checked = || {
            while let Some((candidate, was_cached)) = reported.peek()
                && let Some(Ok(validation)) = candidate.validation()
                && let Some(location) = candidate.location()
            {
                on_outcome(DownloadOnlyOutcome {
                    package: candidate.package.clone(),
                    was_cached: *was_cached,
                    size: location.size(),
                    validation: *validation,
                });
                reported.next();
            }
        };
        let indexes: Vec<usize> = (0..located).collect();
        let check = |&index: &usize| {
            if cancel.is_requested() {
                return Err(None);
            }
            match candidates.get(index).and_then(|candidate| candidate.validate(&rules)) {
                Some(Ok(_)) => Ok(()),
                _ => Err(Some(index)),
            }
        };
        match (parallel::map_ordered(&indexes, threads, check, report_checked), missing) {
            (Err((_, Some(index))), _) => Ok(Some(index)),
            (Err((_, None)), _) => Err(Error::Cancelled { completed: 0, total: installs.len() }),
            (Ok(_), Some(error)) => Err(error),
            (Ok(_), None) => Ok(None),
        }
    })?;
    match checked.and_then(|index| candidates.into_iter().nth(index)) {
        Some(candidate) => Err(crate::transaction::refusal(source, candidate, None)),
        None => Ok(()),
    }
}

#[cfg(test)]
#[expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a failing assertion in a test should abort it loudly"
)]
mod tests {
    use super::*;
    use piko_db::config::DbUsage;
    use piko_db::fixture::{PackageSpec, Scenario};
    use piko_db::resolve::IgnoreList;
    use piko_db::solve::UniverseOptions;

    /// A keyring directory that does not exist.
    fn no_keyring() -> PathBuf {
        std::env::temp_dir().join("piko-test-no-keyring-here")
    }

    /// `core` configured with `sig_level`, and nothing else.
    fn core_config(sig_level: piko_db::config::SigLevel) -> RepositoryConfig {
        let mut config = RepositoryConfig::new(RepoName::parse("core").unwrap());
        config.servers = vec!["https://example.invalid/core".to_owned()];
        config.sig_level = sig_level;
        config
    }

    /// Solves `app`, which needs `lib`, both in `core`, and builds the transaction plan with
    /// `repos` configured, `[options]`' `SigLevel = Never`, and the keyring at `gpg_dir`.
    fn app_plan(repos: &[RepositoryConfig], gpg_dir: &Path) -> Result<TransactionPlan> {
        app_plan_with(repos, gpg_dir, PackageSpec::new("lib", "1.0.0-1"))
    }

    /// [`app_plan`], with `lib` given by the caller.
    fn app_plan_with(
        repos: &[RepositoryConfig],
        gpg_dir: &Path,
        lib: PackageSpec,
    ) -> Result<TransactionPlan> {
        let scenario = Scenario::new()
            .repo("core", [PackageSpec::new("app", "1.0.0-1").depends(["lib"]), lib])
            .build();
        let universe = Universe::build(
            scenario.local(),
            scenario.repos().iter().map(|db| (DbUsage::ALL, db)),
            UniverseOptions::new().usage(DbUsage::ALL),
        )
        .unwrap();
        let app = *universe.candidates_named("app").first().unwrap();
        let request = piko_db::solve::Request::new().target(app);
        let limits = piko_db::Limits::default();
        let Ok(Ok(planned)) = piko_db::solve::solve_with_removals(&universe, &request, &limits)
        else {
            panic!("expected a solution");
        };
        let built = Plan::assemble(
            &universe,
            &planned,
            request.targets(),
            &limits,
            &piko_db::solve::NoCache,
        );
        let architectures: [Architecture; 1] = ["x86_64".parse().unwrap()];
        let origins = PackageOrigins {
            repos,
            sig_level: piko_db::config::SigLevel::default(),
            files: &[],
            gpg_dir,
            architectures: &architectures,
        };
        TransactionPlan::new(&universe, &built, &[app], ReasonPolicy::AsResolved, origins)
    }

    /// A package is tried on every `CacheServer`, then on every `Server`, as libalpm's
    /// `payload_next_server` tries them.
    #[test]
    fn a_package_falls_back_from_the_cache_servers_to_the_servers() {
        let mut core = core_config(piko_db::config::SigLevel::default());
        core.cache_servers = vec!["https://cache.example.invalid/core".to_owned()];
        let plan = app_plan(&[core], &no_keyring()).unwrap();

        let target = plan.downloads.get("lib-1.0.0-1-x86_64.pkg.tar.zst").unwrap();
        assert_eq!(
            target.servers,
            ["https://cache.example.invalid/core", "https://example.invalid/core"]
        );
    }

    /// A `%REPLACES%` replacement records the reason of what it replaces, as
    /// `check_replacers` copies it. Nothing named it, so no rule about named targets reaches it.
    #[test]
    fn a_replacement_records_the_reason_of_what_it_replaces() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("old", "1.0.0-1"))
            .repo("core", [PackageSpec::new("new", "1.0.0-1").replaces(["old"])])
            .build();
        let universe = Universe::build(
            scenario.local(),
            scenario.repos().iter().map(|db| (DbUsage::ALL, db)),
            UniverseOptions::new(),
        )
        .unwrap();
        let request = piko_db::solve::Request::new().with_sysupgrade(&universe, false);
        let limits = piko_db::Limits::default();
        let Ok(Ok(planned)) = piko_db::solve::solve_with_removals(&universe, &request, &limits)
        else {
            panic!("expected a solution");
        };
        let built = Plan::assemble(&universe, &planned, &[], &limits, &piko_db::solve::NoCache);
        let repos = [core_config(piko_db::config::SigLevel::default())];
        let origins = PackageOrigins {
            repos: &repos,
            sig_level: piko_db::config::SigLevel::default(),
            files: &[],
            gpg_dir: &no_keyring(),
            architectures: &[],
        };

        let plan = TransactionPlan::new(&universe, &built, &[], ReasonPolicy::AsResolved, origins)
            .unwrap();

        let reasons: Vec<PackageInstallReason> = plan
            .steps()
            .iter()
            .filter_map(|step| match step {
                Step::Install { reason, .. } => Some(*reason),
                Step::Remove { .. } => None,
            })
            .collect();
        assert_eq!(reasons, [PackageInstallReason::Explicit]);
    }

    /// A package that `IgnorePkg` holds is in its repository all the same. One that no repository
    /// has is foreign, and with no repository nothing is known.
    #[test]
    fn an_ignored_package_is_not_foreign() {
        let foreign_in = |repos: usize| {
            let scenario = Scenario::new()
                .installed(PackageSpec::new("held", "1.0.0-1"))
                .installed(PackageSpec::new("built", "1.0.0-1"))
                .repo("core", [PackageSpec::new("held", "2.0.0-1")])
                .build();
            let ignores = IgnoreList::new(&["held".to_owned()], &[]);
            let universe = Universe::build(
                scenario.local(),
                scenario.repos().iter().take(repos).map(|db| (DbUsage::ALL, db)),
                UniverseOptions::new().ignores(&ignores),
            )
            .unwrap();
            super::foreign(&universe)
        };
        assert_eq!(foreign_in(1), Some(BTreeSet::from(["built".to_owned()])));
        assert_eq!(foreign_in(0), None);
    }

    /// A dependency published as `.pkg.tar.bz2` refuses the plan before anything is
    /// downloaded, and the error names the file and the format.
    #[test]
    fn a_package_published_in_bzip2_is_refused_before_the_download() {
        let lib = PackageSpec::new("lib", "1.0.0-1").extension("bz2");
        let repos = [core_config(piko_db::config::SigLevel::default())];
        let Err(err) = app_plan_with(&repos, &no_keyring(), lib) else {
            panic!("a bzip2 package must refuse the plan");
        };
        let Error::UnsupportedPackageCompression { packages } = &err else {
            panic!("got {err:?}");
        };
        assert_eq!(
            packages,
            &[("lib-1.0.0-1-x86_64.pkg.tar.bz2".to_owned(), compression::Unsupported::Bzip2)]
        );
        assert!(err.to_string().contains("lib-1.0.0-1-x86_64.pkg.tar.bz2 (bzip2 compression)"));
    }

    /// A dependency published as `.pkg.tar.xz` is planned like any other.
    #[test]
    fn a_package_published_in_xz_is_planned() {
        let lib = PackageSpec::new("lib", "1.0.0-1").extension("xz");
        let repos = [core_config(piko_db::config::SigLevel::default())];
        if let Err(err) = app_plan_with(&repos, &no_keyring(), lib) {
            panic!("an xz package must be planned: {err:?}");
        }
    }

    /// A dependency built for another architecture refuses the plan before anything is
    /// downloaded, as `check_arch` refuses it, and the error names the file and its `%ARCH%`.
    #[test]
    fn a_package_built_for_another_architecture_is_refused_before_the_download() {
        let lib = PackageSpec::new("lib", "1.0.0-1").architecture("aarch64");
        let repos = [core_config(piko_db::config::SigLevel::default())];
        let Err(err) = app_plan_with(&repos, &no_keyring(), lib) else {
            panic!("a foreign package must refuse the plan");
        };
        let Error::WrongArchitecture { packages, configured } = &err else {
            panic!("got {err:?}");
        };
        assert_eq!(packages, &["lib-1.0.0-1-aarch64.pkg.tar.zst (aarch64)".to_owned()]);
        assert_eq!(configured, &["x86_64".to_owned()]);
    }

    /// `any` is admitted under every configured architecture.
    #[test]
    fn a_package_built_for_any_architecture_is_admitted() {
        let lib = PackageSpec::new("lib", "1.0.0-1").architecture("any");
        let repos = [core_config(piko_db::config::SigLevel::default())];
        let plan = app_plan_with(&repos, &no_keyring(), lib).unwrap();
        assert!(installs(&plan).contains(&"lib-1.0.0-1-any.pkg.tar.zst".to_owned()));
    }

    /// The cache file names a plan installs.
    fn installs(plan: &TransactionPlan) -> Vec<String> {
        plan.steps()
            .iter()
            .filter_map(|step| match step {
                Step::Install { package, .. } => Some(package.to_string()),
                Step::Remove { .. } => None,
            })
            .collect()
    }

    /// Every install step of a `TransactionPlan` carries what its package must be, keyed by the
    /// step's own file name, and `Transaction::from_plan` hands it to `verify`. Here the cached
    /// file is not the one the database publishes, so `verify` refuses it on its checksum,
    /// before it reads it as an archive.
    #[test]
    fn a_transaction_from_a_plan_compares_every_package_with_it() {
        let plan =
            app_plan(&[core_config(piko_db::config::SigLevel::default())], &no_keyring()).unwrap();
        let installs = installs(&plan);
        assert_eq!(installs.len(), 2, "{installs:?}");
        for file_name in &installs {
            assert!(plan.expectations.contains_key(file_name), "no expectation for {file_name}");
            assert!(plan.published.contains_key(file_name), "nothing published for {file_name}");
            assert!(plan.downloads.contains_key(file_name), "no download for {file_name}");
            assert!(plan.policies.contains_key(file_name), "no policy for {file_name}");
        }

        let cache = tempfile::tempdir().unwrap();
        for file_name in &installs {
            std::fs::write(cache.path().join(file_name), b"not the published bytes").unwrap();
        }
        let db = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(db.path().join("local")).unwrap();
        std::fs::write(db.path().join("local/ALPM_DB_VERSION"), "9\n").unwrap();
        let root = tempfile::tempdir().unwrap();
        let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();

        let lock = piko_db_write::DbLock::acquire(db.path()).unwrap();
        let error = crate::Transaction::from_plan(root.path(), db.path(), plan)
            .verify(&lock, &source)
            .unwrap_err();
        assert!(matches!(error, Error::ChecksumMismatch { .. }), "got {error:?}");
    }

    /// A repository's own `SigLevel` governs its packages, although `[options]` checks nothing.
    /// So the plan opens the keyring, and one that cannot be opened is an error, not a pass.
    #[test]
    fn a_repository_policy_is_kept_when_the_global_one_checks_nothing() {
        let required = [core_config(piko_db::config::SigLevel::PACKAGE)];
        let error = app_plan(&required, &no_keyring()).unwrap_err();
        assert!(matches!(error, Error::KeyringUnusable { .. }), "got {error:?}");

        let keys = tempfile::tempdir().unwrap();
        let plan = app_plan(&required, keys.path()).unwrap();
        for file_name in installs(&plan) {
            assert!(plan.policies.get(&file_name).unwrap().check, "{file_name} is not checked");
        }
        assert!(matches!(plan.verification(), Verification::Enabled { .. }));
    }

    /// A package whose database publishes its signature is checked against that one, so its
    /// download does not fail when the server has no `.sig`. The check itself stays required.
    #[test]
    fn a_published_signature_needs_no_signature_file() {
        let required = [core_config(piko_db::config::SigLevel::PACKAGE)];
        let keys = tempfile::tempdir().unwrap();
        let lib = PackageSpec::new("lib", "1.0.0-1").pgp_signature("iHUEABYKAB0WIQ==");
        let plan = app_plan_with(&required, keys.path(), lib).unwrap();

        for (name, published) in [("lib", true), ("app", false)] {
            let file_name = format!("{name}-1.0.0-1-x86_64.pkg.tar.zst");
            let download = plan.downloads.get(&file_name).unwrap().policy;
            assert!(download.check, "{name}");
            assert_eq!(download.optional, published, "{name}");
            assert!(!plan.policies.get(&file_name).unwrap().optional, "{name} may be unsigned");
        }
    }

    /// A package from a repository the origins do not configure is refused, rather than
    /// checked under `[options]`' `SigLevel`.
    #[test]
    fn a_package_from_an_unconfigured_repository_is_refused() {
        let error = app_plan(&[], &no_keyring()).unwrap_err();
        assert!(matches!(error, Error::UnconfiguredSource { .. }), "got {error:?}");
    }

    /// Plans the named package file `tool`, held to `policy`, and builds the transaction plan
    /// with `named` as the files `PackageOrigins` lists: `true` for the file itself, `false` for
    /// none. `[options]`' `SigLevel` checks nothing.
    fn named_file_plan(
        policy: Policy,
        named: bool,
    ) -> Result<(TransactionPlan, String, tempfile::TempDir)> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tool-1.0.0-1-x86_64.pkg.tar");
        let pkginfo = "pkgname = tool\npkgbase = tool\npkgver = 1.0.0-1\n\
                       pkgdesc = An example package\nurl = https://example.org/\n\
                       builddate = 1733737242\n\
                       packager = Foobar McFooface <foobar@mcfooface.org>\n\
                       size = 4096\narch = x86_64\nlicense = MIT\n";
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o644);
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(0);
        header.set_size(pkginfo.len() as u64);
        header.set_cksum();
        builder.append_data(&mut header, ".PKGINFO", pkginfo.as_bytes()).unwrap();
        std::fs::write(&path, builder.into_inner().unwrap()).unwrap();
        let target =
            crate::file_target::load(&path, policy, &crate::extract::PackageLimits::default())
                .unwrap();

        let scenario = Scenario::new().build();
        let candidates = [target.candidate()];
        let universe = Universe::build(
            scenario.local(),
            scenario.repos().iter().map(|db| (DbUsage::ALL, db)),
            UniverseOptions::new().usage(DbUsage::ALL).files(&candidates),
        )
        .unwrap();
        let tool = *universe.file_candidates().first().unwrap();
        let request = piko_db::solve::Request::new().target(tool);
        let limits = piko_db::Limits::default();
        let Ok(Ok(planned)) = piko_db::solve::solve_with_removals(&universe, &request, &limits)
        else {
            panic!("expected a solution");
        };
        let built = Plan::assemble(
            &universe,
            &planned,
            request.targets(),
            &limits,
            &piko_db::solve::NoCache,
        );

        let files = if named { std::slice::from_ref(&target) } else { &[] };
        // An empty keyring: enough to open, which a required policy needs.
        let gpg_dir = dir.path().join("gnupg");
        std::fs::create_dir(&gpg_dir).unwrap();
        let origins = PackageOrigins {
            repos: &[],
            sig_level: piko_db::config::SigLevel::default(),
            files,
            gpg_dir: &gpg_dir,
            architectures: &[],
        };
        let file_name = target.file_name().to_string();
        TransactionPlan::new(&universe, &built, &[tool], ReasonPolicy::AsResolved, origins)
            .map(|plan| (plan, file_name, dir))
    }

    /// A named file that `PackageOrigins` does not list is refused, rather than checked under
    /// `[options]`' `SigLevel`. Listed, it is held to its own policy, here a required signature
    /// that the global `SigLevel = Never` would not ask for.
    #[test]
    fn a_named_file_missing_from_the_origins_is_refused() {
        let required = Policy::for_package(piko_db::config::SigLevel::PACKAGE);

        let error = named_file_plan(required, false).unwrap_err();
        assert!(matches!(error, Error::UnconfiguredSource { .. }), "got {error:?}");

        let (plan, file_name, _dir) = named_file_plan(required, true).unwrap();
        assert_eq!(plan.policies.get(&file_name), Some(&required));
        assert!(plan.downloads.is_empty(), "a named file is not downloaded");
    }

    /// A named file's own policy counts when the plan decides whether to open the keyring:
    /// under `SigLevel = Never` with `LocalFileSigLevel = Required`, the file is still checked.
    #[test]
    fn a_named_file_policy_opens_the_keyring_the_global_one_does_not_ask_for() {
        let required = Policy::for_package(piko_db::config::SigLevel::PACKAGE);
        let (plan, _, _dir) = named_file_plan(required, true).unwrap();
        assert!(matches!(plan.verification(), Verification::Enabled { .. }));
    }

    /// The source of a plan with signature checking left to nothing: `cache` searched, no
    /// download expected.
    fn source_over(plan: &TransactionPlan, cache: &Path) -> PlanSource {
        plan.source(
            [cache.to_path_buf()],
            piko_net::Cancel::new(),
            piko_net::Concurrency::new(1),
            false,
            piko_net::DownloadSettings::unconfined(),
            |_| {},
        )
        .unwrap()
    }

    /// The source a plan builds serves a named file from a private copy under the download
    /// directory, never from the path the user named. The copy holds the same bytes.
    #[test]
    fn a_plan_source_serves_a_named_file_from_a_private_copy() {
        let never = Policy::for_package(piko_db::config::SigLevel::default());
        let (plan, file_name, dir) = named_file_plan(never, true).unwrap();
        let cache = tempfile::tempdir().unwrap();
        let source = source_over(&plan, cache.path());
        assert_eq!(source.download_dir().path(), cache.path());

        let location = source.locate(&file_name.parse().unwrap()).unwrap();
        let named = dir.path().join(&file_name);
        assert_ne!(location.path(), named, "the user's own path was served");
        let staged = location.path().strip_prefix(cache.path()).unwrap();
        let staging = staged.components().next().unwrap().as_os_str().to_string_lossy();
        assert!(
            staging.starts_with(crate::source::STAGING_PREFIX),
            "{}",
            location.path().display()
        );
        assert_eq!(std::fs::read(location.path()).unwrap(), std::fs::read(named).unwrap());
    }

    /// The source a plan builds finds a repository package in the cache, and downloads nothing.
    #[test]
    fn a_plan_source_serves_a_repository_package_from_the_cache() {
        let plan =
            app_plan(&[core_config(piko_db::config::SigLevel::default())], &no_keyring()).unwrap();
        let cache = tempfile::tempdir().unwrap();
        for file_name in installs(&plan) {
            std::fs::write(cache.path().join(&file_name), b"cached").unwrap();
        }
        let source = source_over(&plan, cache.path());

        for file_name in installs(&plan) {
            let location = source.locate(&file_name.parse().unwrap()).unwrap();
            assert_eq!(location.path(), cache.path().join(&file_name));
        }
    }

    /// A source whose `prefetch` writes every missing package into `cache`, as a download
    /// would. The fixture publishes the checksum of an empty file, so an empty file validates.
    #[derive(Debug)]
    struct Prefetching {
        cache: PathBuf,
        lookup: CacheDirSource,
    }

    impl PackageSource for Prefetching {
        fn locate(&self, file_name: &PackageFileName) -> Result<crate::source::Location> {
            self.lookup.locate(file_name)
        }

        fn prefetch(&self, file_names: &[PackageFileName]) -> Result<()> {
            for file_name in file_names {
                let path = self.cache.join(file_name.to_string());
                if !path.exists() {
                    std::fs::write(path, b"").unwrap();
                }
            }
            Ok(())
        }
    }

    /// `download_only` asks the cache what it holds before `prefetch` fills it. Asked after, it
    /// would report a package the run just downloaded as one that was already there.
    #[test]
    fn download_only_reports_a_prefetched_package_as_downloaded() {
        let plan =
            app_plan(&[core_config(piko_db::config::SigLevel::default())], &no_keyring()).unwrap();
        let installs = installs(&plan);
        let (cached, downloaded) = installs.split_first().unwrap();
        let cache = tempfile::tempdir().unwrap();
        std::fs::write(cache.path().join(cached), b"").unwrap();
        let lookup = || CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
        let source = Prefetching { cache: cache.path().to_path_buf(), lookup: lookup() };

        let mut outcomes = Vec::new();
        download_only(&source, &lookup(), &plan, |outcome| {
            outcomes.push((outcome.package.to_string(), outcome.was_cached));
        })
        .unwrap();

        assert!(outcomes.contains(&(cached.clone(), true)), "{outcomes:?}");
        for file_name in downloaded {
            assert!(outcomes.contains(&(file_name.clone(), false)), "{outcomes:?}");
        }
    }

    /// The packages are checked on several threads, and the answer is the one of a check in step
    /// order: the packages before the first refused one are reported, in order, and none after it.
    /// A raised flag stops the checks of packages that are all in the cache.
    #[test]
    fn download_only_stops_at_the_first_refused_package_and_at_a_cancel() {
        let plan =
            app_plan(&[core_config(piko_db::config::SigLevel::default())], &no_keyring()).unwrap();
        let installs = installs(&plan);
        let cache = tempfile::tempdir().unwrap();
        let lookup = || CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
        // The fixture publishes the checksum of an empty file.
        let fill = |refused: Option<usize>| {
            for (index, name) in installs.iter().enumerate() {
                let contents: &[u8] = if refused == Some(index) { b"other" } else { b"" };
                std::fs::write(cache.path().join(name), contents).unwrap();
            }
        };
        let run = |cancel: &piko_net::Cancel| {
            let mut reported = Vec::new();
            let result = download_only_with(&lookup(), &lookup(), &plan, cancel, |outcome| {
                reported.push(outcome.package.to_string());
            });
            (reported, result)
        };

        let cancel = piko_net::Cancel::new();
        for refused in 0..installs.len() {
            fill(Some(refused));
            let (reported, result) = run(&cancel);
            assert!(matches!(result, Err(Error::ChecksumMismatch { .. })), "{result:?}");
            assert_eq!(Some(&reported[..]), installs.get(..refused));
        }
        fill(None);
        let (reported, result) = run(&cancel);
        result.unwrap();
        assert_eq!(reported, installs);

        cancel.request();
        let (reported, result) = run(&cancel);
        assert!(matches!(result, Err(Error::Cancelled { .. })), "{result:?}");
        assert!(reported.is_empty(), "{reported:?}");
    }

    /// A plan that asks for no check anywhere opens no keyring, so a missing one is no error.
    #[test]
    fn a_plan_that_checks_nothing_needs_no_keyring() {
        let plan =
            app_plan(&[core_config(piko_db::config::SigLevel::default())], &no_keyring()).unwrap();
        assert!(matches!(plan.verification(), Verification::Disabled));
    }

    /// Two candidate ids: the one a command line named, and one the solver pulled in.
    fn named_and_pulled() -> (SolvableId, SolvableId) {
        let scenario = Scenario::new()
            .repo("core", [PackageSpec::new("app", "1.0.0-1"), PackageSpec::new("lib", "1.0.0-1")])
            .build();
        let universe = Universe::build(
            scenario.local(),
            scenario.repos().iter().map(|db| (DbUsage::ALL, db)),
            UniverseOptions::new().usage(DbUsage::ALL),
        )
        .unwrap();
        let named = *universe.candidates_named("app").first().unwrap();
        let pulled = *universe.candidates_named("lib").first().unwrap();
        (named, pulled)
    }

    #[test]
    fn a_named_target_is_explicit_and_a_pulled_dependency_is_not() {
        let (named, pulled) = named_and_pulled();
        let targets = [named];
        let policy = ReasonPolicy::AsResolved;

        assert_eq!(
            reason_for(named, &targets, policy, None),
            PackageInstallReason::Explicit,
            "the package the user asked for"
        );
        assert_eq!(
            reason_for(pulled, &targets, policy, None),
            PackageInstallReason::Depend,
            "a fresh package nothing named"
        );
    }

    /// `add.c:476`: an upgrade copies the reason the installed copy carried. A dependency
    /// therefore stays a dependency through an upgrade.
    #[test]
    fn an_upgrade_keeps_the_reason_it_had() {
        let (named, pulled) = named_and_pulled();
        let targets = [named];

        assert_eq!(
            reason_for(
                pulled,
                &targets,
                ReasonPolicy::AsResolved,
                Some(PackageInstallReason::Depend)
            ),
            PackageInstallReason::Depend
        );
        assert_eq!(
            reason_for(
                pulled,
                &targets,
                ReasonPolicy::AsResolved,
                Some(PackageInstallReason::Explicit)
            ),
            PackageInstallReason::Explicit
        );
    }

    /// `add.c:499`: either override runs last and covers every incoming package. It reaches a
    /// dependency the command line never named, and an upgrade that carried its own reason.
    #[test]
    fn an_override_covers_the_whole_transaction_and_outranks_the_previous_reason() {
        let (named, pulled) = named_and_pulled();
        let targets = [named];

        for candidate in [named, pulled] {
            for previous in [None, Some(PackageInstallReason::Explicit)] {
                assert_eq!(
                    reason_for(candidate, &targets, ReasonPolicy::AllDeps, previous),
                    PackageInstallReason::Depend,
                    "--asdeps"
                );
            }
            for previous in [None, Some(PackageInstallReason::Depend)] {
                assert_eq!(
                    reason_for(candidate, &targets, ReasonPolicy::AllExplicit, previous),
                    PackageInstallReason::Explicit,
                    "--asexplicit"
                );
            }
        }
    }

    /// A removal plan becomes one `Remove` step per package, in plan order (a dependent before
    /// its dependency), each carrying `--nosave`.
    #[test]
    fn a_removal_plan_becomes_its_entries() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("app", "1.0.0-1").depends(["lib"]))
            .installed(PackageSpec::new("lib", "1.0.0-1"))
            .build();
        let universe =
            Universe::build(scenario.local(), std::iter::empty(), UniverseOptions::new()).unwrap();
        let removal = piko_db::solve::plan_removal(
            scenario.local(),
            &universe,
            &["lib".to_owned(), "app".to_owned()],
            piko_db::solve::RemovalOptions::default(),
            &piko_db::Limits::default(),
        )
        .unwrap();
        let plan = removal.outcome.unwrap();

        let transaction = TransactionPlan::from_removal(&universe, &plan, true).unwrap();

        let removed: Vec<(&str, bool)> = transaction
            .steps()
            .iter()
            .map(|step| match step {
                Step::Remove { entry, no_save } => (entry.as_str(), *no_save),
                Step::Install { .. } => panic!("a removal plan installs nothing"),
            })
            .collect();
        assert_eq!(removed, [("app-1.0.0-1", true), ("lib-1.0.0-1", true)]);
    }

    /// A plan that installs something is not a removal plan. The commit engine would carry
    /// the install out, so it is refused.
    #[test]
    fn an_install_step_is_not_a_removal() {
        let scenario = Scenario::new().repo("core", [PackageSpec::new("app", "1.0.0-1")]).build();
        let universe = Universe::build(
            scenario.local(),
            scenario.repos().iter().map(|db| (DbUsage::ALL, db)),
            UniverseOptions::new(),
        )
        .unwrap();
        let app = *universe.candidates_named("app").first().unwrap();
        let request = piko_db::solve::Request::new().target(app);
        let limits = piko_db::Limits::default();
        let Ok(Ok(planned)) = piko_db::solve::solve_with_removals(&universe, &request, &limits)
        else {
            panic!("expected a solution");
        };
        let plan = Plan::assemble(
            &universe,
            &planned,
            request.targets(),
            &limits,
            &piko_db::solve::NoCache,
        );

        let error = TransactionPlan::from_removal(&universe, &plan, false).unwrap_err();
        assert!(matches!(error, Error::NotARemoval), "got {error:?}");
    }
}
