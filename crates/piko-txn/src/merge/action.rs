//! Carrying out a decision about one pending file.
//!
//! Every write goes through a [`Resolved`]. So the directory written in is the object that was
//! checked, never a path that resolves to it by the time the write runs. A joined path is for
//! display only.
//!
//! # The two ways a file is replaced are not the same, on purpose
//!
//! [`Action::Overwrite`] renames the pending file over the target. The target's inode is
//! replaced, so it takes the package's mode and owner. That is what the package says its
//! configuration file should be, and it is what `mv` does in `pacdiff`.
//!
//! [`Action::UseMerged`] writes the target in place. The inode survives, so the mode, the
//! owner, the ACLs, the hard links and any open descriptor all survive with it. A merged file
//! is the user's file with changes folded in, so it keeps the user's file's identity. Writing a
//! temporary and renaming it would reset the mode to the temporary's and break hard links; `cp`
//! in `pacdiff` truncates for the same reason.
//!
//! A write in place can stop half-way, and the file it stops in is the user's only copy. So the
//! merged file is first written whole beside the target, under the `.piko-merged` suffix. On a full
//! disk, that is the write that fails, and the target is untouched. When the second write fails all
//! the same, the target gets its own contents back. The copy is removed at the end of both. It
//! stays after a crash, and when the target could not be put back. The next merge of that file
//! is then refused, and names it.
//!
//! A user can take minutes to choose the lines of a merge, and another program can write either file
//! meanwhile. So a merge carries the pair it was made from, and [`apply`] refuses it when one of the
//! two files holds other bytes.

use std::path::{Path, PathBuf};

use rustix::fs::{AtFlags, Mode, OFlags};

use crate::{
    error::{Error, IoAction, Result},
    hash,
    merge::Pending,
    rootfs::{Resolved, RootDir},
};

/// What to do with one pending file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action<'a> {
    /// Leave both files where they are.
    Skip,
    /// Delete the pending file.
    Remove,
    /// Rename the pending file over the target.
    Overwrite,
    /// Write `contents` into the target, then delete the pending file.
    UseMerged {
        /// The merged bytes, as the merge program produced them.
        contents: &'a [u8],
        /// The pair they were made from, as [`read_pair`] gave it before the merge.
        read: &'a Pair,
    },
}

/// What applying an [`Action`] did.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Outcome {
    /// Nothing was touched.
    Skipped,
    /// The pending file was deleted.
    Removed {
        /// The file that is gone.
        pacfile: PathBuf,
    },
    /// The pending file is now the target.
    Overwritten {
        /// The file that now holds the package's version.
        target: PathBuf,
        /// The pending file that is gone.
        pacfile: PathBuf,
    },
    /// The target was rewritten and the pending file deleted.
    Merged {
        /// The file that now holds the merged bytes.
        target: PathBuf,
        /// The pending file that is gone.
        pacfile: PathBuf,
    },
}

/// Carries out `action` on `pending`.
///
/// # Errors
///
/// [`Error::ProtectedFile`] for [`Action::Overwrite`] and [`Action::UseMerged`] when
/// [`Pending::is_protected`], [`Error::UnsafeArchivePath`] or [`Error::PathEscapesRoot`] if a path
/// does not resolve inside the root, and [`Error::Io`] if a rename, a removal or a write fails:
/// the target then holds what it held. [`Error::PairChanged`] for an [`Action::UseMerged`] made from
/// other bytes than the two files hold now: nothing is written. [`Error::MergeCutShort`] if a merge
/// damaged the target.
pub fn apply(root: &RootDir, pending: &Pending, action: Action<'_>) -> Result<Outcome> {
    // Refused here and not only left out of a menu, so no frontend can forget the rule.
    if matches!(action, Action::Overwrite | Action::UseMerged { .. }) && pending.is_protected() {
        return Err(Error::ProtectedFile { path: pending.target.clone() });
    }
    match action {
        Action::Skip => Ok(Outcome::Skipped),
        Action::Remove => {
            let resolved = root.resolve_parent(&pending.target)?;
            let pacname = self::pacname(pending)?;
            rustix::fs::unlinkat(resolved.dir(), &pacname, AtFlags::empty())
                .map_err(|source| Error::io(&pending.pacfile, IoAction::Remove, source.into()))?;
            Ok(Outcome::Removed { pacfile: pending.pacfile.clone() })
        }
        Action::Overwrite => {
            let resolved = root.resolve_parent(&pending.target)?;
            let pacname = self::pacname(pending)?;
            rustix::fs::renameat(resolved.dir(), &pacname, resolved.dir(), resolved.name())
                .map_err(|source| Error::io(&pending.pacfile, IoAction::Rename, source.into()))?;
            Ok(Outcome::Overwritten {
                target: pending.target.clone(),
                pacfile: pending.pacfile.clone(),
            })
        }
        Action::UseMerged { contents, read } => {
            use std::io::Write as _;
            let resolved = root.resolve_parent(&pending.target)?;
            let pacname = self::pacname(pending)?;
            let pacfile = hash::contents_at(resolved.dir(), &pacname, hash::MAX_BACKUP_BYTES)?;
            if pacfile != read.pacfile {
                return Err(Error::PairChanged { path: pending.pacfile.clone() });
            }
            self::write_merged(&resolved, &pending.target, read.target.as_deref(), |file| {
                file.write_all(contents)
            })?;
            rustix::fs::unlinkat(resolved.dir(), &pacname, AtFlags::empty())
                .map_err(|source| Error::io(&pending.pacfile, IoAction::Remove, source.into()))?;
            Ok(Outcome::Merged { target: pending.target.clone(), pacfile: pending.pacfile.clone() })
        }
    }
}

/// Whether the pending file holds the target's bytes, read now rather than taken from a scan.
///
/// A viewer can have edited either file since the scan. A caller that asks again after running
/// one learns whether the pair has become a pair [`remove_if_identical`] may delete. `false`
/// when either file is gone.
///
/// # Errors
///
/// As [`remove_if_identical`].
pub fn is_identical(root: &RootDir, pending: &Pending, max: u64) -> Result<bool> {
    let resolved = root.resolve_parent(&pending.target)?;
    let pacname = self::pacname(pending)?;
    Ok(hash::same_contents_at(resolved.dir(), resolved.name(), &pacname, max)? == Some(true))
}

/// The two files of a pending pair, as [`read_pair`] read them.
///
/// A frontend that merges in another process builds it again for [`Action::UseMerged`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Pair {
    /// The installed file's bytes. `None` when it is not there.
    pub target: Option<Vec<u8>>,
    /// The pending file's bytes. `None` when it is not there any more.
    pub pacfile: Option<Vec<u8>>,
}

/// Reads both files of `pending`, each within `max` bytes, for a frontend that shows them.
///
/// Each file is opened as [`is_identical`] opens it: through the target's parent directory,
/// with no symlink followed and no FIFO opened for long. A frontend in another process, which
/// cannot read the files itself, gets the bytes the decision is about, and compares them on
/// its side.
///
/// # Errors
///
/// [`Error::UnsafeArchivePath`] or [`Error::PathEscapesRoot`] if the target does not resolve
/// inside the root, and, for either file, [`Error::Io`] if it cannot be read,
/// [`Error::UnusableSource`] if it is not a regular file, or [`Error::PackageLimitExceeded`]
/// if it is larger than `max`.
pub fn read_pair(root: &RootDir, pending: &Pending, max: u64) -> Result<Pair> {
    let resolved = root.resolve_parent(&pending.target)?;
    let pacname = self::pacname(pending)?;
    Ok(Pair {
        target: hash::contents_at(resolved.dir(), resolved.name(), max)?,
        pacfile: hash::contents_at(resolved.dir(), &pacname, max)?,
    })
}

/// Deletes the pending file, and only if it still holds the target's bytes.
///
/// [`apply`] does what it is told. This asks the question and acts on the answer through one
/// descriptor, so nothing changes between the two. It is the one act a caller performs without
/// asking the user, which is why it re-reads rather than trusting a scan's verdict.
///
/// The outcome is [`Outcome::Skipped`] when the two differ, or when either is gone.
///
/// # Errors
///
/// As [`apply`], plus whatever `hash::same_contents_at` refuses.
pub fn remove_if_identical(root: &RootDir, pending: &Pending, max: u64) -> Result<Outcome> {
    let resolved = root.resolve_parent(&pending.target)?;
    let pacname = self::pacname(pending)?;
    let same = hash::same_contents_at(resolved.dir(), resolved.name(), &pacname, max)?;
    if same != Some(true) {
        return Ok(Outcome::Skipped);
    }
    rustix::fs::unlinkat(resolved.dir(), &pacname, AtFlags::empty())
        .map_err(|source| Error::io(&pending.pacfile, IoAction::Remove, source.into()))?;
    Ok(Outcome::Removed { pacfile: pending.pacfile.clone() })
}

/// The end of the name of the copy that holds a merged file while the target is written.
const MERGED_SUFFIX: &str = ".piko-merged";

/// Writes a merged file over the file `resolved` names, keeping its inode, with `write`.
///
/// Refuses when the file does not hold `expected`, read through the descriptor that is written.
///
/// `write` is called for the copy, then for the target: see the module documentation.
///
/// `O_NOFOLLOW` is the protection: a target that has become a symlink fails here rather than
/// being followed out of the root. `O_NONBLOCK` keeps a FIFO from blocking the open.
fn write_merged(
    resolved: &Resolved,
    path: &Path,
    expected: Option<&[u8]>,
    mut write: impl FnMut(&mut std::fs::File) -> std::io::Result<()>,
) -> Result<()> {
    use std::io::{Read as _, Seek as _, Write as _};

    let flags = OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = rustix::fs::openat(
        resolved.dir(),
        resolved.name(),
        flags | OFlags::RDWR | OFlags::NONBLOCK,
        Mode::empty(),
    )
    .map_err(|source| Error::io(path, IoAction::Open, source.into()))?;

    let stat = rustix::fs::fstat(&fd)
        .map_err(|source| Error::io(path, IoAction::Metadata, source.into()))?;
    if rustix::fs::FileType::from_raw_mode(stat.st_mode) != rustix::fs::FileType::RegularFile {
        return Err(Error::UnusableSource {
            path: path.to_path_buf(),
            reason: "not a regular file".to_owned(),
        });
    }
    let mut target = std::fs::File::from(fd);
    let mut old = Vec::new();
    let max = hash::MAX_BACKUP_BYTES;
    (&mut target)
        .take(max.saturating_add(1))
        .read_to_end(&mut old)
        .map_err(|source| Error::io(path, IoAction::Read, source))?;
    if old.len() as u64 > max {
        // It could not be put back.
        return Err(hash::too_large(resolved.name(), max));
    }
    if Some(old.as_slice()) != expected {
        return Err(Error::PairChanged { path: path.to_path_buf() });
    }

    let mut name = resolved.name().to_os_string();
    name.push(MERGED_SUFFIX);
    let copy = path.with_file_name(&name);
    let remove = || {
        let _ = rustix::fs::unlinkat(resolved.dir(), &name, AtFlags::empty());
    };
    // `O_EXCL`, so the copy that a crash left is never lost. It can be the only whole file.
    rustix::fs::openat(
        resolved.dir(),
        &name,
        flags | OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL,
        Mode::from_raw_mode(0o600),
    )
    .map_err(|source| Error::io(&copy, IoAction::Create, source.into()))
    .and_then(|fd| {
        let mut file = std::fs::File::from(fd);
        write(&mut file).and_then(|()| file.sync_all()).map_err(|source| {
            remove();
            Error::io(&copy, IoAction::Write, source)
        })
    })?;

    let mut replace = |write: &mut dyn FnMut(&mut std::fs::File) -> std::io::Result<()>| {
        target.rewind()?;
        target.set_len(0)?;
        write(&mut target)?;
        target.sync_all()
    };
    if let Err(source) = replace(&mut write) {
        let error = Error::io(path, IoAction::Write, source);
        if replace(&mut |file| file.write_all(&old)).is_err() {
            return Err(Error::MergeCutShort {
                path: path.to_path_buf(),
                copy,
                error: Box::new(error),
            });
        }
        remove();
        return Err(error);
    }
    remove();
    Ok(())
}

/// The pending file's own name, beside its target in the same directory.
///
/// Built from the target's final component rather than from [`Pending::pacfile`]. Every action
/// resolves the target's parent, so deriving the name here is what keeps the name and the
/// descriptor naming one directory. It also means a target that does not resolve inside the
/// root refuses every action, including the removal of the file beside it.
fn pacname(pending: &Pending) -> Result<std::ffi::OsString> {
    let name = pending.target.file_name().ok_or_else(|| Error::UnsafeArchivePath {
        path: pending.target.clone(),
        reason: crate::rootfs::UnsafePath::Empty,
    })?;
    let mut pacname = name.to_os_string();
    pacname.push(pending.kind.suffix());
    Ok(pacname)
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;
    use crate::merge::{PendingKind, Verdict};

    /// A root holding `etc/foo.conf` and `etc/foo.conf.pacnew` with the contents given.
    fn root(target: &[u8], pacfile: &[u8]) -> (tempfile::TempDir, RootDir) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("etc")).unwrap();
        std::fs::write(dir.path().join("etc/foo.conf"), target).unwrap();
        std::fs::write(dir.path().join("etc/foo.conf.pacnew"), pacfile).unwrap();
        let root = RootDir::open(dir.path()).unwrap();
        (dir, root)
    }

    fn pending() -> Pending {
        Pending {
            pacfile: PathBuf::from("etc/foo.conf.pacnew"),
            target: PathBuf::from("etc/foo.conf"),
            kind: PendingKind::Pacnew,
            package: "foo".parse().unwrap(),
            installed_version: "1.0.0-1".parse().unwrap(),
            verdict: Verdict::Differs,
        }
    }

    fn pair(target: &[u8], pacfile: &[u8]) -> Pair {
        Pair { target: Some(target.to_vec()), pacfile: Some(pacfile.to_vec()) }
    }

    #[test]
    fn is_identical_reads_the_pair_now() {
        let (dir, root) = root(b"same", b"same");
        assert!(is_identical(&root, &pending(), 1024).unwrap());

        std::fs::write(dir.path().join("etc/foo.conf.pacnew"), b"edited").unwrap();
        assert!(!is_identical(&root, &pending(), 1024).unwrap());

        std::fs::remove_file(dir.path().join("etc/foo.conf.pacnew")).unwrap();
        assert!(!is_identical(&root, &pending(), 1024).unwrap(), "a missing file is not the same");
    }

    #[test]
    fn read_pair_reads_both_files_within_the_bound() {
        let (dir, root) = root(b"mine", b"theirs");
        let pair = read_pair(&root, &pending(), 1024).unwrap();
        assert_eq!(pair.target.as_deref(), Some(&b"mine"[..]));
        assert_eq!(pair.pacfile.as_deref(), Some(&b"theirs"[..]));

        let err = read_pair(&root, &pending(), 4).unwrap_err();
        assert!(matches!(err, Error::PackageLimitExceeded { .. }), "got {err:?}");

        std::fs::remove_file(dir.path().join("etc/foo.conf")).unwrap();
        let pair = read_pair(&root, &pending(), 1024).unwrap();
        assert_eq!((pair.target, pair.pacfile.as_deref()), (None, Some(&b"theirs"[..])));
    }

    #[test]
    fn read_pair_does_not_follow_a_symlinked_pacfile() {
        let (dir, root) = root(b"mine", b"theirs");
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret"), b"secret").unwrap();
        let pacfile = dir.path().join("etc/foo.conf.pacnew");
        std::fs::remove_file(&pacfile).unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret"), &pacfile).unwrap();
        assert!(read_pair(&root, &pending(), 1024).is_err());
    }

    #[test]
    fn skip_touches_nothing() {
        let (dir, root) = root(b"mine", b"theirs");
        assert_eq!(apply(&root, &pending(), Action::Skip).unwrap(), Outcome::Skipped);
        assert!(dir.path().join("etc/foo.conf").exists());
        assert!(dir.path().join("etc/foo.conf.pacnew").exists());
    }

    #[test]
    fn remove_deletes_only_the_pending_file() {
        let (dir, root) = root(b"mine", b"theirs");
        let outcome = apply(&root, &pending(), Action::Remove).unwrap();

        assert!(matches!(outcome, Outcome::Removed { .. }), "got {outcome:?}");
        assert!(!dir.path().join("etc/foo.conf.pacnew").exists());
        assert_eq!(std::fs::read(dir.path().join("etc/foo.conf")).unwrap(), b"mine");
    }

    #[test]
    fn overwrite_moves_the_pending_file_into_place() {
        let (dir, root) = root(b"mine", b"theirs");
        let outcome = apply(&root, &pending(), Action::Overwrite).unwrap();

        assert!(matches!(outcome, Outcome::Overwritten { .. }), "got {outcome:?}");
        assert!(!dir.path().join("etc/foo.conf.pacnew").exists());
        assert_eq!(std::fs::read(dir.path().join("etc/foo.conf")).unwrap(), b"theirs");
    }

    /// The accounts, the mounts and the encrypted volumes of a system are in no package. Neither
    /// the package's copy nor a merge is written over them, and the pending file can be removed.
    #[test]
    fn a_protected_file_is_never_written() {
        for name in
            ["passwd", "shadow", "group", "gshadow", "subuid", "subgid", "fstab", "crypttab"]
        {
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join("etc").join(name);
            let pacnew = dir.path().join("etc").join(format!("{name}.pacnew"));
            std::fs::create_dir_all(dir.path().join("etc")).unwrap();
            std::fs::write(&target, b"mine").unwrap();
            std::fs::write(&pacnew, b"theirs").unwrap();
            let root = RootDir::open(dir.path()).unwrap();
            let protected = Pending {
                pacfile: PathBuf::from(format!("etc/{name}.pacnew")),
                target: PathBuf::from(format!("etc/{name}")),
                ..pending()
            };

            let read = Pair { target: None, pacfile: None };
            let merge = Action::UseMerged { contents: b"merged", read: &read };
            for action in [Action::Overwrite, merge] {
                let err = apply(&root, &protected, action).unwrap_err();
                assert!(matches!(err, Error::ProtectedFile { .. }), "{name}: {err:?}");
            }
            assert_eq!(std::fs::read(&target).unwrap(), b"mine", "{name}");
            assert!(pacnew.exists(), "{name}");

            apply(&root, &protected, Action::Remove).unwrap();
            assert!(!pacnew.exists(), "{name}");
            assert_eq!(std::fs::read(&target).unwrap(), b"mine", "{name}");
        }
    }

    /// Only the exact paths are protected, however `%BACKUP%` spells them.
    #[test]
    fn a_protected_file_is_known_by_its_whole_path() {
        let protected =
            |target: &str| Pending { target: PathBuf::from(target), ..pending() }.is_protected();
        assert!(protected("etc/passwd"));
        assert!(protected("./etc//passwd"));
        assert!(!protected("etc/foo.conf"));
        assert!(!protected("etc/foo/passwd"));
        assert!(!protected("etc/passwd.conf"));
        assert!(!protected("passwd"));
    }

    /// The merged file is the user's file with changes folded in, so it keeps the user's
    /// file's identity: the same inode, and with it the mode, the owner and any hard link.
    #[test]
    fn use_merged_rewrites_the_target_in_place() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

        let (dir, root) = root(b"mine", b"theirs");
        let target = dir.path().join("etc/foo.conf");
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
        let before = std::fs::metadata(&target).unwrap();

        let read = pair(b"mine", b"theirs");
        let merge = Action::UseMerged { contents: b"merged", read: &read };
        let outcome = apply(&root, &pending(), merge).unwrap();

        assert!(matches!(outcome, Outcome::Merged { .. }), "got {outcome:?}");
        assert_eq!(std::fs::read(&target).unwrap(), b"merged");
        assert!(!dir.path().join("etc/foo.conf.pacnew").exists());
        let after = std::fs::metadata(&target).unwrap();
        assert_eq!(after.ino(), before.ino(), "the inode must survive");
        assert_eq!(after.permissions().mode() & 0o777, 0o600);
    }

    /// Another program can write either file while the user chooses the lines of the merge. The merge
    /// would undo that change, or delete a `.pacnew` that nobody has seen.
    #[test]
    fn a_merge_of_a_pair_that_changed_since_writes_nothing() {
        for changed in ["etc/foo.conf", "etc/foo.conf.pacnew"] {
            let (dir, root) = root(b"mine", b"theirs");
            let read = read_pair(&root, &pending(), 1024).unwrap();
            std::fs::write(dir.path().join(changed), b"written meanwhile").unwrap();

            let merge = Action::UseMerged { contents: b"merged", read: &read };
            let failed = apply(&root, &pending(), merge);

            assert!(
                matches!(&failed, Err(Error::PairChanged { path }) if path == Path::new(changed)),
                "{failed:?}"
            );
            assert_eq!(std::fs::read(dir.path().join(changed)).unwrap(), b"written meanwhile");
            assert_eq!(std::fs::read_dir(dir.path().join("etc")).unwrap().count(), 2);
        }
    }

    /// The target is written only once the merged file is whole beside it, and gets its own
    /// contents back when that write fails.
    #[test]
    fn a_merge_that_cannot_be_written_keeps_the_user_s_file() {
        use std::io::Write as _;

        let (dir, root) = root(b"mine", b"theirs");
        let names = || std::fs::read_dir(dir.path().join("etc")).unwrap().count();
        let target = Path::new("etc/foo.conf");
        let resolved = root.resolve_parent(target).unwrap();

        // The first write is the copy's, and the second one the target's.
        for fails_at in [1, 2] {
            let mut writes = 0;
            let failed = write_merged(&resolved, target, Some(b"mine"), |file| {
                writes += 1;
                file.write_all(b"mer")?;
                if writes == fails_at {
                    Err(std::io::ErrorKind::StorageFull.into())
                } else {
                    Ok(())
                }
            });
            assert!(matches!(failed, Err(Error::Io { .. })), "{failed:?}");
            assert_eq!(writes, fails_at);
            assert_eq!(std::fs::read(dir.path().join(target)).unwrap(), b"mine");
            assert_eq!(names(), 2, "a copy was left");
        }
    }

    /// The copy that a crash left can hold the only whole file. It stops the next merge.
    #[test]
    fn a_merged_copy_left_by_a_crash_is_kept() {
        let (dir, root) = root(b"mi", b"theirs");
        let copy = dir.path().join("etc/foo.conf.piko-merged");
        std::fs::write(&copy, b"merged").unwrap();

        let read = pair(b"mi", b"theirs");
        let failed =
            apply(&root, &pending(), Action::UseMerged { contents: b"other", read: &read });
        assert!(
            matches!(&failed, Err(Error::Io { path, .. }) if path.ends_with("foo.conf.piko-merged")),
            "{failed:?}"
        );
        assert_eq!(std::fs::read(&copy).unwrap(), b"merged");
        assert_eq!(std::fs::read(dir.path().join("etc/foo.conf")).unwrap(), b"mi");
    }

    /// A target that has become a symlink must fail rather than be followed out of the root.
    #[test]
    fn use_merged_refuses_a_symlinked_target() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret");
        std::fs::write(&secret, b"secret").unwrap();
        std::fs::create_dir_all(dir.path().join("etc")).unwrap();
        std::os::unix::fs::symlink(&secret, dir.path().join("etc/foo.conf")).unwrap();
        std::fs::write(dir.path().join("etc/foo.conf.pacnew"), b"theirs").unwrap();
        let root = RootDir::open(dir.path()).unwrap();

        let read = pair(b"secret", b"theirs");
        let merge = Action::UseMerged { contents: b"merged", read: &read };
        assert!(matches!(apply(&root, &pending(), merge), Err(Error::Io { .. })));
        assert_eq!(std::fs::read(&secret).unwrap(), b"secret");
    }

    #[test]
    fn a_path_that_escapes_the_root_is_refused() {
        let (_dir, root) = root(b"mine", b"theirs");
        let escaping = Pending { target: PathBuf::from("../outside.conf"), ..pending() };
        assert!(apply(&root, &escaping, Action::Remove).is_err());
        assert!(apply(&root, &escaping, Action::Overwrite).is_err());
    }

    #[test]
    fn removes_a_pending_file_that_still_matches() {
        let (dir, root) = root(b"same", b"same");
        let outcome =
            remove_if_identical(&root, &pending(), crate::hash::MAX_BACKUP_BYTES).unwrap();

        assert!(matches!(outcome, Outcome::Removed { .. }), "got {outcome:?}");
        assert!(!dir.path().join("etc/foo.conf.pacnew").exists());
    }

    /// A scan's verdict is a snapshot. This is the one act taken without asking the user, so
    /// it asks the question again through the descriptor it acts on.
    #[test]
    fn keeps_a_pending_file_that_changed_since_the_scan() {
        let (dir, root) = root(b"same", b"changed after the scan");
        let outcome =
            remove_if_identical(&root, &pending(), crate::hash::MAX_BACKUP_BYTES).unwrap();

        assert_eq!(outcome, Outcome::Skipped);
        assert!(dir.path().join("etc/foo.conf.pacnew").exists());
    }

    #[test]
    fn keeps_a_pending_file_whose_target_is_gone() {
        let (dir, root) = root(b"same", b"same");
        std::fs::remove_file(dir.path().join("etc/foo.conf")).unwrap();

        let outcome =
            remove_if_identical(&root, &pending(), crate::hash::MAX_BACKUP_BYTES).unwrap();
        assert_eq!(outcome, Outcome::Skipped);
        assert!(dir.path().join("etc/foo.conf.pacnew").exists());
    }
}
