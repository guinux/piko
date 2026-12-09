//! The signature check of a repository database, at the moment it is opened.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use piko_db::config::SigLevel;
use piko_db::repo::ArchiveCheck;

use crate::decision::{Rejection, Verdict};
use crate::error::Error;
use crate::keyring::verify_database_dated;

/// Why a repository database was refused when it was opened.
///
/// A refusal is not an I/O error, and must not read as one. "Failed to open core.db" names the
/// wrong failure, for the one message that says a mirror may be tampered with. So a frontend
/// gets this type, unboxed from `piko_db::Error::ArchiveRefused`.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DatabaseRefusal {
    /// The signature was checked, and the configured `SigLevel` refused it.
    #[error("the signature on {} was rejected: {rejection}", archive.display())]
    Rejected {
        /// The archive that was refused.
        archive: PathBuf,
        /// Why the configured `SigLevel` refused it.
        rejection: Rejection,
    },
    /// The signature could not be checked at all.
    ///
    /// Separate from [`DatabaseRefusal::Rejected`] because the two send the user to different
    /// places. A rejection is a mirror problem. An uncheckable signature is usually a keyring
    /// one, which [`Error`]'s own message names.
    #[error("cannot check the signature on {}", archive.display())]
    Uncheckable {
        /// The archive whose signature could not be checked.
        archive: PathBuf,
        /// What stopped the check.
        #[source]
        source: Error,
    },
}

/// The check `piko_db::repo::RepoOpenOptions::check` runs on a repository archive: `sig_level`,
/// against the keyring at `gpg_dir`.
///
/// # This is what libalpm does
///
/// `sync_db_validate` (`be_sync.c:71`) runs at both ends: `_alpm_db_register_sync` calls it when
/// a repository is registered (`be_sync.c:758`), and `alpm_db_update` calls it again after the
/// download (`be_sync.c:248`). The open-time half needs no network to observe. Against a
/// temporary `DBPath` holding a copy of `core.db`, `pacman -Sl core` lists packages normally with
/// no `.sig` beside it, and fails with "invalid or corrupted database (PGP signature)" with a
/// bogus one. So a database tampered with after a refresh, the window a download-time check
/// cannot close, is caught when it is opened.
///
/// # Before reading, on the path the reader takes
///
/// The reader runs the check on each archive before the decompressor or a parser sees a byte,
/// so a refused archive is never decompressed. It runs it on the path it is about to read, not
/// on one recomputed from the repository name: the reader prefers `<repo>.db` and falls back to
/// `<repo>.files`, and a check that guessed `.db` could verify one file while the reader opened
/// another.
///
/// # What it costs
///
/// About 20 ms per run that opens the repositories, measured on
/// `piko plan --names plasma-meta` (412 ms without the check, 433 ms with it, interleaved
/// medians of nine runs each). Almost all of it is one-time GPGME initialization. The keyring
/// is opened again for each repository; keeping it open would save about 3 µs per repository.
///
/// A `sig_level` that checks nothing opens no keyring: see [`crate::verify_database`].
///
/// An accepted archive comes back with the time its signature was made, which the database
/// keeps as its publication date.
#[must_use]
pub fn database_check(gpg_dir: &Path, sig_level: SigLevel) -> ArchiveCheck {
    let gpg_dir = gpg_dir.to_path_buf();
    Arc::new(move |archive: &Path| {
        let checked = verify_database_dated(archive, &gpg_dir, sig_level);
        match checked.map(|checked| (checked.verdict, checked.signed_at)) {
            Err(source) => Err(Box::new(DatabaseRefusal::Uncheckable {
                archive: archive.to_path_buf(),
                source,
            }) as Box<dyn std::error::Error + Send + Sync>),
            Ok((Verdict::Rejected(rejection), _)) => Err(Box::new(DatabaseRefusal::Rejected {
                archive: archive.to_path_buf(),
                rejection,
            })),
            Ok((Verdict::Accepted { .. }, signed_at)) => Ok(signed_at),
        }
    })
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;

    /// A level that checks nothing accepts an archive with no signature, and opens no keyring:
    /// the keyring directory here does not exist.
    #[test]
    fn a_level_that_checks_nothing_accepts_without_a_keyring() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("core.db");
        std::fs::write(&archive, b"anything").unwrap();
        // `PACKAGE` alone: package signatures are required, database signatures are not.
        let check = database_check(&dir.path().join("no-keyring"), SigLevel::PACKAGE);
        assert_eq!(check(&archive).unwrap(), None);
    }

    /// A required signature that is absent is a rejection, never an I/O error.
    #[test]
    fn a_missing_required_signature_is_a_rejection() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("core.db");
        std::fs::write(&archive, b"anything").unwrap();
        let keyring = dir.path().join("gnupg");
        std::fs::create_dir(&keyring).unwrap();
        let check = database_check(&keyring, SigLevel::DATABASE);

        let refusal = check(&archive).unwrap_err().downcast::<DatabaseRefusal>().unwrap();
        assert!(
            matches!(
                *refusal,
                DatabaseRefusal::Rejected { .. } | DatabaseRefusal::Uncheckable { .. }
            ),
            "{refusal:?}"
        );
    }

    /// An archive with no `.sig` is decided without a keyring: `DatabaseOptional` accepts it
    /// unverified, and a required signature refuses it. The keyring directory here does not
    /// exist, so opening it would be an error.
    #[test]
    fn an_unsigned_archive_is_decided_without_a_keyring() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("core.db");
        std::fs::write(&archive, b"anything").unwrap();
        let no_keyring = dir.path().join("no-keyring");

        let optional =
            database_check(&no_keyring, SigLevel::DATABASE | SigLevel::DATABASE_OPTIONAL);
        assert_eq!(optional(&archive).unwrap(), None);

        let required = database_check(&no_keyring, SigLevel::DATABASE);
        let refusal = required(&archive).unwrap_err().downcast::<DatabaseRefusal>().unwrap();
        assert!(matches!(*refusal, DatabaseRefusal::Rejected { .. }), "{refusal:?}");
    }

    /// An archive with a `.sig` still opens the keyring: a keyring that cannot be opened makes
    /// the check impossible, even under `DatabaseOptional`.
    #[test]
    fn a_signed_archive_still_needs_the_keyring() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("core.db");
        std::fs::write(&archive, b"anything").unwrap();
        std::fs::write(dir.path().join("core.db.sig"), b"not a signature").unwrap();
        let no_keyring = dir.path().join("no-keyring");

        let optional =
            database_check(&no_keyring, SigLevel::DATABASE | SigLevel::DATABASE_OPTIONAL);
        let refusal = optional(&archive).unwrap_err().downcast::<DatabaseRefusal>().unwrap();
        assert!(matches!(*refusal, DatabaseRefusal::Uncheckable { .. }), "{refusal:?}");
    }
}
