//! Where package files come from.
//!
//! A commit needs the `.pkg.tar.*` file behind every install step. [`PackageSource`] is the seam
//! that supplies it. Everything the engine sees is a [`Location`] — a path to a regular file that
//! exists right now. It may come from a cache or a fresh download.
//!
//! [`CacheDirSource`] is the *offline* implementation. It reads what pacman already downloaded into
//! `CacheDir`. [`DownloadingSource`] wraps one and, on a genuine miss, downloads the file through
//! `piko-net` before answering.

use std::{
    collections::HashMap,
    fmt,
    io::Read as _,
    os::unix::fs::{DirBuilderExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};

use alpm_types::PackageFileName;
use piko_i18n::{Localize, Message};

use crate::error::{Error, IoAction, Result, shown};

/// Why a candidate package file was not usable.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum SkipReason {
    /// The path exists but is a directory, FIFO, socket or device node.
    ///
    /// libalpm logs this as a warning and keeps searching (`util.c:869`). piko also keeps
    /// searching, but returns the fact instead of logging it.
    NotARegularFile,
    /// The path could not be stat'ed for a reason other than not existing.
    Unreadable,
    /// The path is a symbolic link. A cached package is used only as a regular file in its
    /// cache directory, so that only the directories on the way to that one directory decide
    /// who can change it. libalpm follows the link (`util.c:868`).
    SymbolicLink,
    /// The file, or a directory on the way to it, can be changed by a user other than this
    /// process's own and root. See [`Distrust`] and
    /// [`piko_db::fs_util::ensure_trusted_directory`].
    Untrusted {
        /// The file, directory or link that failed the test.
        path: PathBuf,
        /// Why.
        distrust: Distrust,
    },
}

impl fmt::Display for SkipReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotARegularFile => f.write_str("not a regular file"),
            Self::Unreadable => f.write_str("unreadable"),
            Self::SymbolicLink => f.write_str("a symbolic link"),
            Self::Untrusted { path, distrust } => {
                write!(f, "untrusted: {} is {distrust}", path.display())
            }
        }
    }
}

/// Why a cache directory or a cached package file is not trusted.
///
/// A transaction reads a cached package by its path several times: for the signature, the
/// checksum, the `.PKGINFO` and member walk, and the extraction. That is safe only if no one
/// but this process's user and root can change the file or the directory holding it between
/// two reads. Under `SigLevel = Never` nothing checks the bytes at all, so whoever can write
/// the cache chooses what root installs. The rule itself is [`piko_db::fs_util::distrust`],
/// shared with the configuration, the hooks and the keyring.
pub use piko_db::fs_util::{Distrust, distrust};

/// A candidate package file that existed but could not be used.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct Skipped {
    /// The candidate's path.
    pub path: PathBuf,
    /// Why it was skipped.
    pub reason: SkipReason,
}

impl fmt::Display for Skipped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", self.path.display(), self.reason)
    }
}

/// A package file that exists and is usable.
///
/// # This is a snapshot, not a promise
///
/// Nothing holds a lock over the cache. The file can be removed or replaced between this
/// value's creation and its use. This is not a flaw to fix — it is the same staleness
/// [`piko_db::solve::Plan`] has. The same answer applies: whatever consumes this must open
/// the path and handle failure, rather than trust `size` to still be true. `size` exists for
/// progress reporting, not for allocation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Location {
    path: PathBuf,
    size: u64,
    skipped: Vec<Skipped>,
}

impl Location {
    /// The package file's path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The file's size in bytes as of the lookup.
    #[must_use]
    pub const fn size(&self) -> u64 {
        self.size
    }

    /// Candidates that were found before this one and rejected.
    ///
    /// Usually empty. When it is not, it explains why the package came from a later source
    /// than expected. That is the difference between "piko used the wrong cache" and "your
    /// first cache directory has a broken entry".
    #[must_use]
    pub fn skipped(&self) -> &[Skipped] {
        &self.skipped
    }
}

/// Supplies the package files a transaction needs.
///
/// An implementation must answer from several threads at once.
pub trait PackageSource: fmt::Debug + Send + Sync {
    /// Locates the package file named `file_name`.
    ///
    /// # Errors
    ///
    /// [`Error::NotAvailable`] if no source can supply it. It carries every location searched
    /// and everything rejected.
    fn locate(&self, file_name: &PackageFileName) -> Result<Location>;

    /// Whether `file_name` can be supplied, without reporting why not.
    ///
    /// This is the equivalent of `_alpm_filecache_exists` (`util.c:891`). It is implemented in
    /// terms of [`PackageSource::locate`], for the same reason libalpm implements it in terms of
    /// `_alpm_filecache_find`. Two lookup paths that can disagree are a bug waiting to happen.
    fn contains(&self, file_name: &PackageFileName) -> bool {
        self.locate(file_name).is_ok()
    }

    /// Fetches whatever in `file_names` is not already on hand, ahead of the per-file
    /// [`PackageSource::locate`] calls that follow.
    ///
    /// This makes downloads parallel without a second place that can refuse a package. The loops
    /// that follow stay unchanged; they simply find their packages already in the cache.
    ///
    /// # Every failure but cancellation is deliberately dropped
    ///
    /// This is an optimization, not a lookup. A file it could not fetch is still missing. The
    /// `locate` that follows retries it, and reports the same error it would report had this
    /// method never run. Same code path, same message, same position in the caller's ordered
    /// output. Surfacing failures here would create a second place that can refuse a package, and
    /// two such places eventually disagree.
    ///
    /// Cancellation is the exception. It is not a fact about one package. There is no point
    /// letting `locate` retry each file to rediscover that the user asked to stop.
    ///
    /// A `CheckSpace` refusal is the other exception, and for the same reason. It is a fact
    /// about the whole batch and the filesystem under it, not about any one package. `locate`
    /// could not rediscover it one file at a time. Writing nothing before it answers is also
    /// the point of the check.
    ///
    /// The default does nothing. That is right for a source that only checks what already
    /// exists, and it keeps [`PackageSource::locate`] the only path that can download.
    ///
    /// # Errors
    ///
    /// [`Error::Download`] wrapping `piko_net::Error::Cancelled`, [`Error::DiskSpace`] or
    /// [`Error::MountTableUnreadable`], and nothing else.
    fn prefetch(&self, _file_names: &[PackageFileName]) -> Result<()> {
        Ok(())
    }

    /// As [`PackageSource::prefetch`], and calls `ready` with each package that is on hand while
    /// others are still fetched, so that a caller can check it without waiting for them.
    ///
    /// `ready` gets a name of `file_names`, and only one that [`PackageSource::locate`] now
    /// answers without a download. It can run on any thread, and must return at once: a download
    /// waits for it. A package that could not be fetched is not announced. Nothing is announced
    /// when there is nothing to fetch, because the caller then waits for nothing.
    ///
    /// The default announces nothing, which is always correct: a caller checks in its own pass
    /// each package that was not announced.
    ///
    /// # Errors
    ///
    /// As [`PackageSource::prefetch`].
    fn prefetch_with(
        &self,
        file_names: &[PackageFileName],
        _ready: &(dyn Fn(&PackageFileName) + Sync),
    ) -> Result<()> {
        self.prefetch(file_names)
    }

    /// Removes a package file this source served, and the `.sig` beside it, after the
    /// transaction found the archive is not the package the plan named.
    ///
    /// This is `prompt_to_delete` (`sync.c:705`), which libalpm runs on every cache file that
    /// fails `check_pkg_matches_db`. A file left in place is served again by the next run, which
    /// then refuses it again, rather than downloading the package the plan wants.
    ///
    /// Only a file this source found in one of its own cache directories is removed. A file
    /// the user named on the command line is theirs, never the cache's. Returns whether a file
    /// was removed.
    ///
    /// The default removes nothing.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if a file that is there cannot be removed.
    fn discard(&self, _location: &Location) -> Result<bool> {
        Ok(false)
    }
}

/// Removes `path` if it is there. Returns whether it was.
///
/// `unlink` removes a symlink itself, never what it points to.
fn remove_if_present(path: &Path) -> Result<bool> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(Error::io(path, IoAction::Remove, source)),
    }
}

/// Why a configured cache directory cannot receive a download.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum RejectionReason {
    /// The path exists and is not a directory.
    NotADirectory,
    /// The path is a directory this process may not write into.
    NotWritable,
    /// The directory carries none of the owner, group or other write bits.
    NoWriteBits,
    /// The path did not exist and could not be created.
    CreateFailed(std::io::ErrorKind),
    /// Another user could change what is downloaded into it: the directory, or one on the
    /// way to it. See [`Distrust`] and [`piko_db::fs_util::ensure_trusted_directory`].
    Untrusted {
        /// The directory or link that failed the test.
        path: PathBuf,
        /// Why.
        distrust: Distrust,
    },
    /// The directory, or a component on the way to it, could not be tested.
    Untestable,
}

impl fmt::Display for RejectionReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotADirectory => f.write_str("not a directory"),
            Self::NotWritable => f.write_str("not writable"),
            Self::NoWriteBits => f.write_str("no write bits set"),
            Self::CreateFailed(kind) => write!(f, "could not be created: {kind}"),
            Self::Untrusted { path, distrust } => {
                write!(f, "untrusted: {} is {distrust}", path.display())
            }
            Self::Untestable => f.write_str("its path could not be tested"),
        }
    }
}

/// A configured cache directory a download cannot be written into.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct RejectedCacheDir {
    /// The directory as it was configured.
    pub path: PathBuf,
    /// Why it cannot receive a download.
    pub reason: RejectionReason,
}

impl fmt::Display for RejectedCacheDir {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "skipping cache directory {} ({})", self.path.display(), self.reason)
    }
}

/// The cache directory a download will be written into.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DownloadDir {
    path: PathBuf,
    created: bool,
    rejected: Vec<RejectedCacheDir>,
}

impl DownloadDir {
    /// The chosen directory.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether this directory did not exist and was created.
    #[must_use]
    pub const fn created(&self) -> bool {
        self.created
    }

    /// The directories passed over to reach this one, in configured order.
    ///
    /// Empty in the ordinary case. When it is not, it explains why a download landed
    /// somewhere other than the first configured directory.
    #[must_use]
    pub fn rejected(&self) -> &[RejectedCacheDir] {
        &self.rejected
    }

    /// What the choice of this directory passed over, and whether it created the directory,
    /// as messages: none in the ordinary case.
    ///
    /// libalpm logs both at `ALPM_LOG_DEBUG` (`util.c:916`, `:924`). A configured `CacheDir`
    /// passed over in silence is the mistake worth naming, so a frontend shows these as
    /// warnings.
    #[must_use]
    pub fn notices(&self) -> Vec<Message> {
        let mut notices: Vec<Message> = self.rejected().iter().map(Localize::message).collect();
        if self.created() {
            notices.push(Message::new("txn-creating-cache").arg("path", shown(self.path())));
        }
        notices
    }
}

/// Chooses the cache directory a download is written into, creating it if it is absent.
///
/// This transcribes `_alpm_filecache_setup` (`util.c:904`). `directories` is walked in order, and
/// the first usable entry wins. An absent one is created. A non-directory is passed over, as is
/// one this process may not write into, and one with no write bit set. So is one another user
/// could write into ([`Distrust`]), which libalpm does not check: [`CacheDirSource`] would
/// refuse to serve what was downloaded there.
///
/// The *search* list is a different question, and stays complete. [`CacheDirSource`] reads every
/// configured directory, including the ones passed over here. So a read-only cache is still read,
/// and a package already in one is never fetched again.
///
/// This creates a directory, so it belongs to a caller that is about to download. Keep it out
/// of [`CacheDirSource::new`], which `piko plan` and `piko remove` both build without ever
/// fetching anything.
///
/// # Errors
///
/// [`Error::NoWritableCacheDir`] when no entry is usable. It names every directory and why
/// each one was refused.
pub fn select_download_dir(directories: &[PathBuf]) -> Result<DownloadDir> {
    let mut rejected = Vec::new();

    for directory in directories {
        // The stat follows a final symlink, as libalpm's does. The path comes from
        // configuration, not from an untrusted directory entry.
        let (metadata, created) = match std::fs::metadata(directory) {
            Ok(metadata) => (metadata, false),
            // libalpm does not separate "absent" from "unstatable" here either. Both mean
            // there is nothing usable yet, and creating is the only way to find out. A created
            // directory then gets every test an existing one gets: the ancestors it was created
            // under decide who can rename it away.
            Err(_) => match create_cache_dir(directory).and_then(|()| std::fs::metadata(directory))
            {
                Ok(metadata) => (metadata, true),
                Err(source) => {
                    let reason = RejectionReason::CreateFailed(source.kind());
                    rejected.push(RejectedCacheDir { path: directory.clone(), reason });
                    continue;
                }
            },
        };

        if !metadata.is_dir() {
            let reason = RejectionReason::NotADirectory;
            rejected.push(RejectedCacheDir { path: directory.clone(), reason });
            continue;
        }
        if rustix::fs::access(directory, rustix::fs::Access::WRITE_OK).is_err() {
            let reason = RejectionReason::NotWritable;
            rejected.push(RejectedCacheDir { path: directory.clone(), reason });
            continue;
        }
        // A separate question from the access check above, and libalpm asks both
        // (`util.c:925` then `:928`). The access check answers "may this process write
        // here", which root and `CAP_DAC_OVERRIDE` answer yes to whatever the mode says.
        // This one is a fact about the directory.
        if metadata.permissions().mode() & 0o222 == 0 {
            let reason = RejectionReason::NoWriteBits;
            rejected.push(RejectedCacheDir { path: directory.clone(), reason });
            continue;
        }
        match piko_db::fs_util::ensure_trusted_directory(directory) {
            Ok(()) => {}
            Err(piko_db::Error::Untrusted { path, distrust }) => {
                let reason = RejectionReason::Untrusted { path, distrust };
                rejected.push(RejectedCacheDir { path: directory.clone(), reason });
                continue;
            }
            Err(_) => {
                let reason = RejectionReason::Untestable;
                rejected.push(RejectedCacheDir { path: directory.clone(), reason });
                continue;
            }
        }

        return Ok(DownloadDir { path: directory.clone(), created, rejected });
    }

    Err(Error::NoWritableCacheDir { rejected })
}

/// Creates a cache directory and every missing parent, mode `0755` before the umask.
///
/// `_alpm_makepath_mode` (`util.c:111`) sets the umask to zero around the `mkdir` to land on
/// exactly `0755`. This does not. The umask is process-global state, and piko downloads in
/// parallel. Clearing it opens a window where a file another thread creates becomes
/// world-accessible. A permission difference in the restrictive direction does not pay for that
/// race.
fn create_cache_dir(directory: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    builder.mode(0o755);
    builder.create(directory)
}

/// Finds packages in pacman's own download cache.
///
/// This mirrors `_alpm_filecache_find` (`util.c:857`). The configured cache directories are
/// searched in order, and the first regular file wins. A candidate that exists but is not a
/// regular file does not stop the search.
///
/// Neither does one another user could change, or one in a directory another user could write
/// ([`Distrust`]). It is reported as [`SkipReason::Untrusted`], and the search goes on, so a
/// [`DownloadingSource`] fetches a fresh copy into a directory that passes the same test.
///
/// # A symbolic link is skipped
///
/// A candidate that is a symbolic link is reported as [`SkipReason::SymbolicLink`], and the
/// search goes on. libalpm follows it. A link can lead to any directory, and every directory on
/// the way to the target would then decide who can change the package. A cache directory that
/// is itself a link is followed, and tested with its ancestors.
#[derive(Clone, Debug)]
pub struct CacheDirSource {
    directories: Vec<PathBuf>,
    /// For each directory, set once it passed `ensure_trusted_directory`.
    ///
    /// A directory that passed stays trusted: only root and the effective user can change it or
    /// any directory above it. So one test covers every package found there afterwards. A
    /// failure is not kept, because a directory can be repaired or created during the run.
    trusted: Vec<OnceLock<()>>,
}

impl CacheDirSource {
    /// Builds a source over `directories`, searched in the given order.
    ///
    /// The order matters and comes from the caller: it is `CacheDir`'s order in `pacman.conf`,
    /// a priority just as repository order is.
    ///
    /// # Errors
    ///
    /// [`Error::UnusableSource`] if no directories are given. An empty source would report
    /// every package missing, with an error naming nothing searched. Catching this
    /// configuration mistake here is far cheaper than catching it at the first install step.
    pub fn new(directories: impl IntoIterator<Item = PathBuf>) -> Result<Self> {
        let directories: Vec<PathBuf> = directories.into_iter().collect();
        if directories.is_empty() {
            return Err(Error::UnusableSource {
                path: PathBuf::new(),
                reason: "no cache directories were configured".to_owned(),
            });
        }
        let trusted = directories.iter().map(|_| OnceLock::new()).collect();
        Ok(Self { directories, trusted })
    }

    /// The directories this source searches, in order.
    #[must_use]
    pub fn directories(&self) -> &[PathBuf] {
        &self.directories
    }

    /// Whether `path` is a file directly inside one of this source's directories: the only
    /// kind of path [`PackageSource::locate`] returns.
    fn serves(&self, path: &Path) -> bool {
        path.parent().is_some_and(|parent| self.directories.iter().any(|dir| dir == parent))
    }

    /// The first usable copy of `file_name` that `wanted` accepts, as [`PackageSource::locate`]
    /// looks for one.
    fn find(
        &self,
        file_name: &PackageFileName,
        wanted: impl Fn(&Path) -> bool,
    ) -> Result<Location> {
        let name = file_name.to_string();
        let mut skipped = Vec::new();

        for (directory, trusted) in self.directories.iter().zip(&self.trusted) {
            let candidate = directory.join(&name);
            match std::fs::symlink_metadata(&candidate) {
                Ok(metadata) if metadata.is_symlink() => {
                    skipped.push(Skipped { path: candidate, reason: SkipReason::SymbolicLink });
                }
                Ok(metadata) if metadata.is_file() => {
                    if let Err(reason) = check_trusted(directory, trusted, &candidate, &metadata) {
                        skipped.push(Skipped { path: candidate, reason });
                        continue;
                    }
                    if !wanted(&candidate) {
                        continue;
                    }
                    return Ok(Location { path: candidate, size: metadata.len(), skipped });
                }
                Ok(_) => {
                    skipped.push(Skipped { path: candidate, reason: SkipReason::NotARegularFile })
                }
                // Absence is the ordinary case and says nothing worth reporting.
                Err(source) if source.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => {
                    skipped.push(Skipped { path: candidate, reason: SkipReason::Unreadable });
                }
            }
        }

        Err(Error::NotAvailable { file_name: name, searched: self.directories.clone(), skipped })
    }
}

impl PackageSource for CacheDirSource {
    fn locate(&self, file_name: &PackageFileName) -> Result<Location> {
        self.find(file_name, |_| true)
    }

    fn discard(&self, location: &Location) -> Result<bool> {
        if !self.serves(location.path()) {
            return Ok(false);
        }
        let removed = remove_if_present(location.path())?;
        remove_if_present(&piko_sig::signature_path(location.path()))?;
        Ok(removed)
    }
}

/// The cache directories of an undo: as [`CacheDirSource`], and a refused package stays.
///
/// The default [`PackageSource::discard`] removes nothing.
#[derive(Clone, Debug)]
pub(crate) struct KeptCache(CacheDirSource);

impl KeptCache {
    /// As [`CacheDirSource::new`].
    pub(crate) fn new(directories: impl IntoIterator<Item = PathBuf>) -> Result<Self> {
        CacheDirSource::new(directories).map(Self)
    }
}

impl PackageSource for KeptCache {
    fn locate(&self, file_name: &PackageFileName) -> Result<Location> {
        self.0.locate(file_name)
    }
}

/// The largest number of entries read in one cache directory.
pub(crate) const MAX_CACHE_ENTRIES: usize = 200_000;

/// The package files in `directories` whose name `wanted` accepts, in the order of the directories,
/// then by name.
///
/// At most `max_entries` entries of each directory are read. A directory or a file another user
/// could change is passed over, and so is a directory that cannot be read: a file name that says
/// nothing and a directory that holds nothing are ordinary in a cache.
pub(crate) fn cached_packages(
    directories: &[PathBuf],
    max_entries: usize,
    wanted: impl Fn(&PackageFileName) -> bool,
) -> Vec<(PathBuf, PackageFileName)> {
    let mut packages = Vec::new();
    for directory in directories {
        if piko_db::fs_util::ensure_trusted_directory(directory).is_err() {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(directory) else { continue };
        let mut found: Vec<(PathBuf, PackageFileName)> = entries
            .take(max_entries)
            .filter_map(std::result::Result::ok)
            .filter_map(|entry| {
                let name = entry.file_name();
                // A cache holds signatures, partial downloads and whatever else landed there.
                let name = name.to_str().filter(|name| !name.ends_with(".sig"))?;
                let file_name: PackageFileName = name.parse().ok()?;
                let metadata = wanted(&file_name).then(|| entry.metadata().ok()).flatten()?;
                (metadata.is_file() && distrust(&metadata).is_none())
                    .then(|| (entry.path(), file_name))
            })
            .collect();
        found.sort_by(|left, right| left.0.cmp(&right.0));
        packages.append(&mut found);
    }
    packages
}

/// Fails unless no user other than root and this process's own could change the package file
/// `candidate` found in `directory`, whose `metadata` has been read.
///
/// The file itself, and every directory on the way to it: `directory` and its ancestors. A user
/// who can write any of them can swap the file between two reads. The directories are tested
/// once, and `trusted` records that they passed.
fn check_trusted(
    directory: &Path,
    trusted: &OnceLock<()>,
    candidate: &Path,
    metadata: &std::fs::Metadata,
) -> std::result::Result<(), SkipReason> {
    if let Some(distrust) = distrust(metadata) {
        return Err(SkipReason::Untrusted { path: candidate.to_path_buf(), distrust });
    }
    if trusted.get().is_some() {
        return Ok(());
    }
    match piko_db::fs_util::ensure_trusted_directory(directory) {
        Ok(()) => {
            let _ = trusted.set(());
            Ok(())
        }
        Err(piko_db::Error::Untrusted { path, distrust }) => {
            Err(SkipReason::Untrusted { path, distrust })
        }
        Err(_) => Err(SkipReason::Unreadable),
    }
}

/// The oracle [`piko_db::solve::Plan::assemble`] asks how many bytes a plan will really move.
///
/// This is implemented for this source and deliberately not for [`DownloadingSource`]. The latter
/// answers a miss by downloading it. Using it to compute a download size would therefore download
/// everything the size was meant to measure. Leaving the impl off turns that mistake into a
/// compile error instead of a comment nobody reads.
impl piko_db::solve::PackageCache for CacheDirSource {
    fn is_cached(&self, file_name: &PackageFileName) -> bool {
        self.contains(file_name)
    }

    /// The partial file in the first directory that holds one. A download goes into the first
    /// usable directory, which is the first one in a usual configuration.
    fn partial_len(&self, file_name: &PackageFileName) -> u64 {
        self.directories
            .iter()
            .map(|directory| partial_len_in(directory, file_name))
            .find(|len| *len > 0)
            .unwrap_or(0)
    }
}

/// How many bytes of `file_name` a download into `directory` would resume from, or `0`.
///
/// It counts only a partial file that `piko_db_write::ResumableFile` continues: a regular file,
/// with one link, owned by the effective user. Anything else is removed when the download starts,
/// so all of its bytes cross the network again. Only the metadata is read, never the file.
fn partial_len_in(directory: &Path, file_name: &PackageFileName) -> u64 {
    use std::os::unix::fs::MetadataExt as _;

    let part = piko_db_write::part_path(&directory.join(file_name.to_string()));
    std::fs::symlink_metadata(part)
        .ok()
        .filter(|metadata| {
            metadata.file_type().is_file()
                && metadata.nlink() == 1
                && metadata.uid() == rustix::process::geteuid().as_raw()
        })
        .map_or(0, |metadata| metadata.len())
}

/// Serves the package files named on the command line, and delegates everything else.
///
/// A `pacman -U` target is not in any cache directory, and has no repository to download from. It
/// is addressed the same way every other package is, by [`alpm_types::PackageFileName`] built from
/// its own `.PKGINFO`. This source is what turns that name back into a file.
///
/// # Why a wrapper rather than a step in `Transaction`
///
/// Everything downstream of [`PackageSource::locate`] works on a path: signature checking, the
/// archive walk, conflict detection, extraction. A file target is a *source* rather than a second
/// kind of step, so none of that has to learn about it. It also means a file target cannot
/// accidentally take a shorter route through verification than a downloaded package does.
///
/// A named file wins over a cached or downloadable package of the same name. That is the same
/// precedence [`piko_db::solve::UniverseOptions::files`] gives it when solving. It must be the
/// same in both places. A plan that chose the file, and a source that served the cache copy,
/// would install something the user was never shown.
///
/// # A named file is served from a private copy
///
/// The transaction reads a package three times by path: the signature check, the `.PKGINFO` and
/// member walk, and the extraction. A named file usually sits in a directory its owner can
/// write, such as `~/Downloads`. Read in place, any process of that user could replace it after
/// the signature check and before the extraction, and root would install bytes nobody verified.
/// The owner can also write into the file itself, which no open descriptor protects against.
///
/// So [`PackageSource::locate`] copies the file, and its `.sig` when one is there, into a
/// staging directory this process creates with mode `0700` under a cache directory. The
/// [`Location`] it returns names the copy, so every later read sees the same bytes. The copy
/// gets the protection a downloaded package already has, and no more: both sit in a directory
/// only the transaction's own user can write.
///
/// Each call makes a new copy in a directory of its own, so a second lookup of the same file
/// never reuses bytes another call wrote. The staging directory is removed when this source is
/// dropped. A process that is killed leaves it behind, under a name starting with
/// `piko-staging.`, and nothing reads it again.
#[derive(Debug)]
pub(crate) struct FileSource {
    named: Option<Named>,
    inner: Box<dyn PackageSource>,
}

/// The named files, and the private directory their copies are served from.
#[derive(Debug)]
struct Named {
    files: HashMap<String, PathBuf>,
    staging: tempfile::TempDir,
    copies: AtomicUsize,
}

/// The package source a planned transaction reads from: the named files, each served from a
/// private copy, in front of the cache directories, which download a miss.
///
/// [`crate::TransactionPlan::source`] builds it. It must outlive the commit, because the staged
/// copies of the named files are removed when it is dropped.
#[derive(Debug)]
pub struct PlanSource {
    files: FileSource,
    download_dir: DownloadDir,
}

impl PlanSource {
    /// Puts `files` in front of `downloading`, and stages the named files under the directory
    /// downloads go to.
    pub(crate) fn new(
        named: HashMap<String, PathBuf>,
        downloading: DownloadingSource,
    ) -> Result<Self> {
        let download_dir = downloading.download_dir().clone();
        let files = FileSource::new(named, download_dir.path(), Box::new(downloading))?;
        Ok(Self { files, download_dir })
    }

    /// Where a download will be written, and what was passed over to get there.
    #[must_use]
    pub const fn download_dir(&self) -> &DownloadDir {
        &self.download_dir
    }
}

impl PackageSource for PlanSource {
    fn locate(&self, file_name: &PackageFileName) -> Result<Location> {
        self.files.locate(file_name)
    }

    fn contains(&self, file_name: &PackageFileName) -> bool {
        self.files.contains(file_name)
    }

    fn discard(&self, location: &Location) -> Result<bool> {
        self.files.discard(location)
    }

    fn prefetch(&self, file_names: &[PackageFileName]) -> Result<()> {
        self.files.prefetch(file_names)
    }

    fn prefetch_with(
        &self,
        file_names: &[PackageFileName],
        ready: &(dyn Fn(&PackageFileName) + Sync),
    ) -> Result<()> {
        self.files.prefetch_with(file_names, ready)
    }
}

/// The prefix of the staging directory a [`FileSource`] creates under a cache directory.
pub(crate) const STAGING_PREFIX: &str = "piko-staging.";

impl FileSource {
    /// Wraps `inner`, serving `files` — keyed by the name each one is addressed by — ahead of
    /// it. Copies of `files` are staged under `staging_parent`, which should be the directory
    /// downloads go to.
    ///
    /// No staging directory is created when `files` is empty. The source is then a
    /// pass-through.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if the staging directory cannot be created.
    pub fn new(
        files: HashMap<String, PathBuf>,
        staging_parent: &Path,
        inner: Box<dyn PackageSource>,
    ) -> Result<Self> {
        if files.is_empty() {
            return Ok(Self { named: None, inner });
        }
        // A random name, created by `mkdir`, which fails on any existing path: a name another
        // process chose first is never reused. The mode goes to `mkdir` itself, so the
        // directory is never reachable by another user, not even before a `chmod`. The umask
        // can only narrow it further.
        let staging = tempfile::Builder::new()
            .prefix(STAGING_PREFIX)
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in(staging_parent)
            .map_err(|source| Error::io(staging_parent, IoAction::CreateDir, source))?;
        Ok(Self { named: Some(Named { files, staging, copies: AtomicUsize::new(0) }), inner })
    }

    /// The files named on the command line, keyed by package file name.
    fn files(&self) -> Option<&HashMap<String, PathBuf>> {
        self.named.as_ref().map(|named| &named.files)
    }
}

impl Named {
    /// Copies `original`, and its `.sig` when one is there, into a new directory under the
    /// staging directory. Returns the copy's location.
    fn stage(&self, original: &Path, name: &str) -> Result<Location> {
        // Stat'ed first, so a file that has gone is reported against the path the user typed.
        let metadata = std::fs::metadata(original)
            .map_err(|source| Error::io(original, IoAction::Metadata, source))?;
        if !metadata.is_file() {
            return Err(Error::UnusableSource {
                path: original.to_path_buf(),
                reason: "not a regular file".to_owned(),
            });
        }

        let index = self.copies.fetch_add(1, Ordering::Relaxed);
        let directory = self.staging.path().join(index.to_string());
        std::fs::create_dir(&directory)
            .map_err(|source| Error::io(&directory, IoAction::CreateDir, source))?;
        let staged = directory.join(name);
        let package_limit = crate::extract::PackageLimits::default().compressed_bytes;
        let size =
            copy_bounded(original, &staged, package_limit, crate::PackageLimit::CompressedSize)?;

        let signature = piko_sig::signature_path(original);
        match std::fs::metadata(&signature) {
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => {}
            // Anything else at the `.sig` path is copied, or refused by the copy. Only an absent
            // `.sig` means "unsigned", as the signature check itself decides.
            _ => {
                copy_bounded(
                    &signature,
                    &piko_sig::signature_path(&staged),
                    // The download path refuses a larger one at the same bound.
                    piko_sig::MAX_SIGNATURE_BYTES,
                    crate::PackageLimit::SignatureSize,
                )?;
            }
        }
        Ok(Location { path: staged, size, skipped: Vec::new() })
    }
}

/// Copies `from` to the new file `to`, refusing a source larger than `max` bytes.
///
/// `from` is opened through `piko_db::fs_util::open_following_symlinks`: a path the user named
/// may be a symlink, but a FIFO or a device node is refused rather than read. `to` is created
/// with `O_EXCL` inside a directory this process just created, so nothing else can have put a
/// file or a symlink there.
fn copy_bounded(from: &Path, to: &Path, max: u64, limit: crate::PackageLimit) -> Result<u64> {
    let source = piko_db::fs_util::open_following_symlinks(from).map_err(|error| {
        Error::UnusableSource { path: from.to_path_buf(), reason: piko_db::with_causes(&error) }
    })?;
    let mut destination = std::fs::File::options()
        .write(true)
        .create_new(true)
        .open(to)
        .map_err(|error| Error::io(to, IoAction::Create, error))?;
    let copied = std::io::copy(&mut source.take(max.saturating_add(1)), &mut destination)
        .map_err(|error| Error::io(from, IoAction::Read, error))?;
    if copied > max {
        return Err(Error::PackageLimitExceeded { path: from.to_path_buf(), limit, max });
    }
    Ok(copied)
}

impl PackageSource for FileSource {
    fn locate(&self, file_name: &PackageFileName) -> Result<Location> {
        let name = file_name.to_string();
        let Some(named) = &self.named else { return self.inner.locate(file_name) };
        let Some(original) = named.files.get(&name) else { return self.inner.locate(file_name) };
        named.stage(original, &name)
    }

    fn contains(&self, file_name: &PackageFileName) -> bool {
        self.files().is_some_and(|files| files.contains_key(&file_name.to_string()))
            || self.inner.contains(file_name)
    }

    /// Removes nothing this source staged: the copy goes with the staging directory, and the
    /// user's own file is never the cache's to remove. Anything else is the inner source's.
    fn discard(&self, location: &Location) -> Result<bool> {
        if let Some(named) = &self.named
            && location.path().starts_with(named.staging.path())
        {
            return Ok(false);
        }
        self.inner.discard(location)
    }

    /// Fetches only what this source does not already hold.
    ///
    /// A file named on the command line is never downloaded. Passing its name through would send
    /// `DownloadingSource` looking for a repository it has no target for. That is harmless, but it
    /// would report a download that is not going to happen.
    fn prefetch(&self, file_names: &[PackageFileName]) -> Result<()> {
        self.prefetch_with(file_names, &|_| {})
    }

    /// A named file is never announced, so the caller's own pass checks it.
    fn prefetch_with(
        &self,
        file_names: &[PackageFileName],
        ready: &(dyn Fn(&PackageFileName) + Sync),
    ) -> Result<()> {
        let remaining: Vec<PackageFileName> = file_names
            .iter()
            .filter(|file_name| {
                !self.files().is_some_and(|files| files.contains_key(&file_name.to_string()))
            })
            .cloned()
            .collect();
        if remaining.is_empty() {
            return Ok(());
        }
        self.inner.prefetch_with(&remaining, ready)
    }
}

/// A file already on disk contributes nothing to a plan's download size.
///
/// [`piko_db::solve::Solvable::download_size`] already answers `None` for a file candidate, so
/// this is never the reason a file counts zero. It exists for a caller that wraps its cache in a
/// `FileSource` and passes the result as the size oracle. That caller gets a consistent answer
/// either way.
impl piko_db::solve::PackageCache for FileSource {
    fn is_cached(&self, file_name: &PackageFileName) -> bool {
        self.contains(file_name)
    }
}

/// Where one package file can be downloaded from, and under what policy.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct DownloadTarget {
    /// The repository this file belongs to, for naming it in an error.
    pub repo_name: String,
    /// `Server`/`CacheServer`, tried in order.
    pub servers: Vec<String>,
    /// How many entries at the front of [`Self::servers`] are `CacheServer`s, whose errors do
    /// not make piko skip their host: see [`piko_net::PackageFetch::cache_servers`].
    pub cache_servers: usize,
    /// Whether — and how — the package's signature should be checked.
    ///
    /// This only decides whether a `.sig` is downloaded alongside the package, and whether a
    /// package without one is worth having. The policy of a package whose database publishes its
    /// signature says `optional`, because the `.sig` is not what verifies it. The actual check
    /// happens later, in [`crate::transaction::Transaction::verify`]'s own
    /// `policy_overrides`. See that module for why the two stay separate instead of verifying
    /// here too.
    pub policy: piko_sig::Policy,
    /// `%CSIZE%`: what the download is expected to weigh.
    ///
    /// Three readers. The download is refused once it goes past this size. The scheduler
    /// downloads the largest packages first. And, when [`DownloadingSource::check_space`] is
    /// on, the disk-space check sums it over the batch. The first reader is what makes that sum
    /// the most a mirror can write, rather than an estimate.
    pub size: u64,
}

/// Finds package files in the cache; downloads a miss before reporting one.
///
/// This wraps a [`CacheDirSource`]. A cache hit is served exactly as that source serves it. A
/// miss is looked up in `targets` and, if found, downloaded through `piko-net` into the first
/// *usable* configured cache directory. That is [`select_download_dir`], pacman's own convention
/// for a download's destination. It comes back as an ordinary [`Location`].
///
/// A cached package that lacks the `.sig` its `SigLevel` requires is a miss too, and only the
/// `.sig` is downloaded when the package is where a download goes. Served as it is, the package
/// would be refused by every run, and nothing would ever get its signature. libalpm downloads
/// both again (`sync.c:751`), and does so under `PackageOptional` too. That policy accepts the
/// package as it is, so piko asks for nothing.
/// **Nothing is verified here** — see
/// `piko_net::Refresher::fetch_package_with_progress`'s documentation for why that
/// responsibility stays with whoever calls `Keyring::check` afterward.
pub struct DownloadingSource {
    cache: CacheDirSource,
    download_dir: DownloadDir,
    check_space: bool,
    refresher: piko_net::Refresher,
    targets: HashMap<String, DownloadTarget>,
    cancel: piko_net::Cancel,
    concurrency: piko_net::Concurrency,
    progress: Box<dyn Fn(piko_net::Event) + Send + Sync>,
}

impl fmt::Debug for DownloadingSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DownloadingSource")
            .field("cache", &self.cache)
            .field("download_dir", &self.download_dir)
            .field("targets", &self.targets)
            .field("cancel", &self.cancel)
            .field("concurrency", &self.concurrency)
            .finish_non_exhaustive()
    }
}

impl DownloadingSource {
    /// Builds a source over `directories`, searched in order exactly as [`CacheDirSource`]
    /// searches them. A miss named in `targets` is downloaded into the first usable one.
    ///
    /// This is where [`select_download_dir`] runs, and the only place it does. The directory it
    /// may create is created here rather than in [`CacheDirSource::new`]. So a command that only
    /// reads the cache never writes to disk.
    ///
    /// Every download is confined and bounded by `downloads`: see [`piko_net::DownloadSettings`].
    ///
    /// `progress` is called synchronously for every download event. This is the same narrow
    /// exception `piko-net` documents on [`piko_net::Event`].
    ///
    /// # Errors
    ///
    /// [`Error::UnusableSource`] if `directories` is empty, for the same reason
    /// [`CacheDirSource::new`] refuses it. [`Error::NoWritableCacheDir`] if none of them can
    /// receive a download.
    pub fn new(
        directories: impl IntoIterator<Item = PathBuf>,
        targets: HashMap<String, DownloadTarget>,
        cancel: piko_net::Cancel,
        concurrency: piko_net::Concurrency,
        downloads: piko_net::DownloadSettings,
        progress: impl Fn(piko_net::Event) + Send + Sync + 'static,
    ) -> Result<Self> {
        // `CacheDirSource::new` refuses an empty list, so the selection never sees one.
        let cache = CacheDirSource::new(directories)?;
        let download_dir = select_download_dir(cache.directories())?;
        Ok(Self {
            cache,
            download_dir,
            refresher: piko_net::Refresher::from_settings(downloads),
            check_space: false,
            targets,
            cancel,
            concurrency,
            progress: Box::new(progress),
        })
    }

    /// Refuses a batch of downloads unless the chosen directory can hold it —
    /// `pacman.conf`'s `CheckSpace`, on the download side.
    ///
    /// Off by default, as it is in libalpm. Separate from [`crate::Transaction::check_space`],
    /// because the two weigh different things against different filesystems. This one weighs the
    /// compressed archives against the cache directory. That one weighs the extracted payload
    /// against the root. `pacman -Sw` runs this and not that, because `download_files` sits ahead
    /// of the `DOWNLOADONLY` return.
    #[must_use]
    pub const fn check_space(mut self, enabled: bool) -> Self {
        self.check_space = enabled;
        self
    }

    /// Where a download will be written, and what was passed over to get there.
    #[must_use]
    pub const fn download_dir(&self) -> &DownloadDir {
        &self.download_dir
    }

    /// The cached copy of `file_name` that needs no download.
    fn on_hand(&self, file_name: &PackageFileName) -> Result<Location> {
        let signed = |path: &Path| piko_sig::signature_path(path).is_file();
        let required = self.requires_signature(file_name);
        self.cache.find(file_name, |path| !required || signed(path))
    }

    /// Whether `file_name` must have a `.sig` beside it that a server can supply.
    fn requires_signature(&self, file_name: &PackageFileName) -> bool {
        self.targets.get(&file_name.to_string()).is_some_and(|target| {
            target.policy.check && !target.policy.optional && !target.servers.is_empty()
        })
    }

    /// The download of `file_name` from `target`: of its `.sig` alone, when the package itself is
    /// in the download directory already.
    fn fetch_of<'a>(
        &self,
        file_name: &'a PackageFileName,
        target: &'a DownloadTarget,
    ) -> piko_net::PackageFetch<'a> {
        let directory = self.download_dir.path();
        let in_place = self.requires_signature(file_name)
            && self
                .cache
                .find(file_name, |path| path.parent() == Some(directory))
                .is_ok_and(|location| location.size() == target.size);
        piko_net::PackageFetch::new(file_name, &target.repo_name, &target.servers, target.policy)
            .with_cache_servers(target.cache_servers)
            .with_size(Some(target.size))
            .with_signature_only(in_place)
    }
}

impl PackageSource for DownloadingSource {
    fn locate(&self, file_name: &PackageFileName) -> Result<Location> {
        let skipped = match self.on_hand(file_name) {
            Ok(location) => return Ok(location),
            Err(Error::NotAvailable { skipped, .. }) => skipped,
            Err(other) => return Err(other),
        };

        let name = file_name.to_string();
        let Some(target) = self.targets.get(&name) else {
            return Err(Error::NotAvailable {
                file_name: name,
                searched: self.cache.directories().to_vec(),
                skipped,
            });
        };

        let path = self
            .refresher
            .fetch_package_with_progress(
                self.download_dir.path(),
                self.fetch_of(file_name, target),
                &self.cancel,
                self.progress.as_ref(),
            )
            .map_err(Error::Download)?;
        let metadata = std::fs::metadata(&path)
            .map_err(|source| Error::io(&path, IoAction::Metadata, source))?;
        Ok(Location { path, size: metadata.len(), skipped })
    }

    /// Whether the package is *already* available, without fetching it.
    ///
    /// The inherited default is `locate(...).is_ok()`. That is right for a source that only
    /// looks, and wrong here, because [`DownloadingSource::locate`] answers a miss by
    /// downloading it. A question about what is on hand would transfer the file it asked about
    /// — the opposite of what `_alpm_filecache_exists` (`util.c:891`) means. So this asks the
    /// cache and nothing else.
    fn contains(&self, file_name: &PackageFileName) -> bool {
        self.on_hand(file_name).is_ok()
    }

    /// Downloads every cache miss in `file_names` at once, so the `locate` calls that follow
    /// find them already there.
    ///
    /// A name with no [`DownloadTarget`] is skipped rather than reported. `locate` says what is
    /// wrong with it far better, and avoiding that duplicate report is why this method exists.
    /// See the trait's documentation for why nothing but cancellation comes back from here.
    fn prefetch(&self, file_names: &[PackageFileName]) -> Result<()> {
        self.prefetch_with(file_names, &|_| {})
    }

    /// Announces what the cache holds already once the downloads are about to start, then each
    /// package as it arrives.
    fn prefetch_with(
        &self,
        file_names: &[PackageFileName],
        ready: &(dyn Fn(&PackageFileName) + Sync),
    ) -> Result<()> {
        let (cached, missing): (Vec<_>, Vec<_>) =
            file_names.iter().partition(|file_name| self.on_hand(file_name).is_ok());
        // Deduplicated: a batch refuses to fetch one destination twice. Two workers would
        // otherwise race for the same atomic-write temporary.
        let mut seen = std::collections::HashSet::new();
        let wanted: Vec<piko_net::PackageFetch<'_>> = missing
            .into_iter()
            .filter_map(|file_name| {
                let name = file_name.to_string();
                let target = self.targets.get(&name)?;
                seen.insert(name).then(|| self.fetch_of(file_name, target))
            })
            .collect();
        if wanted.is_empty() {
            return Ok(());
        }

        // Before the first byte is written, over exactly the files that will really be
        // fetched. A package already in the cache never reaches `wanted`. libalpm reaches the
        // same set through `find_dl_candidates`, and discounts a partial `.part` file on top,
        // because the download resumes after it. So does this.
        if self.check_space {
            let directory = self.download_dir.path();
            crate::space::check_download(
                directory,
                wanted.iter().filter(|fetch| !fetch.signature_only).filter_map(|fetch| {
                    let size = fetch.size?;
                    Some(size.saturating_sub(partial_len_in(directory, fetch.file_name)))
                }),
            )?;
        }

        for file_name in cached {
            ready(file_name);
        }
        let results = self.refresher.fetch_packages_with(
            self.download_dir.path(),
            &wanted,
            self.concurrency,
            &self.cancel,
            self.progress.as_ref(),
            &|index| {
                if let Some(fetch) = wanted.get(index) {
                    ready(fetch.file_name);
                }
            },
        );
        for result in results {
            if let Err(error @ piko_net::Error::Cancelled) = result {
                return Err(Error::Download(error));
            }
        }
        Ok(())
    }

    /// A download lands in one of the cache's own directories, so the cache decides.
    fn discard(&self, location: &Location) -> Result<bool> {
        self.cache.discard(location)
    }
}

#[cfg(test)]
#[expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a failing assertion in a test should abort it loudly"
)]
mod tests {
    use std::str::FromStr as _;

    use super::*;

    const PACKAGE: &str = "foo-1.0.0-1-x86_64.pkg.tar.zst";

    #[test]
    fn a_named_file_that_cannot_be_opened_says_why() {
        let dir = tempfile::tempdir().unwrap();
        let limit = crate::PackageLimit::CompressedSize;
        let error = copy_bounded(&dir.path().join("absent"), &dir.path().join("copy"), 1, limit)
            .unwrap_err();
        assert!(error.to_string().contains("No such file or directory"), "{error}");
    }

    /// A named file wins over a copy of the same package in a cache directory.
    ///
    /// The plan chose the file, so the source has to serve the file. If the two ever
    /// disagreed, `piko install ./foo.pkg.tar.zst` would install the cached build while
    /// showing the user the one they named.
    #[test]
    fn a_named_file_wins_over_a_cache_copy_of_the_same_package() {
        let cache_dir = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::write(cache_dir.path().join(PACKAGE), b"the cached build").unwrap();
        let named = elsewhere.path().join("renamed-on-disk.pkg.tar.zst");
        std::fs::write(&named, b"the build the user named").unwrap();

        let inner = CacheDirSource::new([cache_dir.path().to_path_buf()]).unwrap();
        let source = named_source(&named, cache_dir.path(), inner);

        let located = source.locate(&file_name()).unwrap();
        assert_eq!(std::fs::read(located.path()).unwrap(), b"the build the user named");
        assert!(source.contains(&file_name()));
    }

    /// Anything not named falls through unchanged, so wrapping a source costs nothing when no
    /// file was named. Nothing is staged either.
    #[test]
    fn an_unnamed_package_falls_through_to_the_inner_source() {
        let cache_dir = tempfile::tempdir().unwrap();
        std::fs::write(cache_dir.path().join(PACKAGE), b"the cached build").unwrap();
        let staging_parent = tempfile::tempdir().unwrap();

        let inner = CacheDirSource::new([cache_dir.path().to_path_buf()]).unwrap();
        let source =
            FileSource::new(HashMap::new(), staging_parent.path(), Box::new(inner)).unwrap();

        assert_eq!(source.locate(&file_name()).unwrap().path(), cache_dir.path().join(PACKAGE));
        assert_eq!(std::fs::read_dir(staging_parent.path()).unwrap().count(), 0);
    }

    /// A named file that has since been deleted is reported against its own path. It is not
    /// reported as a cache miss listing directories the user never mentioned.
    #[test]
    fn a_named_file_that_vanished_is_reported_against_its_own_path() {
        let cache_dir = tempfile::tempdir().unwrap();
        let inner = CacheDirSource::new([cache_dir.path().to_path_buf()]).unwrap();
        let gone = cache_dir.path().join("gone.pkg.tar.zst");
        let source = named_source(&gone, cache_dir.path(), inner);

        let error = source.locate(&file_name()).unwrap_err();
        let Error::Io { path, .. } = &error else {
            panic!("expected an I/O error naming the file, got {error:?}");
        };
        assert_eq!(path, &gone);
    }

    /// A `FileSource` serving `named` as [`PACKAGE`], staging under `staging_parent`.
    fn named_source(named: &Path, staging_parent: &Path, inner: CacheDirSource) -> FileSource {
        FileSource::new(
            HashMap::from([(PACKAGE.to_owned(), named.to_path_buf())]),
            staging_parent,
            Box::new(inner),
        )
        .unwrap()
    }

    /// The located file is a private copy. The user's file can be rewritten in place or
    /// replaced after the lookup, and the bytes the transaction goes on to read do not change.
    #[test]
    fn a_named_file_is_served_from_a_private_copy_later_changes_do_not_reach() {
        let staging_parent = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let named = downloads.path().join("foo.pkg.tar.zst");
        std::fs::write(&named, b"the bytes that were verified").unwrap();
        let inner = CacheDirSource::new([staging_parent.path().to_path_buf()]).unwrap();
        let source = named_source(&named, staging_parent.path(), inner);

        let located = source.locate(&file_name()).unwrap();
        assert_ne!(located.path(), named);
        assert!(located.path().starts_with(staging_parent.path()));
        assert_eq!(located.path().file_name().unwrap(), PACKAGE);
        assert_eq!(located.size(), 28);

        // Rewritten in place, then replaced by a rename: both leave the copy alone.
        std::fs::write(&named, b"something else").unwrap();
        let replacement = downloads.path().join("replacement");
        std::fs::write(&replacement, b"something else again").unwrap();
        std::fs::rename(&replacement, &named).unwrap();
        assert_eq!(std::fs::read(located.path()).unwrap(), b"the bytes that were verified");

        // Only this process's user can reach the copy.
        let staging = located.path().parent().unwrap().parent().unwrap();
        assert!(staging.file_name().unwrap().to_str().unwrap().starts_with(STAGING_PREFIX));
        let mode = std::fs::metadata(staging).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }

    /// The `.sig` beside the named file is copied beside the staged one, where the signature
    /// check looks for it. A file with no `.sig` gets none.
    #[test]
    fn the_signature_is_staged_beside_the_copy() {
        let staging_parent = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let named = downloads.path().join("foo.pkg.tar.zst");
        std::fs::write(&named, b"package").unwrap();
        let inner = CacheDirSource::new([staging_parent.path().to_path_buf()]).unwrap();
        let source = named_source(&named, staging_parent.path(), inner);

        let unsigned = source.locate(&file_name()).unwrap();
        assert!(!piko_sig::signature_path(unsigned.path()).exists());

        std::fs::write(piko_sig::signature_path(&named), b"signature").unwrap();
        let signed = source.locate(&file_name()).unwrap();
        assert_ne!(signed.path(), unsigned.path(), "each lookup makes a copy of its own");
        assert_eq!(std::fs::read(piko_sig::signature_path(signed.path())).unwrap(), b"signature");
    }

    /// A directory where the `.sig` should be is refused, not read as "unsigned".
    #[test]
    fn a_signature_path_that_is_not_a_file_is_refused() {
        let staging_parent = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let named = downloads.path().join("foo.pkg.tar.zst");
        std::fs::write(&named, b"package").unwrap();
        std::fs::create_dir(piko_sig::signature_path(&named)).unwrap();
        let inner = CacheDirSource::new([staging_parent.path().to_path_buf()]).unwrap();
        let source = named_source(&named, staging_parent.path(), inner);

        let error = source.locate(&file_name()).unwrap_err();
        assert!(matches!(error, Error::UnusableSource { .. }), "{error:?}");
    }

    /// The staging directory goes with the source, copies and all.
    #[test]
    fn the_staging_directory_is_removed_with_the_source() {
        let staging_parent = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let named = downloads.path().join("foo.pkg.tar.zst");
        std::fs::write(&named, b"package").unwrap();
        let inner = CacheDirSource::new([staging_parent.path().to_path_buf()]).unwrap();
        let source = named_source(&named, staging_parent.path(), inner);
        source.locate(&file_name()).unwrap();
        assert_eq!(std::fs::read_dir(staging_parent.path()).unwrap().count(), 1);

        drop(source);
        assert_eq!(std::fs::read_dir(staging_parent.path()).unwrap().count(), 0);
    }

    /// A refused cache file goes, with its `.sig`, so the next run downloads it again.
    #[test]
    fn a_cache_source_discards_the_file_it_served_and_its_signature() {
        let cache_dir = tempfile::tempdir().unwrap();
        std::fs::write(cache_dir.path().join(PACKAGE), b"refused").unwrap();
        std::fs::write(cache_dir.path().join(format!("{PACKAGE}.sig")), b"sig").unwrap();
        let source = CacheDirSource::new([cache_dir.path().to_path_buf()]).unwrap();

        let located = source.locate(&file_name()).unwrap();
        assert!(source.discard(&located).unwrap());
        assert!(!cache_dir.path().join(PACKAGE).exists());
        assert!(!cache_dir.path().join(format!("{PACKAGE}.sig")).exists());
        assert!(!source.discard(&located).unwrap(), "nothing is left to remove");
    }

    /// A path outside the source's own directories is never removed.
    #[test]
    fn a_cache_source_removes_nothing_outside_its_directories() {
        let cache_dir = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let foreign = elsewhere.path().join(PACKAGE);
        std::fs::write(&foreign, b"not the cache's").unwrap();
        let source = CacheDirSource::new([cache_dir.path().to_path_buf()]).unwrap();

        let location = Location { path: foreign.clone(), size: 0, skipped: Vec::new() };
        assert!(!source.discard(&location).unwrap());
        assert!(foreign.exists());
    }

    /// A named file is the user's. Discarding its staged copy removes neither the copy early
    /// nor the user's file.
    #[test]
    fn a_file_source_never_discards_a_named_file() {
        let staging_parent = tempfile::tempdir().unwrap();
        let downloads = tempfile::tempdir().unwrap();
        let named = downloads.path().join("foo.pkg.tar.zst");
        std::fs::write(&named, b"the user's").unwrap();
        let inner = CacheDirSource::new([staging_parent.path().to_path_buf()]).unwrap();
        let source = named_source(&named, staging_parent.path(), inner);

        let located = source.locate(&file_name()).unwrap();
        assert!(!source.discard(&located).unwrap());
        assert!(named.exists());
        assert!(located.path().exists());
    }

    /// Sets `path`'s mode, so a test can build a directory the selection must pass over.
    fn chmod(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn the_first_usable_cache_directory_is_chosen() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();

        let chosen =
            select_download_dir(&[first.path().to_path_buf(), second.path().to_path_buf()])
                .unwrap();

        assert_eq!(chosen.path(), first.path());
        assert!(!chosen.created());
        assert!(chosen.rejected().is_empty());
    }

    /// `_alpm_makepath` creates every missing parent, so this does too.
    #[test]
    fn a_missing_cache_directory_is_created_and_reported() {
        let dir = tempfile::tempdir().unwrap();
        let wanted = dir.path().join("var/cache/pacman/pkg");

        let chosen = select_download_dir(std::slice::from_ref(&wanted)).unwrap();

        assert_eq!(chosen.path(), wanted);
        assert!(chosen.created());
        assert!(wanted.is_dir());
        let mode = std::fs::metadata(&wanted).unwrap().permissions().mode() & 0o777;
        // `0o755` before the umask, which only takes bits away.
        assert_eq!(mode & !0o755, 0, "{mode:o} has a bit 0o755 does not");
    }

    /// A directory created under an ancestor another user could write is tested as an existing
    /// one is: that user can rename it away and put another in its place.
    #[test]
    fn a_created_cache_directory_under_an_untrusted_ancestor_is_passed_over() {
        let dir = tempfile::tempdir().unwrap();
        let open = dir.path().join("open");
        std::fs::create_dir(&open).unwrap();
        chmod(&open, 0o777);
        let wanted = open.join("pkg");
        let good = tempfile::tempdir().unwrap();

        let chosen = select_download_dir(&[wanted.clone(), good.path().to_path_buf()]).unwrap();

        assert_eq!(chosen.path(), good.path());
        assert!(!chosen.created());
        assert_eq!(chosen.rejected().len(), 1);
        let rejected = chosen.rejected().first().unwrap();
        assert_eq!(rejected.path, wanted);
        assert!(
            matches!(&rejected.reason, RejectionReason::Untrusted { path, .. } if *path == open),
            "got {rejected:?}"
        );
    }

    #[test]
    fn a_cache_directory_that_is_a_file_is_passed_over() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("not-a-dir");
        std::fs::write(&file, b"").unwrap();
        let good = tempfile::tempdir().unwrap();

        let chosen = select_download_dir(&[file.clone(), good.path().to_path_buf()]).unwrap();

        assert_eq!(chosen.path(), good.path());
        assert_eq!(
            chosen.rejected(),
            [RejectedCacheDir { path: file, reason: RejectionReason::NotADirectory }]
        );
    }

    /// libalpm asks two questions about write access, in this order. May this process write here
    /// (`util.c:925`)? Then, does the directory carry any write bit at all (`util.c:928`)? The
    /// order decides which reason a `0o500` directory reports. An ordinary process is refused by
    /// the first. root, and anything holding `CAP_DAC_OVERRIDE`, passes it and is refused by the
    /// second. Either way the directory is passed over, which is the property that matters. So
    /// this pins the skip, and accepts the reason the running process implies.
    #[test]
    fn a_cache_directory_that_cannot_be_written_into_is_passed_over() {
        let locked = tempfile::tempdir().unwrap();
        chmod(locked.path(), 0o500);
        let writable_anyway = std::fs::File::create(locked.path().join("probe")).is_ok();
        let good = tempfile::tempdir().unwrap();

        let chosen =
            select_download_dir(&[locked.path().to_path_buf(), good.path().to_path_buf()]).unwrap();

        assert_eq!(chosen.path(), good.path());
        assert_eq!(chosen.rejected().len(), 1);
        let rejected = chosen.rejected().first().unwrap();
        assert_eq!(rejected.path, locked.path());
        let expected = if writable_anyway {
            RejectionReason::NoWriteBits
        } else {
            RejectionReason::NotWritable
        };
        assert_eq!(rejected.reason, expected);
        chmod(locked.path(), 0o700);
    }

    #[test]
    fn a_cache_directory_that_cannot_be_created_is_passed_over() {
        let parent = tempfile::tempdir().unwrap();
        chmod(parent.path(), 0o500);
        let wanted = parent.path().join("pkg");
        if std::fs::create_dir(&wanted).is_ok() {
            chmod(parent.path(), 0o700);
            return;
        }
        let good = tempfile::tempdir().unwrap();

        let chosen = select_download_dir(&[wanted, good.path().to_path_buf()]).unwrap();

        assert_eq!(chosen.path(), good.path());
        assert_eq!(chosen.rejected().len(), 1);
        assert!(matches!(
            chosen.rejected().first().map(|r| r.reason.clone()),
            Some(RejectionReason::CreateFailed(_))
        ));
        chmod(parent.path(), 0o700);
    }

    /// `_alpm_makepath` treats `EEXIST` as success, so libalpm accepts a dangling symlink and
    /// fails at the first transfer instead. `create_dir_all` re-checks `is_dir`, so this is
    /// passed over.
    #[test]
    fn a_dangling_symlink_cache_directory_is_passed_over() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("cache");
        std::os::unix::fs::symlink(dir.path().join("absent"), &link).unwrap();
        let good = tempfile::tempdir().unwrap();

        let chosen = select_download_dir(&[link, good.path().to_path_buf()]).unwrap();

        assert_eq!(chosen.path(), good.path());
        assert_eq!(chosen.rejected().len(), 1);
    }

    /// Only the chosen directory is created. A later one is never touched.
    #[test]
    fn a_directory_after_the_chosen_one_is_never_created() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first");
        let second = dir.path().join("second");

        let chosen = select_download_dir(&[first.clone(), second.clone()]).unwrap();

        assert_eq!(chosen.path(), first);
        assert!(first.is_dir());
        assert!(!second.exists());
    }

    #[test]
    fn no_usable_cache_directory_is_an_error_naming_every_rejection() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a-file");
        std::fs::write(&file, b"").unwrap();
        let locked = tempfile::tempdir().unwrap();
        chmod(locked.path(), 0o500);

        let error = select_download_dir(&[file.clone(), locked.path().to_path_buf()]).unwrap_err();

        let message = error.to_string();
        assert!(message.contains(&file.display().to_string()), "{message}");
        assert!(message.contains(&locked.path().display().to_string()), "{message}");
        assert!(message.contains("not a directory"), "{message}");
        // "not writable" for an ordinary process, "no write bits set" under
        // `CAP_DAC_OVERRIDE`; both name the same refusal.
        assert!(
            message.contains("not writable") || message.contains("no write bits set"),
            "{message}"
        );
        chmod(locked.path(), 0o700);
    }

    /// The search list is a different question from the write destination. A cache that
    /// cannot receive a download is still read, so a package already in it is never fetched
    /// again.
    #[test]
    fn the_search_list_keeps_every_directory_when_one_is_not_writable() {
        let locked = tempfile::tempdir().unwrap();
        write(locked.path(), PACKAGE, b"cached");
        chmod(locked.path(), 0o500);
        let good = tempfile::tempdir().unwrap();

        let source = DownloadingSource::new(
            [locked.path().to_path_buf(), good.path().to_path_buf()],
            HashMap::new(),
            piko_net::Cancel::default(),
            piko_net::Concurrency::new(1),
            piko_net::DownloadSettings::unconfined(),
            |_| {},
        )
        .unwrap();

        assert_eq!(source.download_dir().path(), good.path());
        assert_eq!(source.cache.directories().len(), 2);
        // The unwritable directory is still searched, so the cached package is found there.
        assert_eq!(source.locate(&file_name()).unwrap().path(), locked.path().join(PACKAGE));
        chmod(locked.path(), 0o700);
    }

    fn file_name() -> PackageFileName {
        PackageFileName::from_str(PACKAGE).unwrap()
    }

    fn write(dir: &Path, name: &str, contents: &[u8]) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, contents).unwrap();
        path
    }

    #[test]
    fn finds_a_cached_package() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), PACKAGE, b"not really a package");

        let source = CacheDirSource::new([dir.path().to_path_buf()]).unwrap();
        let location = source.locate(&file_name()).unwrap();
        assert_eq!(location.path(), path);
        assert_eq!(location.size(), 20);
        assert!(location.skipped().is_empty());
        assert!(source.contains(&file_name()));
    }

    /// A download resumes after the bytes of a partial file, so those bytes are not counted
    /// again. A partial file the download would not continue counts nothing.
    #[test]
    fn a_partial_file_reduces_the_download_size() {
        use piko_db::solve::PackageCache as _;

        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        write(second.path(), &format!("{PACKAGE}.part"), &[0_u8; 120]);
        let source =
            CacheDirSource::new([first.path().to_path_buf(), second.path().to_path_buf()]).unwrap();
        assert_eq!(source.partial_len(&file_name()), 120);
        assert_eq!(partial_len_in(first.path(), &file_name()), 0);

        let target = write(first.path(), "elsewhere", &[0_u8; 50]);
        std::os::unix::fs::symlink(target, first.path().join(format!("{PACKAGE}.part"))).unwrap();
        assert_eq!(partial_len_in(first.path(), &file_name()), 0, "a link was counted");
    }

    #[test]
    fn reports_where_it_looked_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        let source = CacheDirSource::new([dir.path().to_path_buf()]).unwrap();

        let err = source.locate(&file_name()).unwrap_err();
        assert!(matches!(err, Error::NotAvailable { .. }), "got {err:?}");
        assert!(err.to_string().contains(&dir.path().display().to_string()));
        assert!(!source.contains(&file_name()));
    }

    /// Cache directories are a priority list, exactly like repositories.
    #[test]
    fn searches_directories_in_order() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        write(first.path(), PACKAGE, b"first");
        write(second.path(), PACKAGE, b"second");

        let source =
            CacheDirSource::new([first.path().to_path_buf(), second.path().to_path_buf()]).unwrap();
        assert_eq!(source.locate(&file_name()).unwrap().path(), first.path().join(PACKAGE));
    }

    #[test]
    fn falls_through_to_a_later_directory() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        write(second.path(), PACKAGE, b"second");

        let source =
            CacheDirSource::new([first.path().to_path_buf(), second.path().to_path_buf()]).unwrap();
        assert_eq!(source.locate(&file_name()).unwrap().path(), second.path().join(PACKAGE));
    }

    /// A directory named like a package must not stop the search. It must also be reported, or
    /// the user sees "not found" while staring at something with the right name.
    #[test]
    fn skips_a_non_regular_candidate_and_says_so() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        std::fs::create_dir(first.path().join(PACKAGE)).unwrap();
        write(second.path(), PACKAGE, b"second");

        let source =
            CacheDirSource::new([first.path().to_path_buf(), second.path().to_path_buf()]).unwrap();
        let location = source.locate(&file_name()).unwrap();
        assert_eq!(location.path(), second.path().join(PACKAGE));
        assert_eq!(
            location.skipped(),
            [Skipped { path: first.path().join(PACKAGE), reason: SkipReason::NotARegularFile }]
        );
    }

    /// A package in a directory others can write is skipped, and the search goes on. Anyone
    /// who can write there could replace it between the signature check and the extraction.
    #[test]
    fn a_package_in_a_directory_others_can_write_is_skipped() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        write(first.path(), PACKAGE, b"planted");
        write(second.path(), PACKAGE, b"second");
        for mode in [0o777, 0o1777, 0o775] {
            chmod(first.path(), mode);

            let source =
                CacheDirSource::new([first.path().to_path_buf(), second.path().to_path_buf()])
                    .unwrap();
            let location = source.locate(&file_name()).unwrap();
            assert_eq!(location.path(), second.path().join(PACKAGE), "mode {mode:o}");
            assert_eq!(
                location.skipped(),
                [Skipped {
                    path: first.path().join(PACKAGE),
                    reason: SkipReason::Untrusted {
                        path: first.path().to_path_buf(),
                        distrust: Distrust::GroupOrOtherWritable { mode },
                    },
                }]
            );
        }
        chmod(first.path(), 0o700);
    }

    /// A package in a trusted directory below one others can write is skipped too: that user
    /// could rename the cache directory away between two reads.
    #[test]
    fn a_package_below_a_directory_others_can_write_is_skipped() {
        let top = tempfile::tempdir().unwrap();
        let cache = top.path().join("shared").join("pkg");
        std::fs::create_dir_all(&cache).unwrap();
        write(&cache, PACKAGE, b"planted");
        chmod(&top.path().join("shared"), 0o777);

        let source = CacheDirSource::new([cache.clone()]).unwrap();
        let err = source.locate(&file_name()).unwrap_err();
        chmod(&top.path().join("shared"), 0o755);
        let Error::NotAvailable { skipped, .. } = &err else { panic!("got {err:?}") };
        assert_eq!(
            skipped,
            &[Skipped {
                path: cache.join(PACKAGE),
                reason: SkipReason::Untrusted {
                    path: top.path().join("shared"),
                    distrust: Distrust::GroupOrOtherWritable { mode: 0o777 },
                },
            }]
        );
    }

    /// A package file others can write is skipped, in a directory that is itself trusted.
    #[test]
    fn a_package_file_others_can_write_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), PACKAGE, b"planted");
        chmod(&path, 0o666);

        let source = CacheDirSource::new([dir.path().to_path_buf()]).unwrap();
        let err = source.locate(&file_name()).unwrap_err();
        let Error::NotAvailable { skipped, .. } = &err else { panic!("got {err:?}") };
        assert_eq!(
            skipped,
            &[Skipped {
                path: path.clone(),
                reason: SkipReason::Untrusted {
                    path,
                    distrust: Distrust::GroupOrOtherWritable { mode: 0o666 },
                },
            }]
        );
        assert!(err.to_string().contains("writable by its group or others (mode 0666)"), "{err}");
    }

    /// A directory others can write is not chosen for a download either, or the fresh copy
    /// would be skipped as soon as it landed.
    #[test]
    fn a_cache_directory_others_can_write_is_passed_over_for_downloads() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        chmod(first.path(), 0o1777);

        let chosen =
            select_download_dir(&[first.path().to_path_buf(), second.path().to_path_buf()])
                .unwrap();
        assert_eq!(chosen.path(), second.path());
        assert_eq!(
            chosen.rejected(),
            [RejectedCacheDir {
                path: first.path().to_path_buf(),
                reason: RejectionReason::Untrusted {
                    path: first.path().to_path_buf(),
                    distrust: Distrust::GroupOrOtherWritable { mode: 0o1777 },
                },
            }]
        );
        chmod(first.path(), 0o700);
    }

    /// Root and this process's own user are trusted owners; the mode is what decides.
    #[test]
    fn distrust_reads_the_owner_and_the_group_and_other_write_bits() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(distrust(&std::fs::metadata(dir.path()).unwrap()), None);
        assert_eq!(distrust(&std::fs::metadata("/").unwrap()), None, "root owns /");
        chmod(dir.path(), 0o720);
        assert_eq!(
            distrust(&std::fs::metadata(dir.path()).unwrap()),
            Some(Distrust::GroupOrOtherWritable { mode: 0o720 })
        );
        chmod(dir.path(), 0o700);
    }

    #[test]
    fn a_non_regular_candidate_alone_is_not_found_but_is_explained() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(PACKAGE)).unwrap();

        let source = CacheDirSource::new([dir.path().to_path_buf()]).unwrap();
        let err = source.locate(&file_name()).unwrap_err();
        assert!(err.to_string().contains("not a regular file"), "{err}");
    }

    /// A link to a real package is skipped, and the next directory serves the package. libalpm
    /// follows the link.
    #[test]
    fn a_symlink_to_a_real_package_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        let target = write(store.path(), "real.pkg.tar.zst", b"payload");
        std::os::unix::fs::symlink(&target, dir.path().join(PACKAGE)).unwrap();
        write(second.path(), PACKAGE, b"second");

        let source =
            CacheDirSource::new([dir.path().to_path_buf(), second.path().to_path_buf()]).unwrap();
        let location = source.locate(&file_name()).unwrap();
        assert_eq!(location.path(), second.path().join(PACKAGE));
        assert_eq!(
            location.skipped(),
            [Skipped { path: dir.path().join(PACKAGE), reason: SkipReason::SymbolicLink }]
        );
    }

    /// A dangling symlink is skipped as a link, not taken for absence.
    #[test]
    fn a_dangling_symlink_is_not_a_package() {
        let dir = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(dir.path().join("nowhere"), dir.path().join(PACKAGE)).unwrap();

        let source = CacheDirSource::new([dir.path().to_path_buf()]).unwrap();
        let err = source.locate(&file_name()).unwrap_err();
        assert!(err.to_string().contains("a symbolic link"), "{err}");
    }

    /// A cache directory that is a link is followed, as a configured path.
    #[test]
    fn a_symlinked_cache_directory_is_followed() {
        let store = tempfile::tempdir().unwrap();
        let links = tempfile::tempdir().unwrap();
        write(store.path(), PACKAGE, b"payload");
        let link = links.path().join("pkg");
        std::os::unix::fs::symlink(store.path(), &link).unwrap();

        let source = CacheDirSource::new([link.clone()]).unwrap();
        assert_eq!(source.locate(&file_name()).unwrap().path(), link.join(PACKAGE));
    }

    /// An empty source would report every package missing with an error naming nothing.
    #[test]
    fn refuses_to_be_built_with_no_directories() {
        let err = CacheDirSource::new(Vec::new()).unwrap_err();
        assert!(matches!(err, Error::UnusableSource { .. }), "got {err:?}");
    }

    /// Like `conditional.rs`/`package.rs` in `piko-net`, this is the crudest HTTP server that
    /// works: one response per connection.
    ///
    /// Each response says `Connection: close`. Without it, HTTP/1.1 lets the client keep the
    /// connection for its next request, which this server never reads. The client then gets a
    /// reset rather than a refused connection, and only on a loaded machine.
    fn serve(response: Vec<u8>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                use std::io::{Read as _, Write as _};
                let mut buf = [0_u8; 1024];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(&response);
                let _ = stream.flush();
            }
        });
        format!("http://127.0.0.1:{port}")
    }

    fn ok_response(body: &[u8]) -> Vec<u8> {
        let mut out = format!(
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        out.extend_from_slice(body);
        out
    }

    /// A server that has `body`, and the target of a package that is `body`.
    fn served(body: &[u8]) -> DownloadTarget {
        target(serve(ok_response(body)), body)
    }

    /// The target of an unsigned package that is `body`, on the server at `url`.
    fn target(url: String, body: &[u8]) -> DownloadTarget {
        DownloadTarget {
            size: body.len() as u64,
            repo_name: "core".to_owned(),
            servers: vec![url],
            cache_servers: 0,
            policy: piko_sig::Policy::for_package(piko_db::config::SigLevel::default()),
        }
    }

    /// A cache hit is served exactly as `CacheDirSource` would — no download attempted, no
    /// server needed at all.
    #[test]
    fn a_cache_hit_is_served_without_downloading() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), PACKAGE, b"already cached");

        let source = DownloadingSource::new(
            [dir.path().to_path_buf()],
            HashMap::new(),
            piko_net::Cancel::new(),
            piko_net::Concurrency::default(),
            piko_net::DownloadSettings::unconfined(),
            |_| {},
        )
        .unwrap();
        let location = source.locate(&file_name()).unwrap();
        assert_eq!(std::fs::read(location.path()).unwrap(), b"already cached");
    }

    /// A miss with a matching download target is fetched, and lands in the first configured
    /// cache directory. That is pacman's own convention for where a download goes.
    #[test]
    fn a_miss_downloads_into_the_first_cache_directory() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();

        let targets = HashMap::from([(PACKAGE.to_owned(), served(b"downloaded just now"))]);
        let source = DownloadingSource::new(
            [first.path().to_path_buf(), second.path().to_path_buf()],
            targets,
            piko_net::Cancel::new(),
            piko_net::Concurrency::default(),
            piko_net::DownloadSettings::unconfined(),
            |_| {},
        )
        .unwrap();

        let location = source.locate(&file_name()).unwrap();
        assert_eq!(location.path(), first.path().join(PACKAGE));
        assert_eq!(std::fs::read(location.path()).unwrap(), b"downloaded just now");
        assert!(!second.path().join(PACKAGE).exists());
    }

    /// A download is bounded by the `%CSIZE%` its target declares. A mirror that sends more is
    /// refused, and nothing reaches the cache.
    #[test]
    fn a_download_past_its_declared_size_is_refused() {
        let dir = tempfile::tempdir().unwrap();

        let targets = HashMap::from([(
            PACKAGE.to_owned(),
            DownloadTarget { size: 4, ..served(b"more than four bytes") },
        )]);
        let source = DownloadingSource::new(
            [dir.path().to_path_buf()],
            targets,
            piko_net::Cancel::new(),
            piko_net::Concurrency::default(),
            piko_net::DownloadSettings::unconfined(),
            |_| {},
        )
        .unwrap();

        let error = source.locate(&file_name()).unwrap_err();
        assert!(error.to_string().contains("larger than the 4 bytes"), "{error}");
        assert!(!dir.path().join(PACKAGE).exists(), "the oversized download reached the cache");
    }

    /// `prefetch` fills the cache, so the `locate` that follows never touches the network.
    /// This is why the serial verification loops stay unchanged.
    #[test]
    fn a_prefetch_fills_the_cache_so_locate_never_downloads() {
        let dir = tempfile::tempdir().unwrap();

        let targets = HashMap::from([(PACKAGE.to_owned(), served(b"fetched ahead of time"))]);
        let source = DownloadingSource::new(
            [dir.path().to_path_buf()],
            targets,
            piko_net::Cancel::new(),
            piko_net::Concurrency::new(4),
            piko_net::DownloadSettings::unconfined(),
            |_| {},
        )
        .unwrap();

        source.prefetch(&[file_name()]).unwrap();
        assert!(dir.path().join(PACKAGE).exists(), "prefetch should have downloaded it");

        // The one-response server is spent, so a `locate` that downloaded would fail here.
        let location = source.locate(&file_name()).unwrap();
        assert_eq!(std::fs::read(location.path()).unwrap(), b"fetched ahead of time");
    }

    /// The names `prefetch_with` announces for `wanted`, sorted.
    fn announced(source: &dyn PackageSource, wanted: &[PackageFileName]) -> Vec<String> {
        let names = std::sync::Mutex::new(Vec::new());
        source.prefetch_with(wanted, &|name| names.lock().unwrap().push(name.to_string())).unwrap();
        let mut names = names.into_inner().unwrap();
        names.sort();
        names
    }

    /// A package is announced once it is on hand: at the start when the cache holds it, on its
    /// arrival when it is downloaded, and never when the download fails. With nothing to fetch,
    /// nothing is announced.
    #[test]
    fn a_prefetch_announces_each_package_that_is_on_hand() {
        let dir = tempfile::tempdir().unwrap();
        let name = |name: &str| format!("{name}-1.0.0-1-x86_64.pkg.tar.zst");
        write(dir.path(), &name("cached"), b"already here");
        let targets = HashMap::from([
            (name("fetched"), served(b"just arrived")),
            // A port with nothing behind it.
            (name("missing"), target("http://127.0.0.1:1".to_owned(), b"")),
        ]);
        let source = DownloadingSource::new(
            [dir.path().to_path_buf()],
            targets,
            piko_net::Cancel::new(),
            piko_net::Concurrency::new(4),
            piko_net::DownloadSettings::unconfined(),
            |_| {},
        )
        .unwrap();
        let wanted: Vec<PackageFileName> =
            ["missing", "fetched", "cached"].map(|each| name(each).parse().unwrap()).to_vec();

        assert_eq!(announced(&source, &wanted), [name("cached"), name("fetched")]);
        let on_hand = wanted.split_first().unwrap().1;
        assert!(announced(&source, on_hand).is_empty(), "nothing was left to fetch");
    }

    /// A file named on the command line is never announced: each lookup of it stages a copy.
    #[test]
    fn a_named_file_is_never_announced() {
        let dir = tempfile::tempdir().unwrap();
        let named = dir.path().join("named.pkg.tar.zst");
        std::fs::write(&named, b"the build the user named").unwrap();
        let fetched = "bar-1.0.0-1-x86_64.pkg.tar.zst";
        let cache = tempfile::tempdir().unwrap();
        let inner = DownloadingSource::new(
            [cache.path().to_path_buf()],
            HashMap::from([(fetched.to_owned(), served(b"arrived"))]),
            piko_net::Cancel::new(),
            piko_net::Concurrency::new(4),
            piko_net::DownloadSettings::unconfined(),
            |_| {},
        )
        .unwrap();
        let source = FileSource::new(
            HashMap::from([(PACKAGE.to_owned(), named)]),
            cache.path(),
            Box::new(inner),
        )
        .unwrap();
        assert_eq!(announced(&source, &[file_name(), fetched.parse().unwrap()]), [fetched]);
    }

    /// A prefetch that could not fetch a package is **not** an error. The package is simply
    /// still missing, and the `locate` that follows reports it as it always did. Two places
    /// that can refuse a package eventually disagree with each other.
    #[test]
    fn a_prefetch_failure_is_left_for_locate_to_report() {
        let dir = tempfile::tempdir().unwrap();
        // A port with nothing behind it: every attempt fails, immediately.
        let dead = target("http://127.0.0.1:1".to_owned(), b"");
        let targets = HashMap::from([(PACKAGE.to_owned(), dead)]);
        let source = DownloadingSource::new(
            [dir.path().to_path_buf()],
            targets,
            piko_net::Cancel::new(),
            piko_net::Concurrency::new(4),
            piko_net::DownloadSettings::unconfined(),
            |_| {},
        )
        .unwrap();

        // Not an error: the package is still missing, and `locate` is what says so.
        source.prefetch(&[file_name()]).unwrap();
        let error = source.locate(&file_name()).unwrap_err();
        assert!(matches!(error, Error::Download(_)), "{error:?}");
    }

    /// Cancellation is the one thing a prefetch does report. It is not a fact about any single
    /// package, and letting `locate` rediscover it one file at a time would be pointless.
    #[test]
    fn a_cancelled_prefetch_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = piko_net::Cancel::new();
        cancel.request();

        let targets = HashMap::from([(PACKAGE.to_owned(), served(b"never arrives"))]);
        let source = DownloadingSource::new(
            [dir.path().to_path_buf()],
            targets,
            cancel,
            piko_net::Concurrency::new(4),
            piko_net::DownloadSettings::unconfined(),
            |_| {},
        )
        .unwrap();

        let error = source.prefetch(&[file_name()]).unwrap_err();
        assert!(matches!(error, Error::Download(piko_net::Error::Cancelled)), "{error:?}");
    }

    /// A name with no download target is skipped rather than reported. `locate` says what is
    /// wrong with it far better, and avoiding that duplicate report is why `prefetch` exists.
    #[test]
    fn a_prefetch_ignores_a_name_it_has_no_target_for() {
        let dir = tempfile::tempdir().unwrap();
        let source = DownloadingSource::new(
            [dir.path().to_path_buf()],
            HashMap::new(),
            piko_net::Cancel::new(),
            piko_net::Concurrency::new(4),
            piko_net::DownloadSettings::unconfined(),
            |_| {},
        )
        .unwrap();
        // An unknown name is skipped, not reported.
        source.prefetch(&[file_name()]).unwrap();
        assert!(matches!(source.locate(&file_name()), Err(Error::NotAvailable { .. })));
    }

    /// A repeated name must not reach the batch. The batch refuses a duplicate destination
    /// outright, because two workers would otherwise race for one atomic-write temporary.
    #[test]
    fn a_prefetch_deduplicates_before_it_reaches_the_batch() {
        let dir = tempfile::tempdir().unwrap();
        let targets = HashMap::from([(PACKAGE.to_owned(), served(b"downloaded once"))]);
        let source = DownloadingSource::new(
            [dir.path().to_path_buf()],
            targets,
            piko_net::Cancel::new(),
            piko_net::Concurrency::new(4),
            piko_net::DownloadSettings::unconfined(),
            |_| {},
        )
        .unwrap();

        source.prefetch(&[file_name(), file_name(), file_name()]).unwrap();
        assert_eq!(std::fs::read(dir.path().join(PACKAGE)).unwrap(), b"downloaded once");
    }

    /// A miss with no matching download target reports the same `NotAvailable` a pure
    /// `CacheDirSource` would, rather than pretending a download was possible.
    #[test]
    fn a_miss_with_no_target_reports_not_available() {
        let dir = tempfile::tempdir().unwrap();
        let source = DownloadingSource::new(
            [dir.path().to_path_buf()],
            HashMap::new(),
            piko_net::Cancel::new(),
            piko_net::Concurrency::default(),
            piko_net::DownloadSettings::unconfined(),
            |_| {},
        )
        .unwrap();

        let error = source.locate(&file_name()).unwrap_err();
        assert!(matches!(error, Error::NotAvailable { .. }), "{error:?}");
    }

    /// The policy of a repository that signs its packages.
    fn required() -> piko_sig::Policy {
        piko_sig::Policy::for_package(piko_db::config::SigLevel::PACKAGE)
    }

    /// A source over `directories` that downloads [`PACKAGE`] from `target`.
    fn downloading(directories: &[&Path], target: DownloadTarget) -> DownloadingSource {
        DownloadingSource::new(
            directories.iter().map(|directory| directory.to_path_buf()),
            HashMap::from([(PACKAGE.to_owned(), target)]),
            piko_net::Cancel::new(),
            piko_net::Concurrency::new(1),
            piko_net::DownloadSettings::unconfined(),
            |_| {},
        )
        .unwrap()
    }

    /// A cached package that lacks its required signature gets it, and the package itself is not
    /// downloaded. The server answers one request, so a request for the package would leave the
    /// signature out.
    #[test]
    fn a_cached_package_without_its_required_signature_gets_it() {
        let dir = tempfile::tempdir().unwrap();
        let package = write(dir.path(), PACKAGE, b"cached unsigned");
        let url = serve(ok_response(b"a signature"));
        let target = DownloadTarget { policy: required(), ..target(url, b"cached unsigned") };
        let source = downloading(&[dir.path()], target);
        assert!(!source.contains(&file_name()), "the package cannot be used as it is");

        assert_eq!(announced(&source, &[file_name()]), [PACKAGE]);

        let signature = piko_sig::signature_path(&package);
        assert_eq!(std::fs::read(signature).unwrap(), b"a signature");
        assert_eq!(std::fs::read(&package).unwrap(), b"cached unsigned");
        assert_eq!(source.locate(&file_name()).unwrap().path(), package);
        assert!(source.contains(&file_name()));
    }

    /// A signed copy in a later cache directory is preferred to an unsigned one, without a
    /// download.
    #[test]
    fn a_signed_copy_is_found_behind_an_unsigned_one() {
        let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        write(first.path(), PACKAGE, b"payload");
        let signed = write(second.path(), PACKAGE, b"payload");
        write(second.path(), &format!("{PACKAGE}.sig"), b"a signature");
        let nobody = target("http://127.0.0.1:1".to_owned(), b"payload");
        let source = downloading(
            &[first.path(), second.path()],
            DownloadTarget { policy: required(), ..nobody },
        );

        assert_eq!(source.locate(&file_name()).unwrap().path(), signed);
    }

    /// Only a required signature that a server can supply sends a cached package back to the
    /// network. Otherwise the package is served, and the signature check judges it.
    #[test]
    fn a_cached_package_that_needs_no_signature_file_is_served() {
        let dir = tempfile::tempdir().unwrap();
        let package = write(dir.path(), PACKAGE, b"payload");
        let nobody = || target("http://127.0.0.1:1".to_owned(), b"payload");
        let optional = piko_sig::Policy { optional: true, ..required() };
        for target in [
            nobody(),
            DownloadTarget { policy: optional, ..nobody() },
            DownloadTarget { policy: required(), servers: Vec::new(), ..nobody() },
        ] {
            let source = downloading(&[dir.path()], target);
            assert_eq!(source.locate(&file_name()).unwrap().path(), package);
        }
    }

    /// Asking whether a package is on hand must not put it there.
    ///
    /// The inherited `PackageSource::contains` is `locate(...).is_ok()`. This source's `locate`
    /// downloads a miss, so without the override this would return `true` *and* leave the
    /// package in the cache directory. Both halves are asserted: the answer, and the absence of
    /// the file a wrong answer would have created.
    #[test]
    fn asking_a_downloading_source_what_it_has_downloads_nothing() {
        let dir = tempfile::tempdir().unwrap();

        let targets = HashMap::from([(PACKAGE.to_owned(), served(b"downloaded just now"))]);
        let source = DownloadingSource::new(
            [dir.path().to_path_buf()],
            targets,
            piko_net::Cancel::new(),
            piko_net::Concurrency::default(),
            piko_net::DownloadSettings::unconfined(),
            |_| {},
        )
        .unwrap();

        assert!(!source.contains(&file_name()));
        assert!(!dir.path().join(PACKAGE).exists());

        // The download itself still works: the miss above was answered from the cache, not by
        // a server that was somehow unreachable.
        assert!(source.locate(&file_name()).is_ok());
        assert!(source.contains(&file_name()));
    }
}
