//! What the window reads from the system: `pacman.conf`, the local database, the repository
//! databases and the transaction history.
//!
//! Everything here is read without privileges. [`System::load`] runs on a worker thread, and
//! every screen shares the result through an `Arc`: the databases are `Send + Sync` and need no
//! lock once they are open.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

use alpm_types::{FullVersion, Name, PackageRelation, RelationOrSoname};
use piko_db::config::{DbUsage, PacmanConfig};
use piko_db::local::LocalDatabase;
use piko_db::printable;
use piko_db::repo::RepoDatabase;
use piko_db::resolve::{IgnoreList, IgnoreReason, SyncRepo, SyncRepos};
use piko_db::solve::DependentsIndex;
use piko_txn::history::{self, LastRefresh, LocalZone};
use piko_txn::session::UpdateCheck;

use crate::i18n::{self, tr};
use crate::package_list::PackageKey;

/// The configuration file pacman and piko read by default.
const CONFIG_PATH: &str = "/etc/pacman.conf";

/// The local database lives in this subdirectory of the database path.
const LOCAL_DIR: &str = "local";

/// The repository databases live in this subdirectory of the database path.
const SYNC_DIR: &str = "sync";

/// What [`System::load`] gives each screen: the system, or why it could not be read.
pub(crate) type Loaded = Result<Arc<System>, String>;

/// Drops `system` on a thread of its own, once nothing else holds it.
///
/// The screens hold the system the window read last, and each lets it go when it gets the
/// next one. Whatever holds the last reference drops the databases, with every value they
/// read since: up to 60 ms for an Arch system once the screens have read it. The window gives
/// each system it replaces to this function, so that reference is the last, and the drop never
/// stops the main loop.
pub(crate) fn release(system: Arc<System>) {
    static RELEASER: OnceLock<Option<Sender<Arc<System>>>> = OnceLock::new();
    let sender = RELEASER.get_or_init(|| {
        let (sender, receiver) = mpsc::channel();
        let thread = std::thread::Builder::new().name("release".to_owned());
        thread.spawn(move || drop_when_free(&receiver)).ok().map(|_| sender)
    });
    // With no thread, the system is dropped here, as it would be with no release at all.
    if let Some(sender) = sender {
        let _ = sender.send(system);
    }
}

/// Holds each system `receiver` gives, and drops it once nothing else holds it.
fn drop_when_free(receiver: &Receiver<Arc<System>>) {
    /// How long a system another holder keeps waits before the next look.
    const AGAIN: std::time::Duration = std::time::Duration::from_millis(500);
    let mut held: Vec<Arc<System>> = Vec::new();
    loop {
        let next = if held.is_empty() {
            receiver.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected)
        } else {
            receiver.recv_timeout(AGAIN)
        };
        match next {
            Ok(system) => held.push(system),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
        // A system held here alone has no other holder that could take it again.
        held.retain(|system| Arc::strong_count(system) > 1);
    }
}

/// When the files the window reads last changed, to find what another tool did since.
///
/// pacman and piko create, rename or remove an entry of the local database for each package, and
/// rename each database they download into its directory, so the dates of the two directories
/// tell. A changed install reason alone rewrites a file inside an entry, and does not show here.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Stamp(Vec<Option<SystemTime>>);

impl Stamp {
    /// The dates now, for the databases below `dbpath`. A file that is missing has none.
    pub(crate) fn of(dbpath: &Path) -> Self {
        let paths = [PathBuf::from(CONFIG_PATH), dbpath.join(LOCAL_DIR), dbpath.join(SYNC_DIR)];
        let date = |path: &PathBuf| std::fs::metadata(path).and_then(|data| data.modified()).ok();
        Self(paths.iter().map(date).collect())
    }
}

/// The number of each read a component asks for, so the result of an older read is dropped.
///
/// Two reads can run at once: the window reads the system again after a transaction, and when the
/// icon of the panel asks for the updates. A worker thread can end the older one last, and its
/// result would then replace the newer one.
#[derive(Debug, Default)]
pub(crate) struct Reads(u64);

impl Reads {
    /// Starts a read, and returns its number. Each read started before it is now old.
    pub(crate) fn start(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(1);
        self.0
    }

    /// The number of the last read started.
    pub(crate) const fn last(&self) -> u64 {
        self.0
    }

    /// Drops each read started so far: a result that comes now is old.
    pub(crate) fn forget(&mut self) {
        self.start();
    }

    /// Whether `read` is the last read started.
    pub(crate) const fn is_last(&self, read: u64) -> bool {
        self.0 == read
    }
}

/// The system as the window reads it.
#[derive(Debug)]
pub(crate) struct System {
    /// The dates of the files, taken before the first one was read.
    pub(crate) stamp: Stamp,
    /// The installed packages.
    pub(crate) local: LocalDatabase,
    /// Each repository `pacman.conf` registers, in priority order.
    pub(crate) repositories: Vec<Repository>,
    /// `IgnorePkg` and `IgnoreGroup`.
    pub(crate) ignores: IgnoreList,
    /// The `LogFile` pacman and piko append to.
    pub(crate) log_file: PathBuf,
    /// The database path, which holds the history store of piko.
    pub(crate) dbpath: PathBuf,
    /// The time zone a timestamp is shown in.
    pub(crate) zone: LocalZone,
    /// The last refresh of the repository databases, whichever tool ran it, or the last check
    /// for updates when it is later. `None` when no record dates one.
    pub(crate) last_refresh: Option<LastRefresh>,
    /// What the read went past, rendered: each directive of `pacman.conf` it did not know, each
    /// repository section it does not use, and each entry the databases could not use. Empty on
    /// a sound system. The CLI warns about the same on every command.
    pub(crate) problems: Vec<String>,
    /// What requires each installed package, read when the details first ask for it.
    dependents: OnceLock<Result<DependentsIndex, String>>,
}

/// A repository `pacman.conf` registers.
#[derive(Debug)]
pub(crate) struct Repository {
    pub(crate) name: String,
    /// How many servers `pacman.conf` lists for it.
    pub(crate) servers: usize,
    /// Its `Usage`, which says whether a transaction installs from it.
    pub(crate) usage: DbUsage,
    /// Its database, opened and checked against its `SigLevel`, or why it could not be.
    pub(crate) database: Result<RepoDatabase, String>,
    /// The database the last check for updates downloaded for the user
    /// (`piko_txn::session::UpdateCheck`), when it is newer than [`Repository::database`]. It
    /// says which updates are available, and nothing else: a transaction installs from the
    /// system's database, so every other screen shows that one.
    pub(crate) checked: Option<RepoDatabase>,
}

impl Repository {
    /// The newest database of the repository, to find the available updates in.
    pub(crate) fn newest(&self) -> Option<&RepoDatabase> {
        self.checked.as_ref().or(self.database.as_ref().ok())
    }
}

/// What the read of `config`, `local` and `repositories` went past, rendered, each database's
/// problems after its name. A problem the system's copy and the user's copy of a repository
/// share is named once.
fn problems(
    config: &PacmanConfig,
    local: &LocalDatabase,
    repositories: &[Repository],
) -> Vec<String> {
    let mut problems: Vec<String> = config.diagnostic_messages().iter().map(i18n::render).collect();
    let mut named = |database: &str, messages: Vec<piko_i18n::Message>| {
        for message in messages {
            let text =
                tr!("gui-system-problem", database = database, problem = i18n::render(&message));
            if !problems.contains(&text) {
                problems.push(text);
            }
        }
    };
    named("local", local.diagnostic_messages());
    for repository in repositories {
        let databases = repository.database.as_ref().ok().into_iter().chain(&repository.checked);
        for database in databases {
            named(&repository.name, database.diagnostic_messages());
        }
    }
    problems
}

/// The rule of [`System::unchecked`] over the name of each repository, its `Usage`, and whether a
/// database of it opened. A repository that supplies no package has no update to miss.
fn unchecked<'a>(repositories: impl Iterator<Item = (&'a str, DbUsage, bool)>) -> Vec<String> {
    let supplies = DbUsage::INSTALL.union(DbUsage::UPGRADE);
    repositories
        .filter(|(_, usage, opened)| !opened && usage.intersects(supplies))
        .map(|(name, ..)| name.to_owned())
        .collect()
}

impl System {
    /// Reads `/etc/pacman.conf`, then the databases it names.
    ///
    /// A repository that cannot be opened does not stop the others: its [`Repository`] holds
    /// the reason.
    ///
    /// # Errors
    ///
    /// The reason, in the language of the session, when `pacman.conf` or the local database
    /// cannot be read.
    pub(crate) fn load() -> Result<Self, String> {
        let config = PacmanConfig::open(CONFIG_PATH).map_err(|error| i18n::localized(&error))?;
        let dbpath = config.options.db_path.clone();
        let stamp = Stamp::of(&dbpath);
        let local =
            LocalDatabase::open(dbpath.join(LOCAL_DIR)).map_err(|error| i18n::localized(&error))?;
        let check = UpdateCheck::of_user();
        let opened = match &check {
            Some(check) => check.open_repositories(&config, &dbpath),
            None => piko_txn::session::open_repositories(&config, &dbpath)
                .into_iter()
                .map(|opening| (opening, None))
                .collect(),
        };
        let repositories: Vec<Repository> = opened
            .into_iter()
            .map(|(opening, checked)| Repository {
                checked,
                servers: config
                    .repositories
                    .iter()
                    .find(|each| each.name == opening.name)
                    .map_or(0, |each| each.servers.len()),
                name: opening.name.to_string(),
                usage: opening.usage,
                database: opening.database.map_err(|error| i18n::localized(&error)),
            })
            .collect();
        let problems = problems(&config, &local, &repositories);
        let ignores = IgnoreList::new(&config.options.ignore_pkg, &config.options.ignore_group);
        let log_file = &config.options.log_file;
        let last_refresh = match &check {
            Some(check) => check.last_refresh(log_file, &dbpath),
            None => history::last_refresh(log_file, &dbpath),
        };
        Ok(Self {
            stamp,
            local,
            repositories,
            ignores,
            log_file: config.options.log_file.clone(),
            dbpath,
            zone: LocalZone::capture(),
            last_refresh,
            problems,
            dependents: OnceLock::new(),
        })
    }

    /// The repository databases that opened, in priority order.
    pub(crate) fn databases(&self) -> impl Iterator<Item = &RepoDatabase> {
        self.repositories.iter().filter_map(|repository| repository.database.as_ref().ok())
    }

    /// The newest database of each repository, in priority order, to find the available updates
    /// in.
    pub(crate) fn newest(&self) -> impl Iterator<Item = &RepoDatabase> {
        self.repositories.iter().filter_map(Repository::newest)
    }

    /// The repositories whose updates cannot be known, because no database of theirs opened.
    pub(crate) fn unchecked(&self) -> Vec<String> {
        let repositories = self.repositories.iter();
        unchecked(
            repositories.map(|each| (each.name.as_str(), each.usage, each.newest().is_some())),
        )
    }

    /// Whether a check found a newer database than the system has. An upgrade must then refresh
    /// the system's databases first, or it would not find the updates the window shows.
    pub(crate) fn needs_refresh(&self) -> bool {
        self.repositories.iter().any(|repository| repository.checked.is_some())
    }

    /// The repository at `index` in [`System::repositories`], when its database opened.
    pub(crate) fn database(&self, index: usize) -> Option<&RepoDatabase> {
        self.repositories.get(index).and_then(|repository| repository.database.as_ref().ok())
    }

    /// What requires each installed package, or why the local database cannot be read.
    ///
    /// The index reads every installed package: 8 ms for 1300 packages whose entries are read
    /// already. It is read once for each system, so the details of each package find its
    /// dependents with a lookup.
    pub(crate) fn dependents(&self) -> Result<&DependentsIndex, &str> {
        let index = self.dependents.get_or_init(|| {
            DependentsIndex::build(&self.local).map_err(|error| i18n::localized(&error))
        });
        index.as_ref().map_err(String::as_str)
    }

    /// Which package names a transaction installs from the repositories that opened.
    pub(crate) fn installable(&self) -> Installable<'_> {
        Installable::new(
            self.repositories.iter().filter_map(|repository| {
                repository.database.as_ref().ok().map(|database| (repository.usage, database))
            }),
            self.ignores.clone(),
        )
    }
}

/// Whether an install of an installed package reinstalls it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Reinstall {
    /// The package an install of its name resolves to has the installed version.
    Offered,
    /// `pacman.conf` holds the name back: the rule that holds it.
    Held(String),
}

/// Which package names a transaction installs when the user names them.
///
/// The service resolves a named package as `piko_db::resolve::SyncRepos` does: the first
/// repository, in priority order, whose `Usage` allows an install and whose package of that
/// name `IgnorePkg` and `IgnoreGroup` do not cover. A name with no such package installs nothing,
/// so the window does not let the user mark it.
#[derive(Debug)]
pub(crate) struct Installable<'a> {
    /// The repositories, in priority order, with `IgnorePkg` and `IgnoreGroup`.
    repositories: SyncRepos<'a>,
    /// The repositories whose `Usage` allows an install, in priority order, to find why a
    /// name is held.
    installing: Vec<&'a RepoDatabase>,
    /// `IgnorePkg` and `IgnoreGroup`.
    ignores: IgnoreList,
}

impl<'a> Installable<'a> {
    /// The rule over `repositories`, each with its `Usage`, in priority order.
    pub(crate) fn new(
        repositories: impl IntoIterator<Item = (DbUsage, &'a RepoDatabase)>,
        ignores: IgnoreList,
    ) -> Self {
        let repositories: Vec<(DbUsage, &RepoDatabase)> = repositories.into_iter().collect();
        let installing = repositories
            .iter()
            .filter(|(usage, _)| usage.intersects(DbUsage::INSTALL.union(DbUsage::UPGRADE)))
            .map(|(_, database)| *database)
            .collect();
        let sync = SyncRepos::new(
            repositories.into_iter().map(|(usage, database)| SyncRepo::new(usage, database)),
        )
        .with_ignores(ignores.clone());
        Self { repositories: sync, installing, ignores }
    }

    /// Why naming `name` in an install would install nothing, or `None` when it installs a
    /// package.
    pub(crate) fn held(&self, name: &Name) -> Option<String> {
        let relation = PackageRelation::new(name.clone(), None);
        if self.repositories.find_literal_satisfier(&relation).is_some() {
            return None;
        }
        // Every copy of that name is ignored, or in a repository whose `Usage` allows no
        // install. The reason is looked up by name: `SyncRepos::ignored_satisfiers` also reads
        // `%PROVIDES%`, and scans every package of every repository for each name.
        let reason = self
            .installing
            .iter()
            .filter_map(|database| database.get(name))
            .find_map(|package| self.ignores.reason_for(package));
        Some(reason.map_or_else(|| tr!("gui-held-back-usage"), held_back))
    }

    /// Whether naming the installed package `name`, at `version`, in an install reinstalls it,
    /// as `pacman -S` does. `None` when no repository whose `Usage` allows an install has that
    /// version: a newer one is an update, and a foreign package has none.
    pub(crate) fn reinstall(&self, name: &Name, version: &FullVersion) -> Option<Reinstall> {
        let relation = PackageRelation::new(name.clone(), None);
        if let Some(found) = self.repositories.find_literal_satisfier(&relation) {
            return (found.package().version() == version).then_some(Reinstall::Offered);
        }
        let same = self
            .installing
            .iter()
            .filter_map(|database| database.get(name))
            .any(|package| package.version() == version);
        if same { self.held(name).map(Reinstall::Held) } else { None }
    }

    /// The repository package that satisfies `dependency` in `system`, for the details to show
    /// it: the one a transaction installs for it (`SyncRepos::find_satisfiers`), or else the
    /// first package of that name, which `pacman.conf` holds back.
    pub(crate) fn satisfier(
        &self,
        system: &System,
        dependency: &RelationOrSoname,
    ) -> Option<PackageKey> {
        if let Some(found) = self.repositories.find_satisfiers(dependency).into_iter().next() {
            let repository = found.repo().to_string();
            let index = system.repositories.iter().position(|each| each.name == repository)?;
            return Some(PackageKey::Repository(index, found.package().name().to_string()));
        }
        let RelationOrSoname::Relation(relation) = dependency else { return None };
        let name = relation.name.to_string();
        let index = (0..system.repositories.len()).find(|index| {
            system.database(*index).is_some_and(|database| database.get_str(&name).is_some())
        })?;
        Some(PackageKey::Repository(index, name))
    }

    /// Why an install that names `target`, an optional dependency, would install nothing, or
    /// `None` when it installs a package.
    ///
    /// A dependency is fulfilled by any package that satisfies it, so `target` is resolved as
    /// the service resolves an install target, not as [`Installable::held`] resolves a package:
    /// a package of that name, then a package whose `%PROVIDES%` names it
    /// (`SyncRepos::find_satisfiers`), then the members of a group of that name. A target
    /// that does not parse as a name is left to the service, which says why.
    pub(crate) fn held_target(&self, target: &str) -> Option<String> {
        let name: Name = target.parse().ok()?;
        let dependency = RelationOrSoname::Relation(PackageRelation::new(name, None));
        if !self.repositories.find_satisfiers(&dependency).is_empty() {
            return None;
        }
        // This scan runs only for a target no package satisfies, which is rare.
        let in_group = self.installing.iter().flat_map(|database| database.iter()).any(|package| {
            package.groups().iter().any(|group| group == target)
                && self.ignores.reason_for(package).is_none()
        });
        if in_group {
            return None;
        }
        let ignored = self.repositories.ignored_satisfiers(&dependency);
        Some(match ignored.into_iter().next() {
            Some((_, reason)) => held_back(reason),
            None => tr!("gui-held-back-missing"),
        })
    }
}

/// The text of `reason`, the rule of `pacman.conf` that holds a package back.
fn held_back(reason: IgnoreReason) -> String {
    match reason {
        IgnoreReason::Package { pattern } => {
            tr!("gui-held-back-package", pattern = printable(&pattern))
        }
        // The group is named only when the pattern does not already name it.
        IgnoreReason::Group { group, pattern } if group == pattern => {
            tr!("gui-held-back-group", pattern = printable(&pattern))
        }
        IgnoreReason::Group { group, pattern } => {
            tr!("gui-held-back-group-via", pattern = printable(&pattern), group = printable(&group))
        }
        other => tr!("gui-held-back-other", reason = printable(&other.to_string())),
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use piko_db::fixture::{PackageSpec, Scenario};

    use super::*;

    /// Only the result of the last read started is shown, whatever order the reads end in.
    #[test]
    fn only_the_last_read_is_shown() {
        let mut reads = Reads::default();
        let first = reads.start();
        let second = reads.start();
        assert!(reads.is_last(second));
        assert!(!reads.is_last(first));
        reads.forget();
        assert!(!reads.is_last(second));
    }

    /// The window reads the system again when another tool installed, removed or refreshed
    /// something, and only then.
    #[test]
    fn a_change_by_another_tool_changes_the_stamp() {
        let dir = tempfile::tempdir().unwrap();
        for database in [LOCAL_DIR, SYNC_DIR] {
            std::fs::create_dir(dir.path().join(database)).unwrap();
        }
        let old = SystemTime::now() - std::time::Duration::from_secs(60);
        for (database, entry) in [(LOCAL_DIR, "foo-1-1"), (SYNC_DIR, "core.db")] {
            let changed = dir.path().join(database);
            std::fs::File::open(&changed).unwrap().set_modified(old).unwrap();
            let before = Stamp::of(dir.path());
            assert_eq!(Stamp::of(dir.path()), before);
            std::fs::create_dir(changed.join(entry)).unwrap();
            assert_ne!(Stamp::of(dir.path()), before, "{database}");
        }
    }

    #[test]
    fn a_repository_that_supplies_packages_and_has_no_database_is_unchecked() {
        let supplies = DbUsage::INSTALL.union(DbUsage::UPGRADE);
        let repositories = [
            ("core", supplies, false),
            ("extra", supplies, true),
            ("searched", DbUsage::SEARCH, false),
        ];
        assert_eq!(unchecked(repositories.into_iter()), ["core"]);
    }

    fn name(text: &str) -> Name {
        text.parse().unwrap()
    }

    fn ignores(packages: &[&str], groups: &[&str]) -> IgnoreList {
        let list = |names: &[&str]| names.iter().map(|each| (*each).to_owned()).collect::<Vec<_>>();
        IgnoreList::new(&list(packages), &list(groups))
    }

    #[test]
    fn an_ignored_package_is_held_and_names_the_rule_that_holds_it() {
        let scenario = Scenario::new()
            .repo(
                "extra",
                [
                    PackageSpec::new("vim", "1.0.0-1"),
                    PackageSpec::new("gnome-maps", "1.0.0-1").groups(["gnome"]),
                    PackageSpec::new("nano", "1.0.0-1"),
                ],
            )
            .build();
        let repositories = scenario.repos().iter().map(|db| (DbUsage::ALL, db));
        let installable = Installable::new(repositories, ignores(&["vi*"], &["gnome"]));

        assert!(installable.held(&name("vim")).unwrap().contains("vi*"));
        assert!(installable.held(&name("gnome-maps")).unwrap().contains("gnome"));
        assert_eq!(installable.held(&name("nano")), None);
    }

    /// A group that `IgnoreGroup` covers in one repository and not in the next leaves the next
    /// one's package to install, as the service resolves the name.
    #[test]
    fn a_package_held_in_one_repository_installs_from_the_next() {
        let scenario = Scenario::new()
            .repo("core", [PackageSpec::new("vim", "1.0.0-1").groups(["editors"])])
            .repo("extra", [PackageSpec::new("vim", "1.0.0-1")])
            .build();
        let repositories = scenario.repos().iter().map(|db| (DbUsage::ALL, db));
        let installable = Installable::new(repositories, ignores(&[], &["editors"]));

        assert_eq!(installable.held(&name("vim")), None);
    }

    /// An optional dependency is fulfilled by a provider or by a group, as an install target
    /// is, and held only when nothing that is not ignored answers it.
    #[test]
    fn an_optional_dependency_is_held_only_when_nothing_answers_it() {
        let scenario = Scenario::new()
            .repo(
                "extra",
                [
                    PackageSpec::new("jre", "1.0.0-1").provides(["java-runtime"]),
                    PackageSpec::new("ghostscript", "1.0.0-1").provides(["gs-runtime"]),
                    PackageSpec::new("gimp-help", "1.0.0-1").groups(["gimp-extras"]),
                ],
            )
            .build();
        let repositories = scenario.repos().iter().map(|db| (DbUsage::ALL, db));
        let installable = Installable::new(repositories, ignores(&["ghostscript"], &[]));

        assert_eq!(installable.held_target("java-runtime"), None);
        assert_eq!(installable.held_target("gimp-extras"), None);
        assert!(installable.held_target("gs-runtime").unwrap().contains("ghostscript"));
        assert!(installable.held_target("absent").is_some());
    }

    /// An installed package is offered a reinstall only at the version a repository has, and a
    /// held one says which rule holds it.
    #[test]
    fn a_reinstall_needs_the_installed_version_in_a_repository() {
        let scenario = Scenario::new()
            .repo(
                "extra",
                [
                    PackageSpec::new("vim", "1.0.0-1"),
                    PackageSpec::new("nano", "2.0.0-1"),
                    PackageSpec::new("emacs", "1.0.0-1"),
                ],
            )
            .build();
        let repositories = scenario.repos().iter().map(|db| (DbUsage::ALL, db));
        let installable = Installable::new(repositories, ignores(&["emacs"], &[]));
        let version = |text: &str| text.parse::<FullVersion>().unwrap();

        assert_eq!(
            installable.reinstall(&name("vim"), &version("1.0.0-1")),
            Some(Reinstall::Offered)
        );
        assert_eq!(installable.reinstall(&name("nano"), &version("1.0.0-1")), None);
        assert_eq!(installable.reinstall(&name("absent"), &version("1.0.0-1")), None);
        let held = installable.reinstall(&name("emacs"), &version("1.0.0-1"));
        assert!(matches!(held, Some(Reinstall::Held(rule)) if rule.contains("emacs")));
    }

    #[test]
    fn a_repository_whose_usage_allows_no_install_holds_its_packages() {
        let scenario = Scenario::new().repo("extra", [PackageSpec::new("vim", "1.0.0-1")]).build();
        let repositories = scenario.repos().iter().map(|db| (DbUsage::SEARCH, db));
        let installable = Installable::new(repositories, IgnoreList::default());

        assert!(installable.held(&name("vim")).is_some());
    }
}
