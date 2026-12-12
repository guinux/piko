//! Opening the configured repositories, each checked against its own `SigLevel`.

use std::path::Path;

use piko_db::config::{DbUsage, PacmanConfig};
use piko_db::repo::{RepoDatabase, RepoName, RepoOpenOptions};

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
/// A repository that cannot be opened does not stop the others. pacman reports each one and
/// goes on, and so does a frontend: each [`RepositoryOpening`] says what happened to its
/// repository.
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
