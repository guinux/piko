//! What the window reads from the system: `pacman.conf`, the local database, the repository
//! databases and the transaction history.
//!
//! Everything here is read without privileges. [`System::load`] runs on a worker thread, and
//! every screen shares the result through an `Arc`: the databases are `Send + Sync` and need no
//! lock once they are open.

use std::path::PathBuf;
use std::sync::Arc;

use alpm_types::{Name, PackageRelation, RelationOrSoname};
use piko_db::config::{DbUsage, PacmanConfig};
use piko_db::local::LocalDatabase;
use piko_db::printable;
use piko_db::repo::RepoDatabase;
use piko_db::resolve::{IgnoreList, IgnoreReason, SyncRepo, SyncRepos};
use piko_txn::history::LocalZone;

use crate::i18n::{self, tr};

/// The configuration file pacman and piko read by default.
const CONFIG_PATH: &str = "/etc/pacman.conf";

/// The local database lives in this subdirectory of the database path.
const LOCAL_DIR: &str = "local";

/// What [`System::load`] gives each screen: the system, or why it could not be read.
pub(crate) type Loaded = Result<Arc<System>, String>;

/// The system as the window reads it.
#[derive(Debug)]
pub(crate) struct System {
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
}

/// A repository `pacman.conf` registers.
#[derive(Debug)]
pub(crate) struct Repository {
    /// Its name.
    pub(crate) name: String,
    /// How many servers `pacman.conf` lists for it.
    pub(crate) servers: usize,
    /// Its `Usage`, which says whether a transaction installs from it.
    pub(crate) usage: DbUsage,
    /// Its database, opened and checked against its `SigLevel`, or why it could not be.
    pub(crate) database: Result<RepoDatabase, String>,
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
        let local =
            LocalDatabase::open(dbpath.join(LOCAL_DIR)).map_err(|error| i18n::localized(&error))?;
        let repositories = piko_txn::session::open_repositories(&config, &dbpath)
            .into_iter()
            .map(|opening| Repository {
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
        let ignores = IgnoreList::new(&config.options.ignore_pkg, &config.options.ignore_group);
        Ok(Self {
            local,
            repositories,
            ignores,
            log_file: config.options.log_file.clone(),
            dbpath,
            zone: LocalZone::capture(),
        })
    }

    /// The repository databases that opened, in priority order.
    pub(crate) fn databases(&self) -> impl Iterator<Item = &RepoDatabase> {
        self.repositories.iter().filter_map(|repository| repository.database.as_ref().ok())
    }

    /// The repository at `index` in [`System::repositories`], when its database opened.
    pub(crate) fn database(&self, index: usize) -> Option<&RepoDatabase> {
        self.repositories.get(index).and_then(|repository| repository.database.as_ref().ok())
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

    #[test]
    fn a_repository_whose_usage_allows_no_install_holds_its_packages() {
        let scenario = Scenario::new().repo("extra", [PackageSpec::new("vim", "1.0.0-1")]).build();
        let repositories = scenario.repos().iter().map(|db| (DbUsage::SEARCH, db));
        let installable = Installable::new(repositories, IgnoreList::default());

        assert!(installable.held(&name("vim")).is_some());
    }
}
