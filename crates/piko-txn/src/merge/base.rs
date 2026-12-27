//! The common ancestor a three-way merge needs.
//!
//! It is the user's file as the package shipped it before the user changed it: a member of the build
//! that the file descends from, read out of the cache. `super::ancestor` says which version that is.
//!
//! # Why not the build before the installed one
//!
//! `pacdiff` takes `pacsort --files --reverse | sed -ne '2p'`, the second newest file of the cache.
//! That build, and the newest one below the installed version, are newer than the true ancestor when
//! a `.pacnew` waited for more than one upgrade. `diff3` then reads each change that the package made
//! before that build as a change of the user, and undoes it with no conflict. When the build ships
//! the same file as the `.pacnew`, the merge returns the user's file as it is, and looks like it
//! worked.
//!
//! # No fallback
//!
//! With no known version, or no cached build of it, there is no base: a caller falls back to a
//! two-way view, where each difference is a question. Another build would be a merge that cannot be
//! justified.

use std::{
    io::Read as _,
    path::{Component, Path, PathBuf},
};

use alpm_types::{FullVersion, Name, PackageFileName};
use piko_db::config::SigLevel;
use piko_sig::{Keyring, Policy, Verdict};

use super::ancestor::ancestor;
use crate::history::Record;
use crate::source::cached_packages;
use crate::{
    error::{Error, IoAction, Result},
    extract::{
        archive::{Flow, PackageLimits, walk_until},
        decision::EntryKind,
    },
    hash::MAX_BACKUP_BYTES,
};

/// A cached package file a three-way ancestor can be read from.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct BaseCandidate {
    /// Where the file sits.
    pub path: PathBuf,
    /// Its parsed name, so a caller can say which version it picked.
    pub file_name: PackageFileName,
}

/// A cached build that was not used as the ancestor, and why.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct RefusedBase {
    /// The package file.
    pub path: PathBuf,
    /// Why its bytes cannot reach a merge.
    pub reason: String,
}

/// What [`find_base`] found.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub struct BaseSearch {
    /// The ancestor to merge against. `None` means a two-way view.
    pub base: Option<BaseCandidate>,
    /// The builds whose signature was refused on the way to it.
    pub refused: Vec<RefusedBase>,
}

/// The ancestor a three-way merge of one pending file can use.
#[derive(Debug)]
#[non_exhaustive]
pub enum BaseContents {
    /// The history does not say which version the user's file descends from: a two-way view.
    UnknownVersion,
    /// The cache holds no accepted build of the version the user's file descends from: a two-way
    /// view.
    NoBase {
        /// The version.
        version: FullVersion,
    },
    /// The chosen build does not ship the file.
    NotShipped {
        /// The build.
        base: BaseCandidate,
    },
    /// The chosen build could not be read.
    Unreadable {
        /// The build.
        base: BaseCandidate,
        /// Why.
        error: Error,
    },
    /// The file as the chosen build ships it.
    Found {
        /// The build.
        base: BaseCandidate,
        /// The file's contents.
        contents: Vec<u8>,
    },
}

/// What [`base_contents`] found, and the builds it passed over on the way.
#[derive(Debug)]
#[non_exhaustive]
pub struct BaseLookup {
    /// The builds passed over on the way to the base, as [`BaseSearch`] lists them. Reported on every
    /// outcome.
    pub refused: Vec<RefusedBase>,
    /// The ancestor, or why there is none.
    pub contents: BaseContents,
}

/// The ancestor of `pending`, read out of the cache: the version that the user's file descends from,
/// then [`find_base`], then `extract_member`.
///
/// `records` is the whole history, as [`crate::history::read`] returns it for a default
/// [`crate::history::Query`]: a filtered one can hide the transaction that dates the file. `root` is
/// where the package is installed.
///
/// The member is `pending.target`. A failure to read the build is [`BaseContents::Unreadable`], so
/// the builds passed over on the way are still reported.
///
/// # Errors
///
/// As [`find_base`].
pub fn base_contents(
    directories: &[PathBuf],
    root: &Path,
    pending: &crate::merge::Pending,
    records: &[Record],
    limits: &BaseLimits,
    check: &BaseCheck,
) -> Result<BaseLookup> {
    let Some(version) = ancestor(pending, root, records) else {
        return Ok(BaseLookup { refused: Vec::new(), contents: BaseContents::UnknownVersion });
    };
    let search = find_base(directories, &pending.package, &version, limits, check)?;
    let contents = match search.base {
        None => BaseContents::NoBase { version },
        Some(base) => match extract_member(&base.path, &pending.target, limits) {
            Ok(Some(contents)) => BaseContents::Found { base, contents },
            Ok(None) => BaseContents::NotShipped { base },
            Err(error) => BaseContents::Unreadable { base, error },
        },
    };
    Ok(BaseLookup { refused: search.refused, contents })
}

/// How a cached build's signature is checked before its bytes can reach a merge.
///
/// A base is read out of a cache, and every cache holds whatever was downloaded into it: a
/// package fetched by URL and then refused for having no signature stays there, under the name
/// its URL gave it. Its bytes then decide which side of a three-way merge wins, in a file root
/// reads as configuration. So a base must carry a signature the keyring accepts, as a package
/// must before it is installed.
#[derive(Clone, Debug)]
pub enum BaseCheck {
    /// Check each candidate's `.sig` against `keyring`, under `policy`.
    Signed {
        /// The keyring, `GPGDir`.
        keyring: Keyring,
        /// What a signature must satisfy. Never optional: see [`BaseCheck::new`].
        policy: Policy,
    },
    /// Check nothing, because the configuration checks no package signature (`SigLevel = Never`).
    Unchecked,
}

impl BaseCheck {
    /// The check `level`, the global `SigLevel`, asks of a package file, against the keyring at
    /// `gpg_dir`.
    ///
    /// The keyring is opened only when `level` checks package signatures. `...Optional` is not
    /// honoured: a base is optional itself, so a build with no signature is passed over, and
    /// the merge falls back to a two-way view rather than to unchecked bytes.
    ///
    /// # Errors
    ///
    /// [`Error::KeyringUnusable`] if a keyring is needed and cannot be opened.
    pub fn new(level: SigLevel, gpg_dir: &Path) -> Result<Self> {
        let policy = Policy { optional: false, ..Policy::for_package(level) };
        if !policy.check {
            return Ok(Self::Unchecked);
        }
        let keyring = Keyring::open(gpg_dir)
            .map_err(|source| Error::KeyringUnusable { path: gpg_dir.to_path_buf(), source })?;
        Ok(Self::Signed { keyring, policy })
    }

    /// Why `path` cannot be a base, or `None` when it can.
    fn refusal(&self, path: &Path) -> Option<String> {
        let Self::Signed { keyring, policy } = self else { return None };
        match keyring.check(path, *policy) {
            Ok(Verdict::Accepted { .. }) => None,
            Ok(Verdict::Rejected(rejection)) => Some(rejection.to_string()),
            Err(error) => Some(error.to_string()),
        }
    }
}

/// Bounds on the cache search and on one member's extraction.
#[derive(Clone, Copy, Debug)]
pub struct BaseLimits {
    /// Largest number of entries examined per cache directory.
    pub max_cache_entries: usize,
    /// Largest member read into memory.
    pub max_member_bytes: u64,
    /// Largest number of builds whose signature is checked in one search.
    ///
    /// A check hashes the whole package. A cache holds one build of a version, or one for each
    /// architecture and directory.
    pub max_signature_checks: usize,
    /// What the archive walk itself is bounded by.
    pub package: PackageLimits,
}

impl Default for BaseLimits {
    fn default() -> Self {
        Self {
            // A real cache holds a few thousand packages. This machine's holds 1872.
            max_cache_entries: 200_000,
            max_member_bytes: MAX_BACKUP_BYTES,
            max_signature_checks: 8,
            package: PackageLimits::default(),
        }
    }
}

/// Finds the cached build of `package` at `version` that a three-way merge can use as its ancestor.
///
/// A build that `check` refuses is passed over, and named in [`BaseSearch::refused`]. No base means a
/// two-way view.
///
/// `directories` are searched in `CacheDir` order, and the first one that holds the build wins, as
/// [`crate::source::CacheDirSource`] resolves a package file. Nothing is created: this reads the
/// directories it is given, and passes over one it cannot.
///
/// A directory or a file another user could change is passed over too
/// ([`crate::source::Distrust`]), and so is a directory with an ancestor another user could
/// write ([`piko_db::fs_util::ensure_trusted_directory`]).
///
/// # Errors
///
/// This does not fail on a cache directory it cannot read. Such a directory contributes
/// nothing, the way an unparsable file name does. The signature returns a [`Result`] so a
/// future bound can refuse.
pub fn find_base(
    directories: &[PathBuf],
    package: &Name,
    version: &FullVersion,
    limits: &BaseLimits,
    check: &BaseCheck,
) -> Result<BaseSearch> {
    let candidates = cached_packages(directories, limits.max_cache_entries, |file_name| {
        file_name.name() == package && file_name.version() == version
    });
    let mut search = BaseSearch::default();
    for (path, file_name) in candidates.into_iter().take(limits.max_signature_checks) {
        match check.refusal(&path) {
            None => {
                search.base = Some(BaseCandidate { path, file_name });
                break;
            }
            Some(reason) => search.refused.push(RefusedBase { path, reason }),
        }
    }
    Ok(search)
}

/// Reads one member of a package archive into memory.
///
/// `member` is root-relative, the spelling `%BACKUP%` and the archive share. A leading `./` or
/// `/` is normalised away on both sides, so a producer that writes either is matched.
///
/// `Ok(None)` when the archive holds no such member, or holds it as something other than a
/// regular file. Both are ordinary: a package can stop shipping a file, or ship it as a
/// symlink.
///
/// The walk stops at the member, so a configuration file near the front of a large archive
/// costs only what precedes it.
///
/// # Errors
///
/// As `walk_until`, plus [`Error::PackageLimitExceeded`] if the member is larger than
/// `limits.max_member_bytes`.
pub fn extract_member(
    package: &Path,
    member: &Path,
    limits: &BaseLimits,
) -> Result<Option<Vec<u8>>> {
    let wanted = self::normalise(member);
    let mut found: Option<Vec<u8>> = None;

    walk_until(package, &limits.package, |entry, contents| {
        if self::normalise(&entry.path) != wanted {
            return Ok(Flow::Continue);
        }
        // Only a regular file has contents to merge. A directory or a link at this path means
        // the package stopped shipping a file here, which is an answer rather than a failure.
        if entry.entry != EntryKind::Other || entry.link.is_some() {
            return Ok(Flow::Stop);
        }
        if entry.size > limits.max_member_bytes {
            return Err(Error::PackageLimitExceeded {
                path: member.to_path_buf(),
                limit: crate::PackageLimit::MergeBaseSize,
                max: limits.max_member_bytes,
            });
        }

        let mut buffer = Vec::new();
        // One byte past the cap tells "exactly at the limit" from "truncated". The header's
        // size is the archive's claim, not a fact.
        contents
            .take(limits.max_member_bytes.saturating_add(1))
            .read_to_end(&mut buffer)
            .map_err(|source| Error::io(package, IoAction::Read, source))?;
        if buffer.len() as u64 > limits.max_member_bytes {
            return Err(Error::PackageLimitExceeded {
                path: member.to_path_buf(),
                limit: crate::PackageLimit::MergeBaseSize,
                max: limits.max_member_bytes,
            });
        }

        found = Some(buffer);
        Ok(Flow::Stop)
    })?;

    Ok(found)
}

/// The components of `path`, with a leading `/` or `.` dropped.
///
/// Comparing two spellings component by component matches `etc/foo.conf` against
/// `./etc/foo.conf`, which a string comparison does not.
pub(super) fn normalise(path: &Path) -> Vec<&std::ffi::OsStr> {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;

    /// A gzip-compressed tar holding one regular file per entry.
    ///
    /// Written here rather than reused from `piko_db::fixture`, because that builder leaves the
    /// uid and gid fields blank and this crate's reader reads both.
    fn gzip_tar(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (path, contents) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_mode(0o644);
            header.set_uid(0);
            header.set_gid(0);
            header.set_mtime(0);
            header.set_size(contents.len() as u64);
            header.set_cksum();
            builder.append_data(&mut header, path, *contents).unwrap();
        }
        let bytes = builder.into_inner().unwrap();
        piko_db::fixture::gzip(&bytes)
    }

    fn version(raw: &str) -> FullVersion {
        raw.parse().unwrap()
    }

    fn name(raw: &str) -> Name {
        raw.parse().unwrap()
    }

    /// A cache directory holding an empty file per name given.
    fn cache(names: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for entry in names {
            std::fs::write(dir.path().join(entry), b"not a real package").unwrap();
        }
        dir
    }

    fn base(dirs: &[PathBuf], package: &str, wanted: &str) -> Option<String> {
        find_base(
            dirs,
            &name(package),
            &version(wanted),
            &BaseLimits::default(),
            &BaseCheck::Unchecked,
        )
        .unwrap()
        .base
        .map(|candidate| candidate.file_name.to_string())
    }

    /// The newest build and the one before it are both in the cache, and neither is the ancestor.
    #[test]
    fn picks_the_build_of_the_version_it_is_given_and_no_other() {
        let dir = cache(&[
            "foo-1.0.0-1-x86_64.pkg.tar.zst",
            "foo-2.0.0-1-x86_64.pkg.tar.zst",
            "foo-3.0.0-1-x86_64.pkg.tar.zst",
        ]);
        let dirs = vec![dir.path().to_path_buf()];
        assert_eq!(
            base(&dirs, "foo", "1.0.0-1").as_deref(),
            Some("foo-1.0.0-1-x86_64.pkg.tar.zst")
        );
        assert_eq!(base(&dirs, "foo", "1.0.0-2"), None);
        assert_eq!(base(&dirs, "foo", "1:1.0.0-1"), None);
    }

    /// A `.pacnew` that waited for a second upgrade merges against the version the user started from.
    /// The build before the installed one ships the lines of the `.pacnew` already: against it, the
    /// change that the package made to `a` reads as a change of the user, and is lost.
    #[test]
    fn the_base_of_a_pacnew_that_waited_is_the_version_the_user_edited() {
        use crate::merge::{as_text, merge_lines};

        let shipped = |a: &str, z: &str| format!("a = {a}\nb\nc\nd\nz = {z}\n");
        let builds = [
            ("1.0-1", shipped("old", "1")),
            ("2.0-1", shipped("new", "1")),
            ("3.0-1", shipped("new", "2")),
        ];
        let dir = tempfile::tempdir().unwrap();
        for (version, contents) in &builds {
            let path = dir.path().join(format!("foo-{version}-any.pkg.tar.gz"));
            std::fs::write(path, gzip_tar(&[("etc/foo.conf", contents.as_bytes())])).unwrap();
        }
        let records =
            upgrades("etc/foo.conf", &[("1.0-1", "2.0-1", false), ("2.0-1", "3.0-1", true)]);
        let pending = pending_for("etc/foo.conf", "3.0-1");
        let found = base_contents(
            &[dir.path().to_path_buf()],
            Path::new("/"),
            &pending,
            &records,
            &BaseLimits::default(),
            &BaseCheck::Unchecked,
        );
        let BaseContents::Found { base, contents } = found.unwrap().contents else {
            unreachable!()
        };
        assert_eq!(base.file_name.version().to_string(), "1.0-1");
        let mine = "a = old\nb\nc\n# mine\nd\nz = 1\n";
        let merged = merge_lines(as_text(&contents), mine, &shipped("new", "2"));
        let expected = "a = new\nb\nc\n# mine\nd\nz = 2\n";
        assert_eq!(merged.resolve(&[]).as_deref(), Some(expected));
    }

    /// The bytes of an ancestor reach the merged file. So a build another user could have planted
    /// is passed over, even when no signature is checked: in a directory others can write, or as
    /// a file others can write.
    #[test]
    fn an_ancestor_another_user_could_change_is_passed_over() {
        use std::os::unix::fs::PermissionsExt as _;
        let chmod = |path: &Path, mode: u32| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };

        let shared = cache(&["foo-1.0.0-1-x86_64.pkg.tar.zst"]);
        let writable = cache(&["foo-1.0.0-1-x86_64.pkg.tar.zst"]);
        let trusted = cache(&["foo-1.0.0-1-x86_64.pkg.tar.zst"]);
        chmod(shared.path(), 0o1777);
        chmod(&writable.path().join("foo-1.0.0-1-x86_64.pkg.tar.zst"), 0o646);

        let mut dirs = vec![shared.path().to_path_buf(), writable.path().to_path_buf()];
        assert_eq!(base(&dirs, "foo", "1.0.0-1"), None);
        dirs.push(trusted.path().to_path_buf());
        assert!(base(&dirs, "foo", "1.0.0-1").is_some());
        chmod(shared.path(), 0o700);
    }

    #[test]
    fn ignores_signatures_and_unparsable_names() {
        let dir = cache(&[
            "foo-1.0.0-1-x86_64.pkg.tar.zst",
            "foo-1.0.0-1-x86_64.pkg.tar.zst.sig",
            "foo-partial.part",
            "not a package at all",
        ]);
        assert_eq!(
            base(&[dir.path().to_path_buf()], "foo", "1.0.0-1").as_deref(),
            Some("foo-1.0.0-1-x86_64.pkg.tar.zst")
        );
    }

    #[test]
    fn ignores_another_package_of_the_same_version() {
        let dir = cache(&["bar-1.0.0-1-x86_64.pkg.tar.zst"]);
        assert_eq!(base(&[dir.path().to_path_buf()], "foo", "1.0.0-1"), None);
    }

    /// The first directory keeps a version both hold. That is the order `CacheDirSource` resolves a
    /// package file in.
    #[test]
    fn the_first_directory_keeps_a_version_both_hold() {
        let first = cache(&["foo-1.0.0-1-x86_64.pkg.tar.zst"]);
        let second = cache(&["foo-1.0.0-1-x86_64.pkg.tar.zst"]);
        let dirs = vec![first.path().to_path_buf(), second.path().to_path_buf()];

        let picked = find_base(
            &dirs,
            &name("foo"),
            &version("1.0.0-1"),
            &BaseLimits::default(),
            &BaseCheck::Unchecked,
        )
        .unwrap()
        .base
        .unwrap();
        assert!(picked.path.starts_with(first.path()), "{:?}", picked.path);
    }

    #[test]
    fn a_directory_that_cannot_be_read_contributes_nothing() {
        let dir = cache(&["foo-1.0.0-1-x86_64.pkg.tar.zst"]);
        let dirs = vec![PathBuf::from("/nonexistent"), dir.path().to_path_buf()];
        assert_eq!(
            base(&dirs, "foo", "1.0.0-1").as_deref(),
            Some("foo-1.0.0-1-x86_64.pkg.tar.zst")
        );
    }

    /// A cache directory filled while it is read must not cost an unbounded walk. The bound
    /// is set to zero so the answer does not depend on the order the entries arrive in.
    #[test]
    fn the_cache_bound_stops_the_walk() {
        let dir = cache(&["foo-1.0.0-1-x86_64.pkg.tar.zst"]);
        let limits = BaseLimits { max_cache_entries: 0, ..BaseLimits::default() };
        let found = find_base(
            &[dir.path().to_path_buf()],
            &name("foo"),
            &version("1.0.0-1"),
            &limits,
            &BaseCheck::Unchecked,
        )
        .unwrap();
        assert!(found.base.is_none());
    }

    /// A keyring holding one fresh, fully trusted signing key.
    fn signing_keyring() -> tempfile::TempDir {
        use std::os::unix::fs::PermissionsExt as _;
        let home = tempfile::tempdir().unwrap();
        std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let output = std::process::Command::new("gpg")
            .arg("--homedir")
            .arg(home.path())
            .args(["--batch", "--pinentry-mode", "loopback", "--passphrase", ""])
            .args(["--quick-generate-key", "piko test <test@example.invalid>", "ed25519"])
            .args(["sign", "never"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        home
    }

    /// Writes `file.sig`, a detached signature of `file` by the key in `home`.
    fn sign(home: &Path, file: &Path) {
        let status = std::process::Command::new("gpg")
            .arg("--homedir")
            .arg(home)
            .args(["--batch", "--pinentry-mode", "loopback", "--passphrase", ""])
            .arg("--output")
            .arg(piko_sig::signature_path(file))
            .arg("--detach-sign")
            .arg(file)
            .status()
            .unwrap();
        assert!(status.success());
    }

    /// A build with no signature, or with one that does not verify, is never a base. The first one
    /// that verifies is, and the ones passed over are named.
    #[test]
    fn a_base_needs_a_signature_the_keyring_accepts() {
        const BUILD: &str = "foo-1.0.0-1-x86_64.pkg.tar.zst";
        let home = signing_keyring();
        let [replaced, unsigned, signed] = [(); 3].map(|()| cache(&[BUILD]));
        sign(home.path(), &signed.path().join(BUILD));
        // A signature over other bytes: the file was replaced after it was signed.
        sign(home.path(), &replaced.path().join(BUILD));
        std::fs::write(replaced.path().join(BUILD), b"other bytes").unwrap();

        let check = BaseCheck::new(SigLevel::PACKAGE, home.path()).unwrap();
        let dirs = [&replaced, &unsigned, &signed].map(|dir| dir.path().to_path_buf());
        let search =
            find_base(&dirs, &name("foo"), &version("1.0.0-1"), &BaseLimits::default(), &check)
                .unwrap();

        assert_eq!(search.base.unwrap().path, signed.path().join(BUILD));
        let refused: Vec<_> = search.refused.iter().map(|refused| refused.path.clone()).collect();
        assert_eq!(refused, [replaced.path().join(BUILD), unsigned.path().join(BUILD)]);
    }

    /// `PackageOptional` does not let an unsigned build through: a base is optional itself.
    #[test]
    fn an_optional_policy_still_refuses_an_unsigned_base() {
        let home = signing_keyring();
        let dir = cache(&["foo-1.0.0-1-x86_64.pkg.tar.zst"]);
        let level = SigLevel::PACKAGE.union(SigLevel::PACKAGE_OPTIONAL);
        let check = BaseCheck::new(level, home.path()).unwrap();
        let search = find_base(
            &[dir.path().to_path_buf()],
            &name("foo"),
            &version("1.0.0-1"),
            &BaseLimits::default(),
            &check,
        )
        .unwrap();
        assert!(search.base.is_none(), "{search:?}");
        assert_eq!(search.refused.len(), 1);
    }

    /// A level that checks no package signature needs no keyring at all.
    #[test]
    fn a_policy_that_checks_nothing_opens_no_keyring() {
        let check = BaseCheck::new(SigLevel::DATABASE, Path::new("/nonexistent-keyring")).unwrap();
        assert!(matches!(check, BaseCheck::Unchecked));
    }

    /// The signature checks are bounded: each one hashes a whole package.
    #[test]
    fn the_signature_checks_are_bounded() {
        const BUILD: &str = "foo-1.0.0-1-x86_64.pkg.tar.zst";
        let home = signing_keyring();
        let caches = [(); 3].map(|()| cache(&[BUILD]));
        sign(home.path(), &caches[2].path().join(BUILD));
        let check = BaseCheck::new(SigLevel::PACKAGE, home.path()).unwrap();
        let dirs = caches.each_ref().map(|dir| dir.path().to_path_buf());
        let limits = BaseLimits { max_signature_checks: 2, ..BaseLimits::default() };
        let search = find_base(&dirs, &name("foo"), &version("1.0.0-1"), &limits, &check).unwrap();
        assert!(search.base.is_none(), "{search:?}");
        assert_eq!(search.refused.len(), 2);
    }

    /// The archive spells a payload path without a leading separator. Some producers write
    /// `./etc/foo.conf` instead, and both must match the same `%BACKUP%` entry.
    #[test]
    fn finds_a_member_however_the_archive_spells_it() {
        let dir = tempfile::tempdir().unwrap();
        for (index, spelling) in ["etc/foo.conf", "./etc/foo.conf"].iter().enumerate() {
            let path = dir.path().join(format!("p{index}.tar.gz"));
            std::fs::write(&path, gzip_tar(&[(spelling, b"contents")])).unwrap();
            let found =
                extract_member(&path, Path::new("etc/foo.conf"), &BaseLimits::default()).unwrap();
            assert_eq!(found.as_deref(), Some(b"contents".as_slice()), "{spelling}");
        }
    }

    #[test]
    fn a_member_the_archive_does_not_hold_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.tar.gz");
        std::fs::write(&path, gzip_tar(&[("etc/other.conf", b"contents")])).unwrap();
        assert!(
            extract_member(&path, Path::new("etc/foo.conf"), &BaseLimits::default())
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn refuses_a_member_over_the_bound() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.tar.gz");
        std::fs::write(&path, gzip_tar(&[("etc/foo.conf", &[b'x'; 200])])).unwrap();

        let limits = BaseLimits { max_member_bytes: 10, ..BaseLimits::default() };
        let error = extract_member(&path, Path::new("etc/foo.conf"), &limits).unwrap_err();
        assert!(
            matches!(
                error,
                Error::PackageLimitExceeded { limit: crate::PackageLimit::MergeBaseSize, .. }
            ),
            "got {error:?}"
        );
    }

    /// The walk stops at the member, so what follows is never decompressed. A tail the reader
    /// would choke on proves it directly.
    #[test]
    fn stops_at_the_member_and_never_reads_the_tail() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.tar.gz");
        let mut bytes = gzip_tar(&[("etc/foo.conf", b"contents")]);
        bytes.extend_from_slice(b"this is not gzip and never will be");
        std::fs::write(&path, &bytes).unwrap();

        let found =
            extract_member(&path, Path::new("etc/foo.conf"), &BaseLimits::default()).unwrap();
        assert_eq!(found.as_deref(), Some(b"contents".as_slice()));
    }

    /// The history of upgrades of `foo` that each left `<target>.pacnew`: the version before, the
    /// version after, and whether the file took the place of an earlier one.
    fn upgrades(target: &str, steps: &[(&str, &str, bool)]) -> Vec<Record> {
        use crate::history::{LocalZone, render_timestamp, store};
        let block = |(at, (from, to, replaced)): (i64, &(&str, &str, bool))| {
            let stamp = render_timestamp(at, LocalZone::UTC);
            let over = if *replaced { format!(" {target}.pacnew") } else { String::new() };
            format!(
                "txn 1 {at}-1 {stamp}\nroot /\ndbpath /db\nupgraded foo {from} {to}\n\
                 pacnew {target}.pacnew\npacnew-replaced{over}\nend completed {stamp}\n"
            )
        };
        let text: String = (1..).zip(steps).map(block).collect();
        store::parse(&text).into_iter().map(Record::from).collect()
    }

    fn pending_for(target: &str, installed: &str) -> crate::merge::Pending {
        crate::merge::Pending {
            pacfile: PathBuf::from(format!("{target}.pacnew")),
            target: PathBuf::from(target),
            kind: crate::merge::PendingKind::Pacnew,
            package: name("foo"),
            installed_version: version(installed),
            verdict: crate::merge::Verdict::Differs,
        }
    }

    /// The outcomes a merge tells apart: the file itself, a build without the file, no cached build,
    /// and a history that dates nothing.
    #[test]
    fn base_contents_reads_the_member_out_of_the_chosen_build() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("foo-1.0.0-1-x86_64.pkg.tar.gz"),
            gzip_tar(&[("etc/foo.conf", b"ancestor")]),
        )
        .unwrap();
        let lookup = |target: &str, from: &str, records: Option<&[Record]>| {
            base_contents(
                &[dir.path().to_path_buf()],
                Path::new("/"),
                &pending_for(target, "2.0.0-1"),
                records.unwrap_or(&upgrades(target, &[(from, "2.0.0-1", false)])),
                &BaseLimits::default(),
                &BaseCheck::Unchecked,
            )
            .unwrap()
            .contents
        };

        assert!(matches!(
            lookup("etc/foo.conf", "1.0.0-1", None),
            BaseContents::Found { contents, .. } if contents == b"ancestor"
        ));
        assert!(matches!(lookup("etc/bar.conf", "1.0.0-1", None), BaseContents::NotShipped { .. }));
        assert!(matches!(
            lookup("etc/foo.conf", "1.5.0-1", None),
            BaseContents::NoBase { version } if version.to_string() == "1.5.0-1"
        ));
        assert!(matches!(
            lookup("etc/foo.conf", "1.0.0-1", Some(&[])),
            BaseContents::UnknownVersion
        ));
    }

    /// A build that cannot be read is an outcome, not an error.
    #[test]
    fn an_unreadable_base_is_reported_as_such() {
        let dir = cache(&["foo-1.0.0-1-x86_64.pkg.tar.gz"]);
        let lookup = base_contents(
            &[dir.path().to_path_buf()],
            Path::new("/"),
            &pending_for("etc/foo.conf", "2.0.0-1"),
            &upgrades("etc/foo.conf", &[("1.0.0-1", "2.0.0-1", false)]),
            &BaseLimits::default(),
            &BaseCheck::Unchecked,
        )
        .unwrap();
        assert!(matches!(lookup.contents, BaseContents::Unreadable { .. }), "{lookup:?}");
    }
}
