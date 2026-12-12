//! The keys of the keyring, each with where its trust comes from: what a keys screen lists.
//!
//! `pacman-key --list-keys` lists every key alike. A frontend that groups them needs to know
//! which key is the keyring's own, which ones a distribution keyring trusts directly, and which
//! ones the user signed. That rule is here, so two frontends cannot group one keyring two ways.

use std::path::Path;

use crate::admin::{KeyInfo, KeyringAdmin, OwnerTrust};
use crate::error::{Error, Result};
use crate::populate::{discover_keyrings, read_side_file, trusted_fingerprint};

/// Where pacman-key and `piko key populate` read the distribution keyrings from: the
/// `<name>.gpg`, `<name>-trusted` and `<name>-revoked` files a keyring package installs.
pub const DEFAULT_KEYRINGS_DIR: &str = "/usr/share/pacman/keyrings/";

/// Where the trust of a key comes from.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Origin {
    /// The keyring's own key, with ultimate ownertrust: the key that signs the others
    /// locally. `piko key init` and `pacman-key --init` create it.
    Local,
    /// A key the `<keyring>-trusted` file of a distribution keyring names: a master key of the
    /// distribution, signed locally by `populate`.
    Vendor {
        /// The keyring name: `archlinux` for `archlinux-trusted`.
        keyring: String,
    },
    /// A key the local key signed, that no distribution keyring names: a key the user added.
    Added,
    /// Any other key: a packager key, valid through the certifications of the master keys, or
    /// a key nothing makes valid.
    Other,
}

/// One key, and where its trust comes from.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct ListedKey {
    /// The key.
    pub key: KeyInfo,
    /// Where its trust comes from.
    pub origin: Origin,
}

/// The keys an overview lists, and the problems met while reading the distribution keyrings.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct Overview {
    /// The keys, in the order GnuPG lists them.
    pub keys: Vec<ListedKey>,
    /// A trust list that could not be read. Its keys are then listed as [`Origin::Added`] or
    /// [`Origin::Other`], and the keyring itself is unchanged.
    pub problems: Vec<Error>,
}

impl KeyringAdmin {
    /// Every key of the keyring that matches one of `patterns`, each with its [`Origin`].
    ///
    /// An empty `patterns` matches every key. GnuPG does the matching, as for
    /// [`Self::find_keys`]. The origin of a key does not depend on the patterns.
    ///
    /// The distribution keyrings are the `<name>.gpg` files in `keyrings_dir`, and their
    /// `<name>-trusted` lists, read as [`Self::populate`] reads them: the directory and each
    /// file must be ones no other user could change. A list that fails is a problem of the
    /// overview, never its error, since it changes how a key is grouped and nothing else.
    ///
    /// # Errors
    ///
    /// [`Error::Gpgme`] if GnuPG cannot list the keys.
    pub fn overview(&self, keyrings_dir: &Path, patterns: &[String]) -> Result<Overview> {
        let mut problems = Vec::new();
        let vendors = vendor_fingerprints(keyrings_dir, &mut problems);
        let keys = self
            .find_keys(patterns)?
            .into_iter()
            .map(|key| {
                let origin = origin(&key, &vendors);
                ListedKey { key, origin }
            })
            .collect();
        Ok(Overview { keys, problems })
    }
}

/// The origin of `key`, given the fingerprints each distribution keyring trusts.
fn origin(key: &KeyInfo, vendors: &[(String, Vec<String>)]) -> Origin {
    if key.owner_trust == OwnerTrust::Ultimate {
        return Origin::Local;
    }
    let vendor = vendors.iter().find(|(_, fingerprints)| {
        fingerprints.iter().any(|fingerprint| fingerprint.eq_ignore_ascii_case(&key.fingerprint))
    });
    match vendor {
        Some((keyring, _)) => Origin::Vendor { keyring: keyring.clone() },
        None if key.locally_signed => Origin::Added,
        None => Origin::Other,
    }
}

/// Each distribution keyring of `keyrings_dir`, with the fingerprints its `-trusted` list
/// names. A keyring with no list trusts no key.
fn vendor_fingerprints(
    keyrings_dir: &Path,
    problems: &mut Vec<Error>,
) -> Vec<(String, Vec<String>)> {
    if let Err(source) = piko_db::fs_util::ensure_trusted_directory(keyrings_dir) {
        // No keyring package is installed: there is nothing to group by.
        if !matches!(&source, piko_db::Error::Io { source, .. }
            if source.kind() == std::io::ErrorKind::NotFound)
        {
            problems.push(Error::PopulateFile {
                path: keyrings_dir.to_path_buf(),
                reason: source.to_string(),
            });
        }
        return Vec::new();
    }
    let names = match discover_keyrings(keyrings_dir) {
        Ok(names) => names,
        Err(error) => {
            problems.push(error);
            return Vec::new();
        }
    };
    let mut vendors = Vec::new();
    for name in names {
        match read_side_file(&keyrings_dir.join(format!("{name}-trusted"))) {
            Ok(Some(contents)) => {
                let fingerprints = contents.lines().filter_map(trusted_fingerprint).collect();
                vendors.push((name, fingerprints));
            }
            Ok(None) => {}
            Err(error) => problems.push(error),
        }
    }
    vendors
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;

    fn key(fingerprint: &str, owner_trust: OwnerTrust, locally_signed: bool) -> KeyInfo {
        KeyInfo {
            fingerprint: fingerprint.to_owned(),
            user_ids: Vec::new(),
            owner_trust,
            is_disabled: false,
            is_revoked: false,
            is_expired: false,
            validity: OwnerTrust::Full,
            algorithm: String::new(),
            created: None,
            expires: None,
            locally_signed,
        }
    }

    /// The keyring's own key first, then a key a trust list names, then one the local key
    /// signed, then the rest.
    #[test]
    fn a_key_takes_the_first_origin_that_applies() {
        let vendors = vec![("archlinux".to_owned(), vec!["AAAA".to_owned(), "bbbb".to_owned()])];
        let origin_of =
            |fingerprint, trust, signed| origin(&key(fingerprint, trust, signed), &vendors);
        assert_eq!(origin_of("AAAA", OwnerTrust::Ultimate, false), Origin::Local);
        assert_eq!(
            origin_of("BBBB", OwnerTrust::Full, true),
            Origin::Vendor { keyring: "archlinux".to_owned() },
            "a fingerprint matches in either case"
        );
        assert_eq!(origin_of("CCCC", OwnerTrust::Unknown, true), Origin::Added);
        assert_eq!(origin_of("DDDD", OwnerTrust::Unknown, false), Origin::Other);
    }

    /// Only the `-trusted` list of a keyring names its master keys, and a comment or a line
    /// that is not a fingerprint names none.
    #[test]
    fn the_trust_lists_name_the_vendor_keys() {
        let dir = tempfile::tempdir().unwrap();
        let full = "A".repeat(40);
        std::fs::write(dir.path().join("vendor.gpg"), b"").unwrap();
        std::fs::write(
            dir.path().join("vendor-trusted"),
            format!("# master keys\n{full}:4:\nnot-a-key:4:\n"),
        )
        .unwrap();
        std::fs::write(dir.path().join("other.gpg"), b"").unwrap();
        let mut problems = Vec::new();
        let vendors = vendor_fingerprints(dir.path(), &mut problems);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(vendors, [("vendor".to_owned(), vec![full])]);
    }

    /// No keyrings directory groups nothing, and is not a problem.
    #[test]
    fn a_missing_keyrings_directory_is_no_problem() {
        let dir = tempfile::tempdir().unwrap();
        let mut problems = Vec::new();
        assert!(vendor_fingerprints(&dir.path().join("none"), &mut problems).is_empty());
        assert!(problems.is_empty());
    }
}
