//! The stash: a copy of each file a transaction destroys that no package holds.
//!
//! Two options destroy such a file. `--overwrite` puts a packaged file in the place of one that
//! is already there, and `--nosave` deletes an edited configuration file. Every other file that a
//! transaction replaces or removes is in a package, and an undo installs that package again. So
//! an undo needs only these copies to bring a file back.
//!
//! # Format
//!
//! `<dbpath>/piko-stash/<transaction id>.tar`, one archive for each transaction that destroyed a
//! file. It holds the files with their owner, mode, modification time and extended attributes, and
//! the directories above them. It is read and written back by the code that extracts a package,
//! so a restored file goes through the same checks. The directory is private (`0700`): a copy can
//! be of a file that only root can read.
//!
//! An ACL is not kept. Under an ACL, the group bits of a mode are its mask, and can be wider than
//! what the group has. A file with one comes back with no access for its group.
//!
//! # Limits
//!
//! [`MAX_ARCHIVES`] transactions and [`MAX_BYTES`] in total. The oldest archives go first.
//!
//! # It never stops a transaction
//!
//! A file that cannot be copied is a [`Problem`]. The user asked for the transaction, and the copy
//! is a convenience. The copies are made before the first step, all at once, and take no space
//! that the transaction needs.

use std::collections::{BTreeSet, HashSet};
use std::io::Read;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};

use rustix::fs::{AtFlags, FileType, Mode, OFlags};

use piko_i18n::Message;

use crate::error::{IoAction, Result};
use crate::extract::apply::accepted;
use crate::extract::archive::{self, Link, LinkKind, Member, PackageLimits};
use crate::extract::decision::{Disposition, EntryKind, Existing};
use crate::extract::{Ownership, apply};
use crate::install::Filesystems;
use crate::rootfs::{Resolved, RootDir};

/// The name of the stash, inside the database path.
pub(crate) const STASH_DIR: &str = "piko-stash";

/// How many transactions the stash keeps the files of.
pub const MAX_ARCHIVES: usize = 10;

/// How many bytes the stash holds in total.
pub const MAX_BYTES: u64 = 256 * 1024 * 1024;

/// What the archive adds to each file: its header, its padding, and the headers of a long name
/// and of its attributes.
const PER_FILE: u64 = 4 * 1024;

/// How many bytes of copies are made whatever the transaction needs.
///
/// `CheckSpace` leaves 20 MiB free, or 5% of a small filesystem.
const ALWAYS_FITS: u64 = 10 * 1024 * 1024;

/// The largest number of entries read in the stash directory.
const MAX_ENTRIES: usize = 10_000;

/// The mode bits of the group.
const GROUP_BITS: u32 = 0o070;

/// Something the stash could not do. The transaction goes on.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum Problem {
    /// No copy of a file is kept, so an undo cannot bring it back.
    #[error("no copy of {} is kept: {reason}", piko_db::printable_path(path))]
    NotKept {
        /// The file, relative to the root.
        path: PathBuf,
        /// Why.
        reason: NotKept,
    },
    /// No copy of any file is kept, because the archive could not be written.
    #[error(
        "no copy is kept of the files this transaction overwrites or deletes: {}",
        piko_db::printable(reason)
    )]
    NotWritten {
        /// What the system answered.
        reason: String,
    },
    /// An undo left a file in its archive, because the user can have put another file at its path.
    #[error(
        "{} was not restored, because another file is there; its copy is in {}",
        piko_db::printable_path(path),
        piko_db::printable_path(archive)
    )]
    Occupied {
        /// The file, relative to the root.
        path: PathBuf,
        /// The archive that holds its copy.
        archive: PathBuf,
    },
    /// An undo could not write a file back.
    #[error(
        "{} was not restored: {}; its copy is in {}",
        piko_db::printable_path(path),
        piko_db::printable(reason),
        piko_db::printable_path(archive)
    )]
    NotRestored {
        /// The file, relative to the root.
        path: PathBuf,
        /// What the system answered.
        reason: String,
        /// The archive that holds its copy.
        archive: PathBuf,
    },
    /// An undo could not read an archive to its end.
    #[error(
        "cannot read the kept files in {}: {}",
        piko_db::printable_path(archive),
        piko_db::printable(reason)
    )]
    Unreadable {
        /// The archive.
        archive: PathBuf,
        /// Why.
        reason: String,
    },
}

/// Why no copy of a file is kept.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum NotKept {
    /// The files of this transaction are larger together than [`MAX_BYTES`].
    #[error("the copies would take more than {} MiB", MAX_BYTES / (1024 * 1024))]
    TooLarge,
    /// The copy could take the space the transaction needs.
    #[error("there is not enough free space")]
    NoSpace,
    /// It is a device, a socket or a FIFO.
    #[error("it is not a regular file or a symbolic link")]
    SpecialFile,
    /// It could not be read.
    #[error("{}", piko_db::printable(.0))]
    Unusable(String),
}

/// The files a transaction is about to destroy, and which of them are copied.
#[derive(Clone, Debug, Default)]
pub(crate) struct Selection {
    /// Every file the transaction destroys, relative to the root.
    pub(crate) destroyed: BTreeSet<PathBuf>,
    /// The files to copy.
    chosen: BTreeSet<PathBuf>,
    /// Why each other file is not copied.
    pub(crate) problems: Vec<Problem>,
}

/// Chooses which of the `destroyed` files are copied.
///
/// `installs` is how many bytes the transaction writes. The filesystem of `dbpath` must keep that
/// much free after the copies, unless they are small ([`ALWAYS_FITS`]).
pub(crate) fn select(
    root: &RootDir,
    dbpath: &Path,
    destroyed: BTreeSet<PathBuf>,
    installs: u64,
) -> Selection {
    let mut selection = Selection { destroyed, ..Selection::default() };
    if selection.destroyed.is_empty() {
        return selection;
    }
    let free = rustix::fs::statvfs(dbpath)
        .map_or(0, |stats| stats.f_bavail.saturating_mul(stats.f_frsize));
    let small = ALWAYS_FITS.min(free / 20);
    let spare = free.saturating_sub(installs).saturating_sub(ALWAYS_FITS);
    let mut total = 0_u64;
    for path in &selection.destroyed {
        let refused = match self::size_of(root, path) {
            Ok(size) => {
                let with = total.saturating_add(size).saturating_add(PER_FILE);
                if with > MAX_BYTES {
                    NotKept::TooLarge
                } else if with > small && with > spare {
                    NotKept::NoSpace
                } else {
                    total = with;
                    selection.chosen.insert(path.clone());
                    continue;
                }
            }
            Err(reason) => reason,
        };
        selection.problems.push(Problem::NotKept { path: path.clone(), reason: refused });
    }
    selection
}

/// The size of what is at `path`, if it is something the stash can hold.
fn size_of(root: &RootDir, path: &Path) -> std::result::Result<u64, NotKept> {
    let unusable = |error: String| NotKept::Unusable(error);
    let resolved =
        root.resolve_parent(path).map_err(|error| unusable(piko_db::with_causes(&error)))?;
    let stat = rustix::fs::statat(resolved.dir(), resolved.name(), AtFlags::SYMLINK_NOFOLLOW)
        .map_err(|error| unusable(std::io::Error::from(error).to_string()))?;
    match FileType::from_raw_mode(stat.st_mode) {
        FileType::RegularFile => Ok(u64::try_from(stat.st_size).unwrap_or(u64::MAX)),
        FileType::Symlink => Ok(0),
        _ => Err(NotKept::SpecialFile),
    }
}

impl Selection {
    /// Copies the chosen files into the archive of the transaction `id`, and deletes the oldest
    /// archives past the limits.
    ///
    /// Returns the files copied. Each other one is added to `problems`.
    pub(crate) fn write(
        &self,
        root: &RootDir,
        dbpath: &Path,
        id: &str,
        problems: &mut Vec<Problem>,
    ) -> Vec<PathBuf> {
        if self.chosen.is_empty() {
            return Vec::new();
        }
        let mut refused = Vec::new();
        match self.write_archive(root, dbpath, id, &mut refused) {
            Ok(kept) => {
                problems.append(&mut refused);
                self::prune(dbpath);
                kept
            }
            Err(error) => {
                problems.push(Problem::NotWritten { reason: piko_db::with_causes(&error) });
                Vec::new()
            }
        }
    }

    fn write_archive(
        &self,
        root: &RootDir,
        dbpath: &Path,
        id: &str,
        refused: &mut Vec<Problem>,
    ) -> std::io::Result<Vec<PathBuf>> {
        let destination = self::archive_path(dbpath, id)
            .ok_or_else(|| std::io::Error::other("the transaction has no usable id"))?;
        self::create_directory(&dbpath.join(STASH_DIR))?;
        if piko_db::fs_util::exists_no_follow(&destination) {
            return Err(std::io::ErrorKind::AlreadyExists.into());
        }
        let file =
            piko_db_write::AtomicFile::create(&destination).map_err(std::io::Error::other)?;
        let mut builder = tar::Builder::new(file);
        let mut directories = BTreeSet::new();
        let mut kept = Vec::new();
        for path in &self.chosen {
            // Whatever fails before the header of the file is written leaves the archive whole.
            let source = match Source::open(root, path) {
                Ok(source) => source,
                Err(error) => {
                    let reason = NotKept::Unusable(piko_db::with_causes(&error));
                    refused.push(Problem::NotKept { path: path.clone(), reason });
                    continue;
                }
            };
            self::append_parents(&mut builder, root, path, &mut directories)?;
            source.append(&mut builder, path)?;
            kept.push(path.clone());
        }
        if kept.is_empty() {
            return Ok(kept);
        }
        builder.into_inner()?.commit().map_err(std::io::Error::other)?;
        Ok(kept)
    }
}

/// A file to copy, open, with everything its header needs already read.
struct Source {
    header: tar::Header,
    contents: Contents,
    /// Its extended attributes, as PAX records.
    attributes: Vec<(String, Vec<u8>)>,
}

enum Contents {
    File(std::fs::File, u64),
    Link(std::ffi::CString),
}

impl Source {
    /// Opens the file at `path`, following no link.
    fn open(root: &RootDir, path: &Path) -> std::io::Result<Self> {
        let resolved = root.resolve_parent(path).map_err(std::io::Error::other)?;
        let (dir, name) = (resolved.dir(), resolved.name());
        let stat = rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if FileType::from_raw_mode(stat.st_mode) == FileType::Symlink {
            let target = rustix::fs::readlinkat(dir, name, Vec::new())?;
            let header = self::header(&stat, tar::EntryType::Symlink, 0);
            return Ok(Self { header, contents: Contents::Link(target), attributes: Vec::new() });
        }
        // `O_NONBLOCK`, because the file can be a FIFO since the `lstat` above.
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let fd = rustix::fs::openat(dir, name, flags, Mode::empty())?;
        let stat = rustix::fs::fstat(&fd)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
            return Err(std::io::Error::other(NotKept::SpecialFile));
        }
        let size = u64::try_from(stat.st_size).unwrap_or(u64::MAX);
        let mut header = self::header(&stat, tar::EntryType::Regular, size);
        let names = self::attribute_names(&fd)?;
        if names.iter().any(|name| name == "system.posix_acl_access") {
            header.set_mode(stat.st_mode & 0o7777 & !GROUP_BITS);
        }
        let mut attributes = Vec::new();
        for name in names.iter().filter(|name| accepted(name)) {
            attributes.push(self::attribute(&fd, name)?);
        }
        Ok(Self { header, contents: Contents::File(std::fs::File::from(fd), size), attributes })
    }

    /// Writes the file into `builder` as `path`.
    fn append<W: std::io::Write>(
        mut self,
        builder: &mut tar::Builder<W>,
        path: &Path,
    ) -> std::io::Result<()> {
        if !self.attributes.is_empty() {
            let records = self.attributes.iter().map(|(key, value)| (key.as_str(), &value[..]));
            builder.append_pax_extensions(records)?;
        }
        match self.contents {
            // A file that shrinks while it is copied must not shift the members after it.
            Contents::File(file, size) => builder.append_data(
                &mut self.header,
                path,
                Whole { inner: file.take(size), remaining: size },
            ),
            Contents::Link(target) => {
                // `append_link` rewrites a target such as `./foo`. The header holds one of 100
                // bytes as it is.
                if self.header.set_link_name_literal(target.as_bytes()).is_ok() {
                    return builder.append_data(&mut self.header, path, std::io::empty());
                }
                use std::os::unix::ffi::OsStrExt as _;
                let target = std::ffi::OsStr::from_bytes(target.as_bytes());
                builder.append_link(&mut self.header, path, target)
            }
        }
    }
}

/// A reader that fails when it ends before the size announced.
struct Whole<R> {
    inner: R,
    remaining: u64,
}

impl<R: Read> Read for Whole<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buffer)?;
        if read == 0 && self.remaining > 0 && !buffer.is_empty() {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        self.remaining = self.remaining.saturating_sub(u64::try_from(read).unwrap_or(u64::MAX));
        Ok(read)
    }
}

fn header(stat: &rustix::fs::Stat, kind: tar::EntryType, size: u64) -> tar::Header {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(kind);
    header.set_mode(stat.st_mode & 0o7777);
    header.set_uid(stat.st_uid.into());
    header.set_gid(stat.st_gid.into());
    header.set_mtime(u64::try_from(stat.st_mtime).unwrap_or(0));
    header.set_size(size);
    header
}

/// The names of the extended attributes of `fd`. Empty on a filesystem that has none.
fn attribute_names(fd: &impl AsFd) -> std::io::Result<Vec<std::ffi::OsString>> {
    use std::os::unix::ffi::OsStrExt as _;

    let mut buffer = vec![0_u8; 64 * 1024];
    let length = match rustix::fs::flistxattr(fd, &mut buffer) {
        Ok(length) => length,
        Err(rustix::io::Errno::NOTSUP) => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    Ok(buffer
        .get(..length)
        .unwrap_or_default()
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .map(|name| std::ffi::OsStr::from_bytes(name).to_os_string())
        .collect())
}

/// One extended attribute, as the PAX record that [`archive`] reads.
fn attribute(fd: &impl AsFd, name: &std::ffi::OsStr) -> std::io::Result<(String, Vec<u8>)> {
    use base64::Engine as _;
    use std::os::unix::ffi::OsStrExt as _;

    let mut value = vec![0_u8; 64 * 1024];
    let length = rustix::fs::fgetxattr(fd, name, &mut value)?;
    value.truncate(length);
    let mut key = String::from("LIBARCHIVE.xattr.");
    for byte in name.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-') {
            key.push(char::from(*byte));
        } else {
            key.push_str(&format!("%{byte:02X}"));
        }
    }
    Ok((key, base64::engine::general_purpose::STANDARD_NO_PAD.encode(&value).into_bytes()))
}

/// Writes each directory above `path` that is not in `written` yet.
///
/// The removal of a package deletes a directory that becomes empty, and the file in it can be the
/// one to bring back.
fn append_parents<W: std::io::Write>(
    builder: &mut tar::Builder<W>,
    root: &RootDir,
    path: &Path,
    written: &mut BTreeSet<PathBuf>,
) -> std::io::Result<()> {
    let mut parents: Vec<&Path> =
        path.ancestors().skip(1).filter(|parent| !parent.as_os_str().is_empty()).collect();
    parents.reverse();
    for parent in parents {
        if !written.insert(parent.to_path_buf()) {
            continue;
        }
        let resolved = root.resolve_parent(parent).map_err(std::io::Error::other)?;
        let stat = rustix::fs::statat(resolved.dir(), resolved.name(), AtFlags::SYMLINK_NOFOLLOW)?;
        let mut header = self::header(&stat, tar::EntryType::Directory, 0);
        builder.append_data(&mut header, parent, std::io::empty())?;
    }
    Ok(())
}

/// Creates the stash directory, private to its owner.
fn create_directory(directory: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};

    match std::fs::DirBuilder::new().mode(0o700).create(directory) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            if !std::fs::symlink_metadata(directory)?.is_dir() {
                return Err(error);
            }
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))?;
        }
        Err(error) => return Err(error),
    }
    piko_db::fs_util::ensure_trusted_directory(directory).map_err(std::io::Error::other)
}

/// `message` with the first of `files` in `paths`, joined onto `root`, and how many follow in `more`.
///
/// One `--overwrite` pattern can release thousands of files.
pub(crate) fn with_paths(message: Message, files: &[PathBuf], root: &Path) -> Message {
    const NAMED: usize = 10;
    let named: Vec<String> = files
        .iter()
        .take(NAMED)
        .map(|path| piko_db::printable_path(&root.join(path)).to_string())
        .collect();
    message.arg("paths", named.join(", ")).arg("more", files.len().saturating_sub(NAMED))
}

/// The archive of the transaction `id`, or `None` when `id` is not one that piko writes.
///
/// The id comes from the history file, and becomes a file name here.
fn archive_path(dbpath: &Path, id: &str) -> Option<PathBuf> {
    self::started(id)?;
    Some(dbpath.join(STASH_DIR).join(format!("{id}.tar")))
}

/// When the transaction `id` started: `<seconds>-<pid>`.
fn started(id: &str) -> Option<u64> {
    let (started, pid) = id.split_once('-')?;
    pid.parse::<u32>().ok()?;
    let started = started.parse().ok()?;
    id.bytes().all(|byte| byte.is_ascii_digit() || byte == b'-').then_some(started)
}

/// Each file in the stash directory, with its size and, for an archive, when its transaction
/// started.
fn entries(dbpath: &Path) -> std::io::Result<Vec<(Option<u64>, PathBuf, u64)>> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dbpath.join(STASH_DIR))?.take(MAX_ENTRIES) {
        let entry = entry?;
        let metadata = entry.metadata()?;
        if !metadata.is_dir() {
            let name = entry.file_name();
            let id = name.to_str().and_then(|name| name.strip_suffix(".tar"));
            found.push((id.and_then(self::started), entry.path(), metadata.len()));
        }
    }
    Ok(found)
}

/// Deletes the oldest archives until the stash is within its limits, and what an interrupted write
/// left.
///
/// `db.lck` is held, so no other process writes there. A file that cannot be deleted only makes
/// the stash larger, and the next transaction tries again.
fn prune(dbpath: &Path) {
    let Ok(mut entries) = self::entries(dbpath) else { return };
    entries.sort();
    let (mut count, mut bytes) = (0_usize, 0_u64);
    for (started, path, size) in entries.iter().rev() {
        count = count.saturating_add(1);
        bytes = bytes.saturating_add(*size);
        // The newest one stays whatever its size: it was measured before it was written.
        if started.is_none() || count > MAX_ARCHIVES || (count > 1 && bytes > MAX_BYTES) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Deletes the whole stash. The caller holds `db.lck`.
///
/// Returns how many transactions had files in it, and how many bytes were freed.
///
/// # Errors
///
/// [`crate::Error::Io`] if the stash cannot be read, or a file in it cannot be deleted.
pub(crate) fn clear(dbpath: &Path) -> Result<(usize, u64)> {
    let entries = match self::entries(dbpath) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok((0, 0)),
        Err(error) => {
            return Err(crate::Error::io(dbpath.join(STASH_DIR), IoAction::Read, error));
        }
    };
    let (mut transactions, mut bytes) = (0_usize, 0_u64);
    for (started, path, size) in entries {
        std::fs::remove_file(&path)
            .map_err(|source| crate::Error::io(&path, IoAction::Remove, source))?;
        transactions = transactions.saturating_add(usize::from(started.is_some()));
        bytes = bytes.saturating_add(size);
    }
    Ok((transactions, bytes))
}

/// Reads the archive of the transaction `id`, and gives each member to `on_member`.
///
/// `Ok(None)` when there is no archive.
fn walk(
    dbpath: &Path,
    id: &str,
    on_member: impl FnMut(&Member, &mut dyn Read) -> Result<()>,
) -> std::result::Result<Option<PathBuf>, Problem> {
    let Some(path) = self::archive_path(dbpath, id) else { return Ok(None) };
    if !piko_db::fs_util::exists_no_follow(&path) {
        return Ok(None);
    }
    let unreadable = |reason: String| Problem::Unreadable { archive: path.clone(), reason };
    // Its files are written back as root, setuid bits included.
    piko_db::fs_util::ensure_trusted_directory(&dbpath.join(STASH_DIR))
        .map_err(|error| unreadable(piko_db::with_causes(&error)))?;
    let metadata = path.symlink_metadata().map_err(|error| unreadable(error.to_string()))?;
    if let Some(distrust) = piko_db::fs_util::distrust(&metadata) {
        return Err(unreadable(distrust.to_string()));
    }
    let limits =
        PackageLimits { inflated_bytes: MAX_BYTES.saturating_mul(2), ..PackageLimits::default() };
    archive::walk(&path, &limits, on_member)
        .map_err(|error| unreadable(piko_db::with_causes(&error)))?;
    Ok(Some(path))
}

/// The files the stash holds for the transaction `id`, relative to the root.
///
/// An archive that is not there, or that cannot be read, holds none.
pub(crate) fn files(dbpath: &Path, id: &str) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let read = self::walk(dbpath, id, |member, _contents| {
        if member.entry == EntryKind::Other {
            files.push(member.path.clone());
        }
        Ok(())
    });
    if read.is_ok() { files } else { Vec::new() }
}

/// Writes back each file the stash holds for the transaction `id`, and flushes them.
///
/// `written` is what this undo wrote. A file takes its place when nothing is there, or when what is
/// there comes from this undo. Anything else can be the user's own newer file, so it stays. The
/// archive is deleted only when no file needs it any more.
pub(crate) fn restore(
    root: &RootDir,
    dbpath: &Path,
    id: &str,
    written: &HashSet<&Path>,
    ownership: Ownership,
) -> Vec<Problem> {
    let mut problems = Vec::new();
    let mut touched = Filesystems::default();
    let mut restored = Vec::new();
    let archive = self::archive_path(dbpath, id).unwrap_or_default();
    let read = self::walk(dbpath, id, |member, contents| {
        match self::restore_member(root, member, contents, written, ownership, &mut touched) {
            Ok(Restored::Done) => restored.push(member.path.clone()),
            Ok(Restored::Occupied) => problems
                .push(Problem::Occupied { path: member.path.clone(), archive: archive.clone() }),
            Err(error) => problems.push(Problem::NotRestored {
                path: member.path.clone(),
                reason: piko_db::with_causes(&error),
                archive: archive.clone(),
            }),
        }
        Ok(())
    });
    let read = match read {
        Ok(read) => read,
        Err(problem) => {
            problems.push(problem);
            None
        }
    };
    if let Err(error) = touched.sync() {
        problems.extend(restored.into_iter().map(|path| Problem::NotRestored {
            path,
            reason: piko_db::with_causes(&error),
            archive: archive.clone(),
        }));
    } else if let Some(path) = read.filter(|_| problems.is_empty()) {
        let _ = std::fs::remove_file(path);
    }
    problems
}

enum Restored {
    Done,
    Occupied,
}

fn restore_member(
    root: &RootDir,
    member: &Member,
    contents: &mut dyn Read,
    written: &HashSet<&Path>,
    ownership: Ownership,
    touched: &mut Filesystems,
) -> Result<Restored> {
    let resolved = root.resolve_parent(&member.path)?;
    let existing = crate::install::existing_in(&resolved);
    match (member.entry, existing) {
        (EntryKind::Directory, Existing::Directory) => return Ok(Restored::Done),
        (_, Existing::Absent) => {}
        (EntryKind::Other, Existing::Other) if written.contains(member.path.as_path()) => {}
        // A step that never ran left the file as it was.
        (EntryKind::Other, Existing::Other) if self::is_same(&resolved, member, contents) => {
            return Ok(Restored::Done);
        }
        _ => return Ok(Restored::Occupied),
    }
    // An attribute the filesystem refuses is not worth a line: the file is back.
    let mut attributes = Vec::new();
    apply(root, member, contents, &Disposition::Extract, ownership, &mut attributes)?;
    touched.note(root, &member.path)?;
    Ok(Restored::Done)
}

/// Whether the file `resolved` names holds what `member` does.
fn is_same(resolved: &Resolved, member: &Member, contents: &mut dyn Read) -> bool {
    if let Some(Link { kind: LinkKind::Symbolic, target }) = &member.link {
        use std::os::unix::ffi::OsStrExt as _;
        return rustix::fs::readlinkat(resolved.dir(), resolved.name(), Vec::new())
            .is_ok_and(|found| found.as_bytes() == target.as_os_str().as_bytes());
    }
    let Ok(Some(found)) =
        crate::hash::contents_at(resolved.dir(), resolved.name(), member.size.min(MAX_BYTES))
    else {
        return false;
    };
    let mut kept = Vec::new();
    contents.take(MAX_BYTES).read_to_end(&mut kept).is_ok() && found == kept
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    use super::*;

    const ID: &str = "1757000000-4211";

    struct Setup {
        root: tempfile::TempDir,
        db: tempfile::TempDir,
        fd: RootDir,
    }

    impl Setup {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let fd = RootDir::open(root.path()).unwrap();
            Self { root, db: tempfile::tempdir().unwrap(), fd }
        }

        fn path(&self, relative: &str) -> PathBuf {
            self.root.path().join(relative)
        }

        fn write(&self, relative: &str, contents: &str) -> PathBuf {
            let path = self.path(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, contents).unwrap();
            path
        }

        fn select(&self, paths: &[&str], installs: u64) -> Selection {
            let destroyed = paths.iter().map(PathBuf::from).collect();
            super::select(&self.fd, self.db.path(), destroyed, installs)
        }

        /// Copies `paths` for the transaction `id`, which must work.
        fn keep(&self, id: &str, paths: &[&str]) {
            let mut problems = Vec::new();
            let kept = self.select(paths, 0).write(&self.fd, self.db.path(), id, &mut problems);
            assert_eq!(problems, []);
            assert_eq!(kept.len(), paths.len());
        }

        fn restore(&self, written: &[&str]) -> Vec<Problem> {
            let written = written.iter().map(Path::new).collect();
            super::restore(&self.fd, self.db.path(), ID, &written, Ownership::FromArchive)
        }

        fn archive(&self, id: &str) -> PathBuf {
            super::archive_path(self.db.path(), id).unwrap()
        }
    }

    /// The contents, the mode, the time, the attributes, the exact target of a link, and the
    /// directory above, which the removal of the package can delete.
    #[test]
    fn a_kept_file_comes_back_as_it_was() {
        let setup = Setup::new();
        let long = format!("opt/{}/{}", "d".repeat(90), "f".repeat(90));
        let conf = setup.write("opt/app/conf", "mine");
        setup.write(&long, "long");
        std::fs::set_permissions(&conf, std::fs::Permissions::from_mode(0o640)).unwrap();
        std::fs::set_permissions(setup.path("opt/app"), std::fs::Permissions::from_mode(0o750))
            .unwrap();
        let far = format!("./{}", "t".repeat(150));
        std::os::unix::fs::symlink("./a//b", setup.path("opt/app/near")).unwrap();
        std::os::unix::fs::symlink(&far, setup.path("opt/app/far")).unwrap();
        // `/tmp` can be on a filesystem without user attributes.
        let flags = rustix::fs::XattrFlags::empty();
        let attribute = rustix::fs::setxattr(&conf, "user.k\u{e9}y", b"a\nb\0", flags).is_ok();
        let modified = std::fs::metadata(&conf).unwrap().mtime();

        setup.keep(ID, &["opt/app/conf", "opt/app/near", "opt/app/far", &long]);
        assert_eq!(super::files(setup.db.path(), ID).len(), 4);
        std::fs::remove_dir_all(setup.path("opt")).unwrap();
        assert_eq!(setup.restore(&[]), []);

        let metadata = std::fs::metadata(&conf).unwrap();
        assert_eq!(std::fs::read_to_string(&conf).unwrap(), "mine");
        assert_eq!((metadata.mode() & 0o7777, metadata.mtime()), (0o640, modified));
        assert_eq!(std::fs::metadata(setup.path("opt/app")).unwrap().mode() & 0o7777, 0o750);
        assert_eq!(std::fs::read_to_string(setup.path(&long)).unwrap(), "long");
        let target = |name: &str| std::fs::read_link(setup.path(name)).unwrap();
        assert_eq!(target("opt/app/near").as_os_str(), "./a//b");
        assert_eq!(target("opt/app/far").as_os_str(), far.as_str());
        if attribute {
            let mut value = [0_u8; 16];
            let length = rustix::fs::getxattr(&conf, "user.k\u{e9}y", &mut value).unwrap();
            assert_eq!(value.get(..length).unwrap(), b"a\nb\0");
        }
        assert!(!setup.archive(ID).exists(), "nothing needs the archive any more");
    }

    /// The user can have written the file since. A file of the undo itself is replaced, and one
    /// that never changed is not worth a line.
    #[test]
    fn a_file_the_undo_did_not_write_is_left_alone() {
        let setup = Setup::new();
        let (newer, packaged) = (setup.write("etc/a", "old"), setup.write("etc/b", "old"));
        setup.write("etc/c", "same");
        setup.keep(ID, &["etc/a", "etc/b", "etc/c"]);
        std::fs::write(&newer, "newer").unwrap();
        std::fs::write(&packaged, "packaged").unwrap();

        let problems = setup.restore(&["etc/b"]);

        let archive = setup.archive(ID);
        assert!(archive.exists(), "it holds the only copy of the file left out");
        assert_eq!(problems, [Problem::Occupied { path: PathBuf::from("etc/a"), archive }]);
        assert_eq!(std::fs::read_to_string(&newer).unwrap(), "newer");
        assert_eq!(std::fs::read_to_string(&packaged).unwrap(), "old");
    }

    /// A link put in the place of a directory since must not lead the write outside the root.
    #[test]
    fn a_file_is_not_restored_through_a_link() {
        let setup = Setup::new();
        let outside = tempfile::tempdir().unwrap();
        setup.write("opt/app/conf", "mine");
        setup.keep(ID, &["opt/app/conf"]);
        std::fs::remove_dir_all(setup.path("opt/app")).unwrap();
        std::os::unix::fs::symlink(outside.path(), setup.path("opt/app")).unwrap();

        assert!(!setup.restore(&[]).is_empty());

        assert!(!outside.path().join("conf").exists());
    }

    #[test]
    fn the_copies_are_private() {
        let setup = Setup::new();
        setup.write("etc/shadow", "secret");
        let directory = setup.db.path().join(STASH_DIR);
        std::fs::create_dir(&directory).unwrap();
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o755)).unwrap();

        setup.keep(ID, &["etc/shadow"]);

        assert_eq!(std::fs::metadata(&directory).unwrap().mode() & 0o777, 0o700);
    }

    #[test]
    fn the_oldest_transactions_leave_the_stash_first() {
        let setup = Setup::new();
        setup.write("etc/a", "a");
        // `9` sorts after `10` as text.
        let ids: Vec<String> = (9..21).map(|started| format!("{started}-1")).collect();
        for id in &ids {
            setup.keep(id, &["etc/a"]);
        }
        let kept: Vec<bool> = ids.iter().map(|id| setup.archive(id).exists()).collect();
        assert_eq!(kept.iter().filter(|kept| **kept).count(), MAX_ARCHIVES);
        assert_eq!(kept.get(..3).unwrap(), [false, false, true]);

        // Sparse, so it takes no space.
        let large = std::fs::File::create(setup.archive("30-1")).unwrap();
        large.set_len(MAX_BYTES).unwrap();
        setup.keep("31-1", &["etc/a"]);
        let left = super::entries(setup.db.path()).unwrap();
        assert_eq!(left.len(), 1, "{left:?}");

        assert_eq!(super::clear(setup.db.path()).unwrap().0, 1);
        assert_eq!(super::clear(setup.db.path()).unwrap(), (0, 0));
    }

    /// Each file that does not fit is named, and the others are still copied.
    #[test]
    fn a_file_that_does_not_fit_is_named() {
        let setup = Setup::new();
        std::fs::File::create(setup.write("a", "")).unwrap().set_len(MAX_BYTES).unwrap();
        setup.write("b", "small");
        std::fs::File::create(setup.write("c", "")).unwrap().set_len(20 * 1024 * 1024).unwrap();
        let _socket = std::os::unix::net::UnixListener::bind(setup.path("d")).unwrap();

        let selection = setup.select(&["a", "b", "c", "d"], u64::MAX);

        assert_eq!(selection.chosen, BTreeSet::from([PathBuf::from("b")]));
        let not_kept = |path: &str, reason| Problem::NotKept { path: PathBuf::from(path), reason };
        let expected = [
            not_kept("a", NotKept::TooLarge),
            not_kept("c", NotKept::NoSpace),
            not_kept("d", NotKept::SpecialFile),
        ];
        assert_eq!(selection.problems, expected);
    }

    /// The id is read back from a file, and becomes a name in a directory root writes to.
    #[test]
    fn an_id_that_piko_does_not_write_names_no_archive() {
        for id in ["", "1", "../1-2", "1-2/..", "+1-2", "1-+2", "a-b"] {
            assert_eq!(super::archive_path(Path::new("/db"), id), None, "{id}");
        }
    }
}
