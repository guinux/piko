//! Opening the configured repositories, each checked against its own `SigLevel`.

use std::path::Path;

use piko_db::config::{DbUsage, PacmanConfig};
use piko_db::repo::{RepoDatabase, RepoName, RepoOpenOptions};
use piko_i18n::{Localize, Message};

use crate::error::said;

/// The directory below `DBPath` that holds the repository databases.
pub(super) const SYNC_DIR: &str = "sync";

/// One repository `pacman.conf` registers, and the result of opening it.
#[derive(Debug)]
#[non_exhaustive]
pub struct RepositoryOpening {
    /// The repository's name, from its section.
    pub name: RepoName,
    /// Its `Usage`.
    pub usage: DbUsage,
    /// The opened database, or why it could not be opened.
    ///
    /// A signature the repository's `SigLevel` refuses is `piko_db::Error::ArchiveRefused`,
    /// whose source is a [`piko_sig::DatabaseRefusal`]. Downcast it to name the refusal for
    /// what it is, rather than as a failure to read a file.
    pub database: Result<RepoDatabase, piko_db::Error>,
}

/// The configured repositories of a transaction, sorted by whether their database opened:
/// what [`super::Catalog::repos`] and [`super::Catalog::unopened`] ask for.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct RepositorySet {
    /// The opened databases, in priority order, each with its `Usage`.
    pub opened: Vec<(DbUsage, RepoDatabase)>,
    /// The repositories whose database could not be opened, in the same order.
    pub unopened: Vec<UnopenedRepository>,
}

impl RepositorySet {
    /// Sorts what [`open_repositories`] returned.
    #[must_use]
    pub fn new(openings: Vec<RepositoryOpening>) -> Self {
        let mut set = Self::default();
        for RepositoryOpening { name, usage, database } in openings {
            match database {
                Ok(database) => set.opened.push((usage, database)),
                Err(error) => set.unopened.push(UnopenedRepository { name, usage, error }),
            }
        }
        set
    }
}

/// A repository `pacman.conf` registers and whose database could not be opened.
///
/// Its message says so in one sentence, for a frontend that goes on without it.
#[derive(Debug)]
pub struct UnopenedRepository {
    /// The repository's name, from its section.
    pub name: RepoName,
    /// Its `Usage`.
    pub usage: DbUsage,
    /// Why its database could not be opened: see [`RepositoryOpening::database`].
    pub error: piko_db::Error,
}

impl Localize for UnopenedRepository {
    fn message(&self) -> Message {
        Message::new("txn-repository-unopened")
            .arg("name", self.name.to_string())
            .arg("reason", self.reason())
    }
}

impl UnopenedRepository {
    /// Whether the transaction cannot be planned without this repository. `from_repositories`
    /// says whether the transaction asks the repositories for a package.
    ///
    /// The rule is libalpm's (`_alpm_sync_prepare`, `sync.c:390`): an invalid database refuses
    /// every transaction that installs, and one that was never downloaded refuses a transaction
    /// that takes a package from a repository. Without the repository, a dependency can come from
    /// a later one, and an upgrade leaves out its packages and says that the system is up to date.
    ///
    /// Unlike libalpm, a repository whose `Usage` allows neither an install nor an upgrade
    /// refuses nothing. It cannot supply a package, and without `Sync` no refresh repairs it.
    pub(super) fn refuses(&self, from_repositories: bool) -> bool {
        self.usage.intersects(DbUsage::INSTALL.union(DbUsage::UPGRADE))
            && (from_repositories || !self.is_missing())
    }

    /// Why the database could not be opened, with the cause: the message of an error leaves it to
    /// its source, which a frontend that receives this message does not have.
    fn reason(&self) -> Message {
        let caused = |error: Message, cause: Message| {
            Message::new("txn-error-caused").arg("error", error).arg("cause", cause)
        };
        let quoted = |cause: &dyn std::error::Error| {
            Message::new("txn-error-quoted").arg("text", said(&piko_db::with_causes(cause)))
        };
        let refusal = match &self.error {
            piko_db::Error::ArchiveRefused { source } => source.downcast_ref(),
            error => {
                let cause = std::error::Error::source(error).map(quoted);
                return match cause {
                    Some(cause) => caused(error.message(), cause),
                    None => error.message(),
                };
            }
        };
        match refusal {
            Some(refusal @ piko_sig::DatabaseRefusal::Uncheckable { source, .. }) => {
                caused(refusal.message(), source.message())
            }
            Some(refusal) => refusal.message(),
            None => self.error.message(),
        }
    }

    /// Whether the database does not exist, rather than being refused or unreadable.
    fn is_missing(&self) -> bool {
        matches!(
            &self.error,
            piko_db::Error::Io { source, .. } if source.kind() == std::io::ErrorKind::NotFound
        )
    }
}

/// Opens the repository `repo` from `<dbpath>/sync`, checked against the `SigLevel`
/// `config` sets for it.
///
/// The check runs on each archive before any of it is read: the one opened, and a sibling
/// `<repo>.files` when its file lists are first asked for. So nothing reads an unverified
/// database. See [`piko_sig::database_check`].
///
/// # Errors
///
/// Whatever opening the archive refuses on, and `piko_db::Error::ArchiveRefused` when the
/// repository's `SigLevel` refuses its signature.
pub fn open_repository(
    config: &PacmanConfig,
    dbpath: &Path,
    repo: &RepoName,
) -> Result<RepoDatabase, piko_db::Error> {
    let check = piko_sig::database_check(&config.options.gpg_dir, config.database_sig_level(repo));
    RepoDatabase::open_repo_with(dbpath.join(SYNC_DIR), repo, RepoOpenOptions::new().check(check))
}

/// Opens every repository `config` registers, in priority order, each as [`open_repository`]
/// opens it.
///
/// A repository that cannot be opened does not stop the others: each [`RepositoryOpening`] says
/// what happened to its repository. A frontend that lists or searches reports it and goes on. One
/// that installs gives it to [`super::prepare_install`], which decides: see
/// [`super::Catalog::unopened`].
#[must_use]
pub fn open_repositories(config: &PacmanConfig, dbpath: &Path) -> Vec<RepositoryOpening> {
    config
        .registered_repositories()
        .map(|repo| RepositoryOpening {
            name: repo.name.clone(),
            usage: repo.usage,
            database: open_repository(config, dbpath, &repo.name),
        })
        .collect()
}

#[cfg(test)]
#[expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a failing assertion in a test should abort it loudly"
)]
mod tests {
    use super::*;

    /// Writes `text` as a `pacman.conf` beside an empty `DBPath`, and parses it.
    fn config(text: &str) -> (tempfile::TempDir, PacmanConfig) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("db/sync")).unwrap();
        let path = dir.path().join("pacman.conf");
        std::fs::write(&path, text).unwrap();
        let config = PacmanConfig::open(&path).unwrap();
        (dir, config)
    }

    /// A repository with no database on disk is reported, and the others are still tried, in
    /// the order the configuration registers them.
    #[test]
    fn a_missing_database_is_reported_and_the_others_are_tried() {
        let (dir, config) = config("[options]\n[core]\n[extra]\n");

        let opened = open_repositories(&config, &dir.path().join("db"));

        let names: Vec<&str> = opened.iter().map(|each| each.name.as_ref()).collect();
        assert_eq!(names, ["core", "extra"]);
        assert!(opened.iter().all(|each| each.database.is_err()));
    }

    /// What a frontend shows names the repository, the file and the cause. A service sends this
    /// message alone, so the cause cannot stay in the source of an error.
    #[test]
    fn the_message_of_an_unopened_repository_gives_the_cause() {
        let english =
            piko_i18n::Catalog::new(piko_i18n::Language::English, piko_i18n::Placeables::Plain);
        let said = |text: &str, database: Option<&[u8]>| {
            let (dir, config) = config(text);
            if let Some(bytes) = database {
                std::fs::write(dir.path().join("db/sync/core.db"), bytes).unwrap();
            }
            let set = RepositorySet::new(open_repositories(&config, &dir.path().join("db")));
            english.try_format(&set.unopened.first().unwrap().message()).unwrap()
        };

        let missing = said("[options]\n[core]\n", None);
        assert!(missing.contains("repository core cannot be used: failed to open"), "{missing}");
        assert!(missing.contains("sync/core.db: No such file"), "{missing}");
        let unsigned = said("[options]\nSigLevel = Required\n[core]\n", Some(b"archive"));
        assert!(unsigned.contains("is not signed"), "{unsigned}");
    }

    /// A database whose signature the repository's `SigLevel` requires and that has none is
    /// refused as a signature, before it is read: the archive here is not even a tar file.
    #[test]
    fn a_required_signature_that_is_missing_refuses_the_database() {
        let (dir, config) = config("[options]\nSigLevel = Required\n[core]\n");
        std::fs::write(dir.path().join("db/sync/core.db"), b"not an archive").unwrap();

        let error =
            open_repository(&config, &dir.path().join("db"), &RepoName::parse("core").unwrap())
                .unwrap_err();

        let piko_db::Error::ArchiveRefused { source } = error else {
            panic!("the archive was read before it was checked: {error:?}");
        };
        assert!(source.downcast::<piko_sig::DatabaseRefusal>().is_ok());
    }
}
