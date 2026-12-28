//! Planning a transaction, for a frontend to show, confirm and then run with
//! [`super::execute`].

use piko_db::Limits;
use piko_db::config::{DbUsage, RepositoryConfig};
use piko_db::local::LocalDatabase;
use piko_db::repo::RepoDatabase;
use piko_db::resolve::IgnoreList;
use piko_db::solve::{
    self, Diagnosis, Expansion, ExpansionFailure, FilePackage, InstallFailure, InstallPlan,
    InstallQuestions, NamedRemovalFailure, PackageCache, Plan, PlanExplanation, RemovalFailure,
    Universe, UniverseOptions,
};
use piko_i18n::{Localize, Message};

use super::{Settings, UnopenedRepository};
use crate::file_target::{FileTarget, Targets};
use crate::{PackageOrigins, ReasonPolicy, TransactionPlan};

/// What an install is resolved against.
#[derive(Clone, Copy, Debug)]
pub struct Catalog<'a> {
    /// The installed set.
    pub local: &'a LocalDatabase,
    /// The configured repositories, in priority order, each with its `Usage`.
    pub repos: &'a [(DbUsage, &'a RepoDatabase)],
    /// The configured repositories whose database could not be opened.
    ///
    /// [`prepare_install`] refuses a transaction that needs one of them, and
    /// [`PreparedInstall::unopened`] names those it does without.
    pub unopened: &'a [UnopenedRepository],
    /// `IgnorePkg` and `IgnoreGroup`, built from [`Settings::ignore_pkg`] and
    /// [`Settings::ignore_group`].
    pub ignores: &'a IgnoreList,
    /// The configuration of every repository in [`Catalog::repos`]: its servers and its
    /// `SigLevel`. It says where a missing package is downloaded from, and which policy it is
    /// held to.
    pub configs: &'a [RepositoryConfig],
}

/// What the user asked of an install, apart from its targets.
#[derive(Clone, Copy, Debug, Default)]
pub struct InstallRequest {
    /// `--needed`: drop a named target already at the version that would be installed.
    pub needed: bool,
    /// `-u`: also upgrade every installed package the repositories have moved on from.
    /// `Some(true)` is `-uu`, which accepts an older repository version.
    pub sysupgrade: Option<bool>,
    /// `--asdeps`/`--asexplicit`: the install reason each incoming package is recorded with.
    pub reasons: ReasonPolicy,
    /// Also say why each step is in the plan: `piko plan --explain`.
    pub explain: bool,
}

/// What the user asked of a removal, apart from its targets.
#[derive(Clone, Copy, Debug, Default)]
pub struct RemovalRequest {
    /// `-s`: also remove the dependencies nothing needs any more.
    pub recursive: bool,
    /// `-c`: remove the dependents too, instead of refusing.
    pub cascade: bool,
    /// `--nodeps`: remove exactly the packages named, and check nothing.
    pub nodeps: bool,
    /// `-n`: create no `.pacsave` file for a modified configuration file.
    pub no_save: bool,
    /// Also say why each package is removed: `piko plan -R --explain`. Under
    /// [`RemovalRequest::nodeps`] nothing is solved, so nothing is explained.
    pub explain: bool,
}

/// Why a transaction could not be planned at all.
#[derive(Debug)]
#[non_exhaustive]
pub enum PrepareFailure {
    /// The databases of some repositories could not be opened, and the transaction needs them.
    /// Holds what to say of each: see [`Refusal::facts`].
    Repositories(Vec<Message>),
    /// The databases could not be indexed for solving.
    Universe(piko_db::Error),
    /// The install has no plan.
    Install(InstallFailure),
    /// A removal target that is a pattern could not be expanded.
    Expansion(ExpansionFailure),
    /// The packages that an undo leads back to do not satisfy each other. The remedies of the
    /// diagnosis do not apply: an undo takes no other package, and leaves none out.
    FormerState(Box<Diagnosis>),
}

impl PrepareFailure {
    /// What a frontend shows for this failure. See [`Refusal`].
    #[must_use]
    pub fn refusal(&self) -> Refusal {
        match self {
            Self::Repositories(facts) => Refusal {
                facts: facts.clone(),
                remedies: vec![Message::new("txn-remedy-refresh")],
                ..Refusal::new(Message::new("txn-repositories-unopened"))
            },
            Self::Universe(error) => Refusal::new(error.message()),
            Self::Install(InstallFailure::Unsatisfiable(diagnosis)) => {
                Refusal::diagnosed(diagnosis)
            }
            Self::Install(failure @ InstallFailure::BreaksDependencies(broken)) => {
                Refusal { facts: broken.facts(), ..Refusal::new(failure.message()) }
            }
            Self::Install(failure) => Refusal::new(failure.message()),
            Self::Expansion(failure) => Refusal::new(failure.message()),
            Self::FormerState(diagnosis) => {
                let mut refusal = Refusal { remedies: Vec::new(), ..Refusal::diagnosed(diagnosis) };
                // A solver that gave up proved nothing about the packages.
                if !diagnosis.gave_up() {
                    refusal.facts.push(Message::new("txn-undo-former-state"));
                }
                refusal
            }
        }
    }
}

/// Why a plan was refused, as messages a frontend renders in the language of its user.
///
/// A frontend shows [`Refusal::summary`] as the error, then each fact, then each remedy as
/// something to try. A service sends the three apart, so its client can do the same.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Refusal {
    /// The error itself.
    pub summary: Message,
    /// The facts that support the summary: those of an unsatisfiable request, or the
    /// dependencies an install breaks. Empty for another failure.
    pub facts: Vec<Message>,
    /// The single changes that leave the request solvable. See [`Diagnosis::remedies`].
    pub remedies: Vec<Message>,
    /// Whether the same removal with [`RemovalRequest::cascade`] can succeed: installed
    /// packages need a target, and `-c` removes them too. A frontend can offer that retry, and
    /// its plan then lists each package the cascade adds.
    pub cascade: bool,
}

impl Refusal {
    /// A refusal with no facts and no remedies.
    fn new(summary: Message) -> Self {
        Self { summary, facts: Vec::new(), remedies: Vec::new(), cascade: false }
    }

    /// The shape of `diagnosis`, its facts and its remedies.
    fn diagnosed(diagnosis: &Diagnosis) -> Self {
        Self {
            summary: diagnosis.shape().message(),
            facts: diagnosis.derivation().facts().iter().map(Localize::message).collect(),
            remedies: diagnosis.remedies().iter().map(Localize::message).collect(),
            cascade: false,
        }
    }
}

/// A solved install, for a frontend to show and confirm.
///
/// [`PreparedInstall::transaction`] then turns it into what [`super::execute`] runs. It is a
/// separate call so that a frontend asks for confirmation first: building the transaction can
/// open the keyring.
#[derive(Debug)]
#[non_exhaustive]
pub struct PreparedInstall<'a> {
    /// Every package the plan could involve. [`PreparedInstall::plan`] indexes it.
    pub universe: Universe<'a>,
    /// The plan, the targets the user named, and the provider questions answered by default.
    pub plan: InstallPlan,
    /// The repositories the plan does without, because their database could not be opened. A
    /// frontend warns with the message of each.
    pub unopened: &'a [UnopenedRepository],
    configs: &'a [RepositoryConfig],
    files: &'a [FileTarget],
    reasons: ReasonPolicy,
    updates_system: bool,
}

impl PreparedInstall<'_> {
    /// The refusals [`PreparedInstall::transaction`] makes that need no keyring: a package in a
    /// compression piko does not decode, or one built for another architecture.
    ///
    /// A preview runs these, so it refuses what the install would refuse.
    ///
    /// # Errors
    ///
    /// As [`crate::check_compression`] and [`crate::check_architecture`].
    pub fn check(&self, settings: &Settings) -> crate::Result<()> {
        crate::check_compression(&self.universe, &self.plan.plan)?;
        crate::check_architecture(&self.universe, &self.plan.plan, &settings.architecture)
    }

    /// The transaction this plan installs, with what each incoming package must be and the
    /// policy that checks it.
    ///
    /// A repository package is held to its repository's `SigLevel`, a named file to
    /// `LocalFileSigLevel` or `RemoteFileSigLevel`. See [`super::Signing`].
    ///
    /// # Errors
    ///
    /// As [`TransactionPlan::new`]: a package from a repository no section configures, or a
    /// keyring a policy needs and that cannot be opened.
    pub fn transaction(&self, settings: &Settings) -> crate::Result<TransactionPlan> {
        let origins = PackageOrigins {
            repos: self.configs,
            sig_level: settings.signing.sig_level,
            files: self.files,
            gpg_dir: &settings.signing.gpg_dir,
            architectures: &settings.architecture,
        };
        TransactionPlan::new(
            &self.universe,
            &self.plan.plan,
            &self.plan.explicit,
            self.reasons,
            origins,
        )
        .map(|plan| plan.updating_system(self.updates_system))
    }
}

/// Plans installing `targets`, as `piko install` and `piko update` do.
///
/// `targets` is what [`crate::file_target::load_targets`] read: the names to resolve through
/// the repositories, and the package files named. `candidates` is `targets.candidates()`. The
/// universe borrows it, so the caller keeps it beside `targets`.
///
/// `cache` says which packages are already downloaded, so the plan's download size counts only
/// the others. Give it the source the packages are later read from, so the two agree.
///
/// # Errors
///
/// [`PrepareFailure::Repositories`] when the database of a repository the transaction needs could
/// not be opened, [`PrepareFailure::Universe`] when the databases cannot be indexed, and
/// [`PrepareFailure::Install`] when the request has no plan.
pub fn prepare_install<'a>(
    catalog: Catalog<'a>,
    targets: &'a Targets,
    candidates: &'a [&'a FilePackage],
    request: InstallRequest,
    questions: &mut dyn InstallQuestions,
    cache: &dyn PackageCache,
) -> Result<PreparedInstall<'a>, PrepareFailure> {
    let from_repositories = request.sysupgrade.is_some() || !targets.names.is_empty();
    let needed: Vec<Message> = catalog
        .unopened
        .iter()
        .filter(|repository| repository.refuses(from_repositories))
        .map(Localize::message)
        .collect();
    if !needed.is_empty() {
        return Err(PrepareFailure::Repositories(needed));
    }
    let limits = Limits::default();
    let universe = Universe::build(
        catalog.local,
        catalog.repos.iter().copied(),
        UniverseOptions::new().ignores(catalog.ignores).limits(limits).files(candidates),
    )
    .map_err(PrepareFailure::Universe)?;
    let options = solve::InstallOptions {
        needed: request.needed,
        sysupgrade: request.sysupgrade,
        explain: request.explain,
    };
    let plan = solve::plan_install(&universe, &targets.names, options, questions, cache, &limits)
        .map_err(PrepareFailure::Install)?;
    Ok(PreparedInstall {
        universe,
        plan,
        unopened: catalog.unopened,
        configs: catalog.configs,
        files: &targets.files,
        reasons: request.reasons,
        updates_system: request.sysupgrade.is_some(),
    })
}

/// A planned removal, for a frontend to show and confirm.
#[derive(Debug)]
#[non_exhaustive]
pub struct PreparedRemoval<'a> {
    /// One entry per target that is a pattern, in the order given. Show them before the
    /// outcome, whatever it is: a refusal can name a package the user never typed.
    pub expansions: Vec<Expansion>,
    /// The removal, or why there is none.
    pub outcome: Result<Removable<'a>, RemovalRefusal>,
}

/// A removal that can go ahead once the user confirms it.
#[derive(Debug)]
#[non_exhaustive]
pub struct Removable<'a> {
    /// The solved plan, and the universe it indexes. `None` under
    /// [`RemovalRequest::nodeps`], which solves nothing.
    pub solved: Option<Solved<'a>>,
    /// The name of every package removed, in step order.
    pub names: Vec<String>,
    /// The names among [`Removable::names`] that a `HoldPkg` pattern covers.
    ///
    /// pacman warns about each, then asks one question whose default is no.
    pub held: Vec<String>,
    /// What [`super::execute`] runs.
    pub transaction: TransactionPlan,
}

/// A plan, and the universe its ids index.
#[derive(Debug)]
#[non_exhaustive]
pub struct Solved<'a> {
    /// Every package the plan could involve.
    pub universe: Universe<'a>,
    /// The plan.
    pub plan: Plan,
    /// Why each package is removed, when [`RemovalRequest::explain`] asked for it.
    pub explanation: Option<PlanExplanation>,
}

/// Why a removal whose targets were expanded cannot go ahead.
#[derive(Debug)]
#[non_exhaustive]
pub enum RemovalRefusal {
    /// The solver refused the removal.
    Planned(RemovalFailure),
    /// Under [`RemovalRequest::nodeps`], a target names no installed package.
    Named(NamedRemovalFailure),
    /// The plan could not become a transaction.
    Transaction(crate::Error),
}

impl RemovalRefusal {
    /// What a frontend shows for this refusal. See [`Refusal`].
    #[must_use]
    pub fn refusal(&self) -> Refusal {
        match self {
            // The solver gives this failure only when `-c` was not asked for.
            Self::Planned(RemovalFailure::WouldBreakSystem(diagnosis)) => {
                Refusal { cascade: true, ..Refusal::diagnosed(diagnosis) }
            }
            Self::Planned(failure) => Refusal::new(failure.message()),
            Self::Named(failure) => Refusal::new(failure.message()),
            Self::Transaction(error) => Refusal::new(error.message()),
        }
    }
}

/// Plans removing `targets`, as `piko remove` does.
///
/// The universe is built from the local database alone. A removal never selects a repository
/// package, and requiring a repository database would make a removal fail in a chroot that has
/// none.
///
/// `hold_pkg` is `HoldPkg`. It refuses nothing here: [`Removable::held`] names what it covers,
/// and the frontend asks.
///
/// # Errors
///
/// [`PrepareFailure::Universe`] when the local database cannot be indexed, and
/// [`PrepareFailure::Expansion`] when a pattern target cannot be expanded.
pub fn prepare_removal<'a>(
    local: &'a LocalDatabase,
    targets: &[String],
    request: RemovalRequest,
    hold_pkg: &[String],
) -> Result<PreparedRemoval<'a>, PrepareFailure> {
    let limits = Limits::default();

    if request.nodeps {
        let named =
            solve::named_removal(local, targets, &limits).map_err(PrepareFailure::Expansion)?;
        let outcome = named.outcome.map_err(RemovalRefusal::Named).map(|entries| {
            // The names the database holds, not the ones typed. A target may be a
            // `%PROVIDES%`-style string that is not the package's own name.
            let names: Vec<String> =
                entries.iter().map(|entry| entry.name_str().to_owned()).collect();
            Removable {
                solved: None,
                held: held(&names, hold_pkg),
                names,
                transaction: TransactionPlan::removal(entries, request.no_save),
            }
        });
        return Ok(PreparedRemoval { expansions: named.expansions, outcome });
    }

    let universe = Universe::build(
        local,
        std::iter::empty::<(DbUsage, &RepoDatabase)>(),
        UniverseOptions::new().limits(limits),
    )
    .map_err(PrepareFailure::Universe)?;
    let options = solve::RemovalOptions {
        recursive: request.recursive,
        cascade: request.cascade,
        explain: request.explain,
    };
    let removal = solve::plan_removal(local, &universe, targets, options, &limits)
        .map_err(PrepareFailure::Expansion)?;
    let explanation = removal.explanation;
    let outcome = match removal.outcome {
        Err(failure) => Err(RemovalRefusal::Planned(failure)),
        Ok(plan) => match TransactionPlan::from_removal(&universe, &plan, request.no_save) {
            Err(error) => Err(RemovalRefusal::Transaction(error)),
            Ok(transaction) => {
                // The solved removal set, so a `-c` cascade that reaches a held package
                // without naming it is caught.
                let names = solve::removal_names(&universe, &plan);
                let transaction = if request.recursive {
                    transaction.sweeping(&universe, &plan)
                } else {
                    transaction
                };
                Ok(Removable {
                    held: held(&names, hold_pkg),
                    names,
                    solved: Some(Solved { universe, plan, explanation }),
                    transaction,
                })
            }
        },
    };
    Ok(PreparedRemoval { expansions: removal.expansions, outcome })
}

/// The names among `names` that one of `hold_pkg`'s patterns covers, in order.
///
/// This is pacman's rule, not libalpm's. `piko_db::resolve::PatternList` is libalpm's
/// `_alpm_fnmatch_patterns` (`util.c:1528`): it scans backwards, and a leading `!` inverts the
/// match. pacman's `HoldPkg` check is `alpm_list_find(config->holdpkg, name, fnmatch_cmp)`
/// (`remove.c:137`), and `fnmatch_cmp` is a bare `fnmatch(pattern, string, 0)` (`remove.c:33`):
/// a forward scan with no sigil handling at all.
///
/// The difference is reachable. `HoldPkg = !foo` holds a package literally named `!foo` under
/// pacman's rule, and holds nothing under libalpm's. That is an odd thing to write. But the
/// direction it fails in is the dangerous one: `PatternList` would decide a held package is not
/// held.
///
/// Only the scan differs. Whether one pattern covers one name is [`piko_db::glob::matches`],
/// which `PatternList` calls too. That shared rule is glibc's `fnmatch` grammar, which pacman's
/// check calls.
#[must_use]
pub fn held(names: &[String], hold_pkg: &[String]) -> Vec<String> {
    names.iter().filter(|name| is_held(name, hold_pkg)).cloned().collect()
}

/// Whether one of `hold_pkg`'s patterns covers `name`. See [`held`].
fn is_held(name: &str, hold_pkg: &[String]) -> bool {
    hold_pkg.iter().any(|pattern| piko_db::glob::matches(pattern, name))
}

#[cfg(test)]
#[expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a failing assertion in a test should abort it loudly"
)]
mod tests {
    use piko_db::fixture::{PackageSpec, Scenario};
    use piko_db::resolve::PatternList;

    use super::*;

    fn patterns(entries: &[&str]) -> Vec<String> {
        entries.iter().map(|entry| (*entry).to_owned()).collect()
    }

    /// The overwhelmingly common shape: `HoldPkg = pacman glibc`, plain names.
    #[test]
    fn a_plain_name_is_matched_exactly() {
        let held = patterns(&["pacman", "glibc"]);
        assert!(is_held("pacman", &held));
        assert!(is_held("glibc", &held));
        assert!(!is_held("pacman-contrib", &held), "a prefix is not a match");
        assert!(!is_held("libglibc", &held), "a suffix is not a match");
        assert!(!is_held("pacman", &[]), "an empty list holds nothing");
    }

    /// `pacman.conf(5)` documents `HoldPkg` as taking shell globs, and `fnmatch_cmp`
    /// (`remove.c:33`) is what implements it.
    #[test]
    fn a_glob_pattern_is_matched_as_a_glob() {
        let held = patterns(&["linux*"]);
        assert!(is_held("linux", &held));
        assert!(is_held("linux-firmware", &held));
        assert!(!is_held("util-linux", &held));
    }

    /// The whole reason [`is_held`] exists instead of a `piko_db::resolve::PatternList`:
    /// pacman's `HoldPkg` check is a bare `fnmatch`, with no `!` inversion. `PatternList` would
    /// read this entry as "everything except `foo`" and answer `false`, deciding a held package
    /// is not held. That is the dangerous direction.
    #[test]
    fn a_leading_bang_is_a_literal_character_not_an_inversion() {
        let held = patterns(&["!foo"]);
        assert!(is_held("!foo", &held), "pacman's fnmatch matches it literally");
        assert!(!is_held("foo", &held), "and it does not hold `foo` itself");
        assert!(
            !PatternList::new(held).matches("!foo"),
            "the libalpm rule really does disagree here; if this ever starts passing, \
             `is_held` may be collapsible into `PatternList`"
        );
    }

    /// Two entries where the later one overrides the earlier under libalpm's
    /// backwards-with-inversion scan. pacman's forward `alpm_list_find` has no such rule, so
    /// the earlier entry still holds.
    #[test]
    fn a_later_entry_does_not_override_an_earlier_one() {
        let held = patterns(&["glibc", "!glibc"]);
        assert!(is_held("glibc", &held));
        assert!(
            !PatternList::new(held).matches("glibc"),
            "under libalpm's scan the later `!glibc` wins, which is the rule `is_held` refuses"
        );
    }

    /// A `[` with no closing `]` is an ordinary character, as `fnmatch` reads it, so it must not
    /// swallow every name.
    #[test]
    fn an_unclosed_bracket_is_an_ordinary_character() {
        let held = patterns(&["foo[bar"]);
        assert!(is_held("foo[bar", &held));
        assert!(!is_held("foob", &held));
        assert!(!is_held("anything-else", &held));
    }

    /// A dependency installs before the package that needs it, and only the named target is
    /// explicit.
    #[test]
    fn an_install_is_planned_with_its_dependency_first() {
        let scenario = Scenario::new()
            .repo(
                "core",
                [
                    PackageSpec::new("foo", "1.0-1").depends(["bar"]),
                    PackageSpec::new("bar", "1.0-1"),
                ],
            )
            .build();
        let opened: Vec<(DbUsage, &RepoDatabase)> =
            scenario.repos().iter().map(|db| (DbUsage::ALL, db)).collect();
        let configs: Vec<RepositoryConfig> =
            opened.iter().map(|(_, db)| RepositoryConfig::new(db.name().clone())).collect();
        let ignores = IgnoreList::default();
        let catalog = Catalog {
            local: scenario.local(),
            repos: &opened,
            unopened: &[],
            ignores: &ignores,
            configs: &configs,
        };
        let targets = Targets { names: vec!["foo".to_owned()], files: Vec::new() };
        let candidates = targets.candidates();

        let prepared = prepare_install(
            catalog,
            &targets,
            &candidates,
            InstallRequest::default(),
            &mut NoQuestions,
            &solve::NoCache,
        )
        .unwrap();

        let names: Vec<String> = prepared
            .plan
            .plan
            .steps()
            .iter()
            .filter_map(|step| match step {
                solve::Step::Install { candidate, .. } => {
                    Some(prepared.universe.get(*candidate).unwrap().name().to_string())
                }
                _ => None,
            })
            .collect();
        assert_eq!(names, ["bar", "foo"]);
        assert_eq!(prepared.plan.explicit.len(), 1);
    }

    /// What preparing an install says when `extra` could not be opened, for the reason `error`.
    fn without_extra(
        error: piko_db::Error,
        usage: DbUsage,
        names: &[&str],
        sysupgrade: Option<bool>,
    ) -> Result<usize, Refusal> {
        let scenario = Scenario::new().repo("core", [PackageSpec::new("foo", "1.0-1")]).build();
        let opened: Vec<(DbUsage, &RepoDatabase)> =
            scenario.repos().iter().map(|db| (DbUsage::ALL, db)).collect();
        let name = piko_db::repo::RepoName::parse("extra").unwrap();
        let unopened = [UnopenedRepository { name, usage, error }];
        let ignores = IgnoreList::default();
        let catalog = Catalog {
            local: scenario.local(),
            repos: &opened,
            unopened: &unopened,
            ignores: &ignores,
            configs: &[],
        };
        let targets = Targets { names: patterns(names), files: Vec::new() };
        let candidates = targets.candidates();
        let request = InstallRequest { sysupgrade, ..InstallRequest::default() };
        prepare_install(catalog, &targets, &candidates, request, &mut NoQuestions, &solve::NoCache)
            .map(|prepared| prepared.unopened.len())
            .map_err(|failure| failure.refusal())
    }

    fn missing() -> piko_db::Error {
        piko_db::Error::Io {
            path: "/var/lib/pacman/sync/extra.db".into(),
            action: piko_db::IoAction::Open,
            source: std::io::ErrorKind::NotFound.into(),
        }
    }

    fn refused() -> piko_db::Error {
        piko_db::Error::ArchiveRefused { source: "the signature is invalid".into() }
    }

    /// A transaction refuses when the database of a repository it needs cannot be opened, as
    /// libalpm's `_alpm_sync_prepare` does. An upgrade that went on would leave out the packages of
    /// that repository and answer that nothing is to do.
    #[test]
    fn a_repository_that_cannot_be_opened_refuses_the_transaction() {
        for error in [missing, refused] {
            for (names, sysupgrade) in [(&["foo"][..], None), (&[], Some(false))] {
                let refusal = without_extra(error(), DbUsage::ALL, names, sysupgrade).unwrap_err();
                assert_eq!(refusal.summary.id(), "txn-repositories-unopened");
                let facts: Vec<&str> = refusal.facts.iter().map(Message::id).collect();
                assert_eq!(facts, ["txn-repository-unopened"]);
                let remedies: Vec<&str> = refusal.remedies.iter().map(Message::id).collect();
                assert_eq!(remedies, ["txn-remedy-refresh"]);
            }
        }
    }

    /// Package files alone take nothing from a repository, so one that was never downloaded is
    /// only named. A database that is there and cannot be used refuses them too.
    #[test]
    fn package_files_need_no_database_that_was_never_downloaded() {
        assert_eq!(without_extra(missing(), DbUsage::ALL, &[], None), Ok(1));
        assert!(without_extra(refused(), DbUsage::ALL, &[], None).is_err());
    }

    /// A repository that is only searched supplies no package, so its database refuses nothing.
    #[test]
    fn a_repository_that_supplies_no_package_refuses_nothing() {
        for error in [missing, refused] {
            assert_eq!(without_extra(error(), DbUsage::SEARCH, &["foo"], None), Ok(1));
        }
    }

    /// Answers no question: every group whole, every provider by default.
    struct NoQuestions;

    impl InstallQuestions for NoQuestions {
        fn groups(
            &mut self,
            _universe: &Universe<'_>,
            _groups: &[solve::GroupTarget],
        ) -> Option<Vec<solve::GroupChoice>> {
            None
        }
        fn asks_providers(&self) -> bool {
            false
        }
        fn provider(
            &mut self,
            _universe: &Universe<'_>,
            question: &solve::Ambiguity,
            _relation: &str,
        ) -> solve::SolvableId {
            *question.providers.first().unwrap()
        }
    }

    fn installed(specs: impl IntoIterator<Item = PackageSpec>) -> piko_db::fixture::BuiltScenario {
        specs.into_iter().fold(Scenario::new(), Scenario::installed).build()
    }

    /// A removal names what it takes away, and which of those `HoldPkg` covers: a `-c`
    /// cascade that reaches a held package without naming it included.
    #[test]
    fn a_cascade_that_reaches_a_held_package_names_it() {
        let scenario = installed([
            PackageSpec::new("base", "1.0-1"),
            PackageSpec::new("pacman", "1.0-1").depends(["base"]),
        ]);
        let request = RemovalRequest { cascade: true, ..RemovalRequest::default() };

        let prepared = prepare_removal(
            scenario.local(),
            &patterns(&["base"]),
            request,
            &patterns(&["pacman"]),
        )
        .unwrap();

        let removable = prepared.outcome.unwrap();
        let mut names = removable.names.clone();
        names.sort();
        assert_eq!(names, ["base", "pacman"]);
        assert_eq!(removable.held, ["pacman"]);
        assert!(removable.solved.is_some());
        assert_eq!(removable.transaction.steps().len(), 2);
    }

    /// Without `-c`, a removal that would break a dependent is refused, and the refusal comes
    /// back as an outcome, beside the expansions.
    #[test]
    fn a_removal_that_breaks_a_dependent_is_refused() {
        let scenario = installed([
            PackageSpec::new("base", "1.0-1"),
            PackageSpec::new("pacman", "1.0-1").depends(["base"]),
        ]);

        let prepared =
            prepare_removal(scenario.local(), &patterns(&["base"]), RemovalRequest::default(), &[])
                .unwrap();

        assert!(matches!(
            prepared.outcome,
            Err(RemovalRefusal::Planned(RemovalFailure::WouldBreakSystem(_)))
        ));
    }

    /// A refusal the solver diagnosed is its shape, its facts and its remedies, each a message.
    #[test]
    fn a_diagnosed_refusal_carries_its_facts_and_remedies() {
        let scenario = installed([
            PackageSpec::new("base", "1.0-1"),
            PackageSpec::new("pacman", "1.0-1").depends(["base"]),
        ]);

        let prepared =
            prepare_removal(scenario.local(), &patterns(&["base"]), RemovalRequest::default(), &[])
                .unwrap();

        let Err(refusal) = prepared.outcome else { panic!("the removal was not refused") };
        let refusal = refusal.refusal();
        assert_eq!(refusal.summary.id(), "solve-shape-removal");
        assert!(!refusal.facts.is_empty());
        assert!(refusal.facts.iter().all(|fact| fact.id().starts_with("solve-fact-")));
        assert!(refusal.remedies.iter().all(|remedy| remedy.id().starts_with("solve-remedy-")));
    }

    /// A removal that installed packages refuse offers `-c`, and `-c` plans it with them. A
    /// refusal of another kind offers nothing.
    #[test]
    fn a_removal_its_dependents_refuse_offers_cascade() {
        let scenario = installed([
            PackageSpec::new("lib", "1.0-1"),
            PackageSpec::new("app", "1.0-1").depends(["lib"]),
        ]);
        let targets = patterns(&["lib"]);

        let prepared =
            prepare_removal(scenario.local(), &targets, RemovalRequest::default(), &[]).unwrap();
        let Err(refusal) = prepared.outcome else { panic!("the removal was not refused") };
        assert!(refusal.refusal().cascade);

        let request = RemovalRequest { cascade: true, ..RemovalRequest::default() };
        let prepared = prepare_removal(scenario.local(), &targets, request, &[]).unwrap();
        let Ok(removable) = prepared.outcome else { panic!("the cascade was refused") };
        let mut names = removable.names;
        names.sort();
        assert_eq!(names, ["app", "lib"]);

        let prepared = prepare_removal(
            scenario.local(),
            &patterns(&["absent"]),
            RemovalRequest::default(),
            &[],
        )
        .unwrap();
        let Err(refusal) = prepared.outcome else { panic!("the removal was not refused") };
        assert!(!refusal.refusal().cascade);
    }

    /// `--nodeps` solves nothing, and still names what `HoldPkg` covers.
    #[test]
    fn nodeps_solves_nothing_and_still_checks_hold_pkg() {
        let scenario = installed([
            PackageSpec::new("base", "1.0-1"),
            PackageSpec::new("pacman", "1.0-1").depends(["base"]),
        ]);
        let request = RemovalRequest { nodeps: true, ..RemovalRequest::default() };

        let prepared =
            prepare_removal(scenario.local(), &patterns(&["base"]), request, &patterns(&["base"]))
                .unwrap();

        let removable = prepared.outcome.unwrap();
        assert!(removable.solved.is_none());
        assert_eq!(removable.names, ["base"]);
        assert_eq!(removable.held, ["base"]);

        let missing =
            prepare_removal(scenario.local(), &patterns(&["nothing"]), request, &[]).unwrap();
        assert!(matches!(missing.outcome, Err(RemovalRefusal::Named(_))));
    }
}
