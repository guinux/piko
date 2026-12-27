//! A partial download that survives an interruption, so that a later attempt can resume it.

use std::{
    fs::File,
    io::{Seek as _, SeekFrom, Write},
    path::{Path, PathBuf},
    time::SystemTime,
};

use piko_db::fs_util;

use crate::{
    error::{Error, IoAction, Result},
    local::{create_exclusive, ensure_unreplaced, set_file_mode, sync_directory},
};

/// The suffix of a partial download, the one pacman uses (`dload.c`, `tempfile_name`).
///
/// The same name lets piko resume a file pacman left behind, and lets pacman resume one piko
/// left behind. Both write the same bytes from the same servers into the same cache.
const PART_SUFFIX: &str = ".part";

/// How many times [`ResumableFile::open`] looks at the partial file's name before it gives up.
///
/// It looks again only when another process replaced the file between two system calls. A name
/// that changes at each attempt is in use.
const OPEN_ATTEMPTS: usize = 16;

/// A file that is written in more than one attempt, and becomes visible at its destination only
/// when [`Self::commit`] is called.
///
/// [`crate::AtomicFile`] discards its temporary when it is dropped. This type keeps it: it is
/// for a package download, where the bytes already received are worth keeping across a
/// cancellation, a stalled server or a crash. The partial file is `<destination>.part`.
///
/// # What is resumed
///
/// [`Self::open`] continues an existing `.part` only if it is a regular file, owned by the
/// effective user of this process, with one link. Anything else at that name is removed, with
/// `remove_file`, which removes a symbolic link rather than following it, and a new empty file
/// is created `O_EXCL`. So this process never appends to a file that another user put there,
/// and never appends through a link to a file elsewhere.
///
/// The contents of a `.part` are not trusted. A caller verifies the complete file before it
/// uses it, as it does for a file downloaded in one attempt. A corrupt `.part` costs one
/// download, never an installation.
///
/// # Concurrency
///
/// The open file holds an exclusive `flock`. A second process that opens the same `.part`
/// gets [`Error::PartialInUse`] immediately, rather than appending to the same file at the same
/// time. The lock goes away with the descriptor, so a crash leaves no stale lock.
///
/// The lock is on the file, not on its name. The process that held it can commit the file just
/// before this one takes the lock, and the file locked is then the complete download at the
/// destination. So [`Self::open`] compares the name with the file again once it holds the lock.
///
/// # Drop
///
/// Dropping the value without [`Self::commit`] or [`Self::discard`] keeps a `.part` that holds
/// at least one byte, and removes an empty one. An empty `.part` has nothing to resume.
#[derive(Debug)]
pub struct ResumableFile {
    file: File,
    part: PathBuf,
    destination: PathBuf,
    /// The mtime the committed file should carry, if the caller asked for one.
    modified: Option<SystemTime>,
    /// Set once the file is committed or discarded, so `Drop` leaves the name alone.
    finished: bool,
}

impl ResumableFile {
    /// Opens the partial file of `destination`, or creates an empty one.
    ///
    /// The write position is at the end of the file. [`Self::len`] tells how many bytes a
    /// previous attempt left.
    ///
    /// # Errors
    ///
    /// - [`Error::PartialInUse`] if another process holds the partial file open.
    /// - [`Error::Io`] if the partial file cannot be opened, removed, created or examined.
    pub fn open(destination: &Path) -> Result<Self> {
        let part = part_path(destination);
        let mut claimed = None;
        for _ in 0..OPEN_ATTEMPTS {
            let opened = match open_existing(&part)? {
                Some(file) => Some(file),
                None => create_part(&part)?,
            };
            if let Some(file) = opened {
                claimed = claim(file, &part)?;
            }
            if claimed.is_some() {
                break;
            }
        }
        let Some(file) = claimed else { return Err(Error::PartialInUse { path: part }) };
        let mut resumable = Self {
            file,
            part,
            destination: destination.to_path_buf(),
            modified: None,
            finished: false,
        };
        resumable
            .file
            .seek(SeekFrom::End(0))
            .map_err(|source| Error::io(&resumable.part, IoAction::Open, source))?;
        Ok(resumable)
    }

    /// The partial file's path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.part
    }

    /// The number of bytes the partial file holds.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if the open file cannot be examined.
    pub fn len(&self) -> Result<u64> {
        self.file
            .metadata()
            .map(|metadata| metadata.len())
            .map_err(|source| Error::io(&self.part, IoAction::Metadata, source))
    }

    /// Whether the partial file holds no byte.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if the open file cannot be examined.
    pub fn is_empty(&self) -> Result<bool> {
        self.len().map(|len| len == 0)
    }

    /// Cuts the partial file to `len` bytes, and moves the write position to its end.
    ///
    /// A caller uses `0` to start the download again from the beginning.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if the file cannot be truncated.
    pub fn truncate(&mut self, len: u64) -> Result<()> {
        self.file.set_len(len).map_err(|source| Error::io(&self.part, IoAction::Write, source))?;
        self.file
            .seek(SeekFrom::Start(len))
            .map_err(|source| Error::io(&self.part, IoAction::Write, source))?;
        Ok(())
    }

    /// Sets the modification time the committed file will carry.
    ///
    /// [`Self::commit`] applies it, because a later write would move the time forward again.
    pub const fn set_modified(&mut self, time: SystemTime) {
        self.modified = Some(time);
    }

    /// Flushes, fsyncs and renames the partial file over its destination.
    ///
    /// # Errors
    ///
    /// - [`Error::TemporaryReplaced`] if the partial file's name no longer names the file this
    ///   value wrote.
    /// - [`Error::Io`] if any other step fails. The partial file is kept, as on a drop.
    pub fn commit(mut self) -> Result<()> {
        self.file.flush().map_err(|source| Error::io(&self.part, IoAction::Write, source))?;
        if let Some(time) = self.modified {
            self.file
                .set_modified(time)
                .map_err(|source| Error::io(&self.part, IoAction::Metadata, source))?;
        }
        self.file.sync_all().map_err(|source| Error::io(&self.part, IoAction::Sync, source))?;
        ensure_unreplaced(&self.file, &self.part)?;
        std::fs::rename(&self.part, &self.destination)
            .map_err(|source| Error::io(&self.destination, IoAction::Rename, source))?;
        self.finished = true;
        sync_directory(fs_util::directory_of(&self.destination))
    }

    /// Removes the partial file, whatever it holds.
    ///
    /// A caller uses this when the bytes are known to be useless, so that the next attempt does
    /// not resume them.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if the file cannot be removed.
    pub fn discard(mut self) -> Result<()> {
        self.finished = true;
        if ensure_unreplaced(&self.file, &self.part).is_err() {
            return Ok(());
        }
        std::fs::remove_file(&self.part)
            .map_err(|source| Error::io(&self.part, IoAction::Remove, source))
    }
}

impl Write for ResumableFile {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.file.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

impl Drop for ResumableFile {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        // A name that no longer names this file belongs to someone else.
        let empty = self.file.metadata().is_ok_and(|metadata| metadata.len() == 0);
        if empty && ensure_unreplaced(&self.file, &self.part).is_ok() {
            let _ = std::fs::remove_file(&self.part);
        }
    }
}

/// The partial file a resumable download of `destination` goes through.
#[must_use]
pub fn part_path(destination: &Path) -> PathBuf {
    let mut name = destination.as_os_str().to_os_string();
    name.push(PART_SUFFIX);
    PathBuf::from(name)
}

/// Creates an empty partial file, or returns `None` if another process created one first. That
/// file is left alone: the other process is writing to it.
fn create_part(part: &Path) -> Result<Option<File>> {
    let file = match create_exclusive(part) {
        Ok(file) => file,
        Err(source) if source.kind() == std::io::ErrorKind::AlreadyExists => return Ok(None),
        Err(source) => return Err(Error::io(part, IoAction::Create, source)),
    };
    // The mode on the open is masked by the umask, so it is set explicitly.
    set_file_mode(&file, part)?;
    Ok(Some(file))
}

/// Locks `file`, opened at `part`, for this process alone.
///
/// Returns `None` if `part` no longer names `file` once the lock is held: another process
/// committed or removed it in between. Writing to it would then damage a complete download.
///
/// # Errors
///
/// [`Error::PartialInUse`] if another process holds the lock.
fn claim(file: File, part: &Path) -> Result<Option<File>> {
    match rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => {}
        Err(rustix::io::Errno::WOULDBLOCK) => {
            return Err(Error::PartialInUse { path: part.to_path_buf() });
        }
        Err(errno) => return Err(Error::io(part, IoAction::Open, errno.into())),
    }
    match ensure_unreplaced(&file, part) {
        Ok(()) => Ok(Some(file)),
        Err(Error::TemporaryReplaced { .. }) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Opens an existing partial file for appending, if it is one this process may continue.
///
/// Returns `None` if nothing is there, or if what is there was removed because it is not a
/// regular file with one link, owned by the effective user.
fn open_existing(part: &Path) -> Result<Option<File>> {
    use rustix::fs::OFlags;
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};

    // `O_NOFOLLOW` refuses a symbolic link (`ELOOP`). `O_NONBLOCK` keeps a FIFO from blocking
    // the open, and read access keeps a FIFO with no reader from failing it (`ENXIO`); the type
    // check below then refuses it.
    let opened = File::options()
        .read(true)
        .write(true)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits().cast_signed())
        .open(part);
    let file = match opened {
        Ok(file) => file,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) if source.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) => {
            remove(part)?;
            return Ok(None);
        }
        Err(source) => return Err(Error::io(part, IoAction::Open, source)),
    };
    let metadata = file.metadata().map_err(|source| Error::io(part, IoAction::Metadata, source))?;
    let owned = metadata.uid() == rustix::process::geteuid().as_raw();
    if metadata.file_type().is_file() && owned && metadata.nlink() == 1 {
        return Ok(Some(file));
    }
    drop(file);
    remove(part)?;
    Ok(None)
}

/// Removes `path` without following it. A name already gone is not an error.
fn remove(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(Error::io(path, IoAction::Remove, source)),
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;

    #[test]
    fn a_new_partial_file_is_empty_and_committed_whole() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("foo-1-1-x86_64.pkg.tar.zst");

        let mut file = ResumableFile::open(&dest).unwrap();
        assert_eq!(file.len().unwrap(), 0);
        file.write_all(b"package").unwrap();
        file.commit().unwrap();

        assert_eq!(std::fs::read(&dest).unwrap(), b"package");
        assert!(!part_path(&dest).exists(), "the partial file survived the commit");
    }

    #[test]
    fn a_dropped_partial_file_is_kept_and_resumed() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("foo.pkg.tar.zst");

        let mut file = ResumableFile::open(&dest).unwrap();
        file.write_all(b"first ").unwrap();
        drop(file);
        assert_eq!(std::fs::read(part_path(&dest)).unwrap(), b"first ");

        let mut file = ResumableFile::open(&dest).unwrap();
        assert_eq!(file.len().unwrap(), 6);
        file.write_all(b"second").unwrap();
        file.commit().unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"first second");
    }

    #[test]
    fn an_empty_partial_file_is_removed_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("foo.pkg.tar.zst");

        drop(ResumableFile::open(&dest).unwrap());
        assert!(!part_path(&dest).exists());
    }

    #[test]
    fn a_truncated_partial_file_starts_again_at_its_new_end() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("foo.pkg.tar.zst");

        let mut file = ResumableFile::open(&dest).unwrap();
        file.write_all(b"garbage").unwrap();
        file.truncate(0).unwrap();
        file.write_all(b"good").unwrap();
        file.commit().unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"good");
    }

    #[test]
    fn a_discarded_partial_file_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("foo.pkg.tar.zst");

        let mut file = ResumableFile::open(&dest).unwrap();
        file.write_all(b"useless").unwrap();
        file.discard().unwrap();
        assert!(!part_path(&dest).exists());
        assert!(!dest.exists());
    }

    /// A symbolic link at the partial file's name is removed, and its target keeps its bytes.
    #[test]
    fn a_symlinked_partial_file_is_replaced_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("foo.pkg.tar.zst");
        let victim = dir.path().join("victim");
        std::fs::write(&victim, b"do not touch").unwrap();
        std::os::unix::fs::symlink(&victim, part_path(&dest)).unwrap();

        let mut file = ResumableFile::open(&dest).unwrap();
        assert_eq!(file.len().unwrap(), 0, "the link's target was resumed");
        file.write_all(b"package").unwrap();
        file.commit().unwrap();

        assert_eq!(std::fs::read(&victim).unwrap(), b"do not touch");
        assert_eq!(std::fs::read(&dest).unwrap(), b"package");
    }

    /// A second name for another file is not appended to: the append would reach that file.
    #[test]
    fn a_hard_linked_partial_file_is_not_resumed() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("foo.pkg.tar.zst");
        let victim = dir.path().join("victim");
        std::fs::write(&victim, b"do not touch").unwrap();
        std::fs::hard_link(&victim, part_path(&dest)).unwrap();

        let mut file = ResumableFile::open(&dest).unwrap();
        assert_eq!(file.len().unwrap(), 0, "the other name's file was resumed");
        file.write_all(b"package").unwrap();
        file.commit().unwrap();

        assert_eq!(std::fs::read(&victim).unwrap(), b"do not touch");
    }

    #[test]
    fn a_fifo_at_the_partial_files_name_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("foo.pkg.tar.zst");
        rustix::fs::mknodat(
            rustix::fs::CWD,
            part_path(&dest),
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::from_raw_mode(0o600),
            0,
        )
        .unwrap();

        let file = ResumableFile::open(&dest).unwrap();
        assert_eq!(file.len().unwrap(), 0);
        assert!(std::fs::symlink_metadata(file.path()).unwrap().file_type().is_file());
    }

    #[test]
    fn a_partial_file_open_elsewhere_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("foo.pkg.tar.zst");

        let mut first = ResumableFile::open(&dest).unwrap();
        first.write_all(b"in progress").unwrap();
        let err = ResumableFile::open(&dest).unwrap_err();
        assert!(matches!(err, Error::PartialInUse { .. }), "got {err:?}");
        drop(first);
        assert_eq!(ResumableFile::open(&dest).unwrap().len().unwrap(), 11);
    }

    /// The process that held the partial file commits it after this one opened it, and before
    /// this one locks it. The file opened is then the complete download, and is not claimed.
    #[test]
    fn a_partial_file_committed_before_the_lock_is_not_claimed() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("foo.pkg.tar.zst");
        let part = part_path(&dest);

        let mut first = ResumableFile::open(&dest).unwrap();
        first.write_all(b"complete").unwrap();
        let opened = open_existing(&part).unwrap().unwrap();
        first.commit().unwrap();

        assert!(claim(opened, &part).unwrap().is_none(), "the committed file was claimed");
        let second = ResumableFile::open(&dest).unwrap();
        assert_eq!(second.len().unwrap(), 0, "the committed file was resumed");
        drop(second);
        assert_eq!(std::fs::read(&dest).unwrap(), b"complete");
    }

    /// A partial file another process created first is left to it.
    #[test]
    fn a_partial_file_created_by_another_process_is_not_removed() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("foo.pkg.tar.zst");

        let mut first = ResumableFile::open(&dest).unwrap();
        assert!(create_part(&part_path(&dest)).unwrap().is_none());
        first.write_all(b"package").unwrap();
        first.commit().unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"package");
    }

    /// A partial file swapped for another file is never renamed over the destination.
    #[test]
    fn a_partial_file_swapped_for_another_is_not_installed() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("foo.pkg.tar.zst");

        let mut file = ResumableFile::open(&dest).unwrap();
        file.write_all(b"downloaded").unwrap();
        std::fs::remove_file(file.path()).unwrap();
        std::fs::write(file.path(), b"forged").unwrap();

        let err = file.commit().unwrap_err();
        assert!(matches!(err, Error::TemporaryReplaced { .. }), "got {err:?}");
        assert!(!dest.exists());
    }
}
