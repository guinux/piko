//! The modules of the running kernel, kept on disk while it runs.
//!
//! The kernel loads a module when a device or a program first needs it, from
//! `/usr/lib/modules/<release>`. An update of the running kernel deletes that directory, so a
//! device plugged in afterwards, a file system mounted for the first time or a new firewall rule
//! fails until the restart. libalpm deletes it. piko leaves the files where they are, and the first
//! transaction that completes while another kernel runs deletes them.
//!
//! # What stays
//!
//! A transaction that takes away the image of the running kernel, by an update or a removal,
//! keeps each file its packages had below the directory of that kernel. That includes the modules
//! of another package, such as a graphics driver built for this kernel. A transaction that leaves
//! the image in place keeps nothing: the user then removes these modules on purpose.
//!
//! Four names go as usual: `vmlinuz`, `pkgbase`, `build` and `source`. They tell `mkinitcpio`,
//! `dkms` and boot loader tools that a kernel is installed there. `modules.order` stays, so the
//! `depmod` hook of Arch writes the index of the modules again instead of deleting it.
//!
//! # The record
//!
//! No package owns these files any more, so `<root>/var/lib/piko/kept-modules/<release>` lists
//! them, one path per line, relative to the root. It is written before the first step. It answers
//! two questions:
//!
//! - which files the cleanup deletes. It deletes no other file, and none that an installed package
//!   lists again;
//! - which files a package can take back. An undo before the restart installs the same kernel over
//!   them, and they are not a conflict.
//!
//! # It never stops a transaction
//!
//! When the record cannot be written, the modules are deleted as libalpm does, and the report
//! has a [`Problem`]. Without a record, the files would stay forever.
//!
//! The cleanup runs once the transaction is complete. So a transaction that is refused or stops
//! part-way deletes none of them, and the database names the owner of each file. A cleanup that
//! fails is a [`Problem`] too, and the next transaction tries again.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use rustix::fs::AtFlags;

use piko_db::local::LocalDatabase;
use piko_db_write::AtomicFile;

use crate::error::{Error, IoAction, Result};
use crate::hook::Summary;
use crate::rootfs::{self, RootDir};

/// Where the records are, relative to the root.
pub(crate) const RECORD_DIR: &str = "var/lib/piko/kept-modules";

/// The directory of all kernels, relative to the root.
const MODULES: &str = "usr/lib/modules";

/// The entries of the directory of a kernel that are deleted with their package: the image, the
/// name of the package, and the two trees a module is built from.
const NOT_KEPT: [&str; 4] = ["vmlinuz", "pkgbase", "build", "source"];

/// The files `depmod` writes, which no package owns. The `depmod` script of Arch deletes the same
/// list when it finds no `modules.order`.
const INDEX: [&str; 11] = [
    "modules.alias",
    "modules.alias.bin",
    "modules.builtin.alias.bin",
    "modules.builtin.bin",
    "modules.dep",
    "modules.dep.bin",
    "modules.devname",
    "modules.softdep",
    "modules.symbols",
    "modules.symbols.bin",
    "modules.weakdep",
];

/// The largest record read. The one of a kernel with 7800 files takes 0.6 MiB.
const MAX_RECORD_BYTES: u64 = 16 * 1024 * 1024;

/// The largest number of records read. One is written for each kernel that ran.
const MAX_RECORDS: usize = 1000;

/// Something that went wrong with the modules to keep, or with those kept before.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum Problem {
    /// The record could not be written, so the modules were deleted.
    #[error(
        "the modules of the running kernel {} are not kept: {}",
        piko_db::printable(release),
        piko_db::printable(reason)
    )]
    NotKept {
        /// The release of the running kernel.
        release: String,
        /// What the system answered.
        reason: String,
    },
    /// The modules kept for a kernel that does not run any more could not be deleted.
    #[error(
        "the kept modules of the kernel {} are not deleted: {}",
        piko_db::printable(release),
        piko_db::printable(reason)
    )]
    NotDeleted {
        /// The release of the kernel.
        release: String,
        /// Why.
        reason: String,
    },
    /// Nothing was deleted, because the kernels that have kept modules, or the owners of these
    /// files, could not be read.
    #[error("the kept modules of the old kernels are not deleted: {}", piko_db::printable(reason))]
    NotCleaned {
        /// Why.
        reason: String,
    },
}

/// The files of the running kernel that a transaction leaves on disk.
#[derive(Clone, Debug, Default)]
pub(crate) struct Kept {
    /// The release of the running kernel.
    pub(crate) release: String,
    /// The files, relative to the root.
    files: BTreeSet<PathBuf>,
}

impl Kept {
    /// Whether the file at `path`, relative to the root, stays.
    pub(crate) fn holds(&self, path: &Path) -> bool {
        self.files.contains(path)
    }

    /// Chooses the files that `transaction` leaves for the `running` kernel, or `None` when it
    /// does not take the image of that kernel away.
    ///
    /// `running` is `None` for a root that does not run.
    pub(crate) fn select(running: Option<&str>, transaction: &Summary) -> Option<Self> {
        let release = running.filter(|release| self::is_release(release))?;
        let directory = format!("{MODULES}/{release}/");
        let image = format!("{directory}vmlinuz");
        let old = || {
            let replaced = transaction.added.iter().map(|package| &package.old_files);
            replaced.chain(transaction.removed.iter().map(|package| &package.files)).flatten()
        };
        // The files of this kernel that a package of the transaction ships. Each is on disk after
        // it, and has an owner.
        let shipped: HashSet<&str> = (transaction.added.iter())
            .flat_map(|package| &package.files)
            .map(String::as_str)
            .filter(|path| path.starts_with(&directory))
            .collect();
        if shipped.contains(image.as_str()) || !old().any(|path| *path == image) {
            return None;
        }
        let files: BTreeSet<PathBuf> = old()
            .filter(|path| !path.ends_with('/') && !shipped.contains(path.as_str()))
            .filter(|path| {
                path.strip_prefix(&directory)
                    .and_then(|below| below.split('/').next())
                    .is_some_and(|first| !NOT_KEPT.contains(&first))
            })
            .map(PathBuf::from)
            .collect();
        (!files.is_empty()).then(|| Self { release: release.to_owned(), files })
    }

    /// Writes the record, before the first file loses its owner.
    ///
    /// The files of an earlier record of the same kernel stay in it: an undo followed by the same
    /// update writes it twice, and each package can ship fewer files the second time.
    pub(crate) fn write(&self, root: &Path) -> std::result::Result<(), Problem> {
        self.write_record(root).map_err(|error| Problem::NotKept {
            release: self.release.clone(),
            reason: piko_db::with_causes(&error),
        })
    }

    fn write_record(&self, root: &Path) -> Result<()> {
        use std::io::Write as _;
        use std::os::unix::fs::DirBuilderExt as _;

        let directory = root.join(RECORD_DIR);
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(&directory)
            .map_err(|source| Error::io(&directory, IoAction::CreateDir, source))?;
        let mut files = self::read(root, &self.release)?;
        files.extend(self.files.iter().cloned());

        let path = directory.join(&self.release);
        let failed = |source| Error::io(&path, IoAction::Write, source);
        let mut record = AtomicFile::create(&path).map_err(Error::Database)?;
        for file in &files {
            writeln!(record, "{}", file.display()).map_err(failed)?;
        }
        record.commit().map_err(Error::Database)
    }
}

/// Those of `files`, the files of a package that goes away, whose space the transaction gets back.
pub(crate) fn freed<'a>(files: &'a [PathBuf], kept: Option<&Kept>) -> Cow<'a, [PathBuf]> {
    match kept {
        Some(kept) => files.iter().filter(|path| !kept.holds(path)).cloned().collect(),
        None => Cow::Borrowed(files),
    }
}

/// Every file the records under `root` list.
///
/// A record that cannot be read lists none: its files are then a conflict, as any file that no
/// package owns.
pub(crate) fn recorded(root: &Path) -> HashSet<PathBuf> {
    let releases = self::releases(root).unwrap_or_default();
    let complete = releases.iter().filter(|name| !AtomicFile::is_temporary(name));
    complete.filter_map(|release| self::read(root, release).ok()).flatten().collect()
}

/// Whether `path`, relative to the root, is in the directory of a kernel. Only such a path is in a
/// record, so no other one needs [`recorded`].
pub(crate) fn is_below(path: &Path) -> bool {
    path.starts_with(MODULES)
}

/// Whether `release` can name the directory of a kernel and its record: one path component.
///
/// It comes from the kernel or from the name of a record, and becomes a path here.
fn is_release(release: &str) -> bool {
    !release.contains('/')
        && !release.contains('\n')
        && rootfs::components(Path::new(release)).is_ok()
}

/// The release of each kernel that has a record under `root`.
fn releases(root: &Path) -> Result<Vec<String>> {
    let directory = root.join(RECORD_DIR);
    let failed = |source| Error::io(&directory, IoAction::Read, source);
    let entries = match std::fs::read_dir(&directory) {
        Ok(entries) => entries,
        // A file in the place of a directory holds no record either.
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(Vec::new());
        }
        Err(error) => return Err(failed(error)),
    };
    let mut releases = Vec::new();
    for entry in entries.take(MAX_RECORDS) {
        let name = entry.map_err(failed)?.file_name();
        releases.extend(name.to_str().filter(|name| self::is_release(name)).map(str::to_owned));
    }
    releases.sort_unstable();
    Ok(releases)
}

/// The files that the record of `release` lists, or none when there is no record.
///
/// # Errors
///
/// [`Error::Io`] if the record cannot be read, if another user could have written it, or if it
/// lists a path outside the directory of its kernel.
fn read(root: &Path, release: &str) -> Result<BTreeSet<PathBuf>> {
    let directory = root.join(RECORD_DIR);
    let path = directory.join(release);
    if !piko_db::fs_util::exists_no_follow(&path) {
        return Ok(BTreeSet::new());
    }
    let refused = |reason: String| Error::io(&path, IoAction::Read, std::io::Error::other(reason));
    // The record decides what root deletes.
    piko_db::fs_util::ensure_trusted_directory(&directory)
        .map_err(|error| refused(piko_db::with_causes(&error)))?;
    let text = piko_db::fs_util::read_trusted_file_utf8_following(
        &path,
        piko_db::Limit::Files,
        MAX_RECORD_BYTES,
    )
    .map_err(|error| refused(piko_db::with_causes(&error)))?;
    let below = Path::new(MODULES).join(release);
    text.lines()
        .map(|line| {
            let file = Path::new(line);
            let inside = rootfs::components(file).is_ok()
                && file.strip_prefix(&below).is_ok_and(|rest| rest.components().next().is_some());
            if inside {
                Ok(file.to_path_buf())
            } else {
                Err(refused(format!("it lists {}", piko_db::printable(line))))
            }
        })
        .collect()
}

/// Deletes the modules kept for each kernel other than `running`, and returns what went wrong.
///
/// The caller holds `db.lck`, and no transaction is part-way: the database at `dbpath` then names
/// the owner of each file.
pub(crate) fn clean(root: &Path, dbpath: &Path, running: &str) -> Vec<Problem> {
    let cleaned = self::releases(root).and_then(|mut releases| {
        releases.retain(|release| release != running);
        if releases.is_empty() {
            return Ok(Vec::new());
        }
        let path = dbpath.join("local");
        let local = LocalDatabase::open(&path).map_err(|error| Error::local_db(path, error))?;
        self::delete(root, &local, &releases)
    });
    cleaned
        .unwrap_or_else(|error| vec![Problem::NotCleaned { reason: piko_db::with_causes(&error) }])
}

/// Deletes the files recorded for each of `releases` that no package of `local` owns, then the
/// index `depmod` wrote, the directories this empties, and the record.
///
/// Returns a [`Problem`] for each kernel whose modules are still there. Its record stays.
///
/// # Errors
///
/// When the file list of an installed package cannot be read, because one of the files can be in
/// it, and when the root cannot be opened.
fn delete(root: &Path, local: &LocalDatabase, releases: &[String]) -> Result<Vec<Problem>> {
    let prefix = format!("{MODULES}/");
    let mut owned: HashSet<PathBuf> = HashSet::new();
    for package in local {
        if !package.files_may_list(|path| path.starts_with(&prefix)) {
            continue;
        }
        let files = package.file_list().map_err(|error| Error::UnreadableEntry {
            entry: package.entry().as_str().to_owned(),
            reason: format!("its file list is unreadable: {}", piko_db::with_causes(&error)),
        })?;
        // Without the `/` of a directory: `PathBuf` compares by component.
        owned.extend(files.filter(|path| path.starts_with(&prefix)).map(PathBuf::from));
    }
    let directory = RootDir::open(root)?;
    let problems = releases.iter().filter_map(|release| {
        let error = self::delete_one(root, &directory, &owned, release).err()?;
        let reason = piko_db::with_causes(&error);
        Some(Problem::NotDeleted { release: release.clone(), reason })
    });
    Ok(problems.collect())
}

fn delete_one(
    root: &Path,
    directory: &RootDir,
    owned: &HashSet<PathBuf>,
    release: &str,
) -> Result<()> {
    let record = root.join(RECORD_DIR).join(release);
    let remove = || {
        std::fs::remove_file(&record).map_err(|source| Error::io(&record, IoAction::Remove, source))
    };
    // What a write cut short left. No file lost its owner before that write ended.
    if AtomicFile::is_temporary(release) {
        return remove();
    }
    let files = self::read(root, release)?;
    let modules = Path::new(MODULES).join(release);
    let mut parents: BTreeSet<&Path> = BTreeSet::new();
    for file in &files {
        parents.extend(file.ancestors().skip(1).take_while(|parent| parent.starts_with(&modules)));
        if !owned.contains(file) {
            self::unlink(directory, file, AtFlags::empty())?;
        }
    }
    if !owned.contains(&modules.join("modules.order")) {
        for name in INDEX {
            self::unlink(directory, &modules.join(name), AtFlags::empty())?;
        }
    }
    // A parent sorts before what is in it, so the walk goes backwards. A directory that still
    // holds a file stays, as in the removal of a package.
    for parent in parents.into_iter().rev().filter(|parent| !owned.contains(*parent)) {
        let _ = self::unlink(directory, parent, AtFlags::REMOVEDIR);
    }
    remove()
}

/// Deletes what is at `path`, following no link. A path that is not there is a success.
fn unlink(root: &RootDir, path: &Path, flags: AtFlags) -> Result<()> {
    let resolved = match root.resolve_parent(path) {
        Ok(resolved) => resolved,
        Err(Error::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    match rustix::fs::unlinkat(resolved.dir(), resolved.name(), flags) {
        Ok(()) | Err(rustix::io::Errno::NOENT) => Ok(()),
        Err(source) => Err(Error::io(root.path().join(path), IoAction::Remove, source.into())),
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;
    use crate::hook::{Added, Removed};

    const RUNNING: &str = "6.12.1-1-MANJARO";

    fn below(release: &str, names: &[&str]) -> Vec<String> {
        names.iter().map(|name| format!("usr/lib/modules/{release}/{name}")).collect()
    }

    fn replaced(old_files: Vec<String>, files: Vec<String>) -> Added {
        Added { old_files, files, replaces_installed: true, ..Added::default() }
    }

    fn selected(added: Vec<Added>, removed: Vec<Removed>) -> Option<Vec<String>> {
        let summary = Summary { added, removed, ..Summary::default() };
        let kept = Kept::select(Some(RUNNING), &summary)?;
        Some(kept.files.iter().map(|path| path.to_str().unwrap().to_owned()).collect())
    }

    /// The modules of a driver updated with the kernel stay too. The image, the package name and
    /// the build tree go: with them, tools would see an installed kernel.
    #[test]
    fn an_update_of_the_running_kernel_keeps_its_modules_and_no_image() {
        let old = ["", "kernel/", "kernel/a.ko.zst", "modules.order", "vmlinuz", "pkgbase"];
        let kernel = replaced(below(RUNNING, &old), below("6.12.2-1-MANJARO", &old));
        let driver = replaced(
            below(RUNNING, &["extramodules/", "extramodules/nvidia.ko.zst"]),
            below("6.12.2-1-MANJARO", &["extramodules/nvidia.ko.zst"]),
        );
        let headers = replaced(below(RUNNING, &["build/", "build/Makefile", "source"]), Vec::new());
        let other = replaced(vec!["usr/bin/nano".to_owned()], Vec::new());

        assert_eq!(
            selected(vec![kernel, driver, headers, other], Vec::new()),
            Some(below(
                RUNNING,
                &["extramodules/nvidia.ko.zst", "kernel/a.ko.zst", "modules.order"]
            ))
        );
    }

    #[test]
    fn a_removal_of_the_running_kernel_keeps_its_modules() {
        let files = below(RUNNING, &["kernel/a.ko.zst", "vmlinuz"]);
        let kernel = Removed { files, ..Removed::default() };
        assert_eq!(selected(Vec::new(), vec![kernel]), Some(below(RUNNING, &["kernel/a.ko.zst"])));
    }

    #[test]
    fn nothing_is_kept_while_the_image_of_the_running_kernel_stays() {
        let files = ["kernel/a.ko.zst", "vmlinuz"];
        let other = replaced(below("6.6.1-1-lts", &files), below("6.6.2-1-lts", &files));
        let driver = Removed {
            files: below(RUNNING, &["extramodules/nvidia.ko.zst"]),
            ..Removed::default()
        };
        let same_release = replaced(below(RUNNING, &files), below(RUNNING, &["vmlinuz"]));

        assert_eq!(selected(vec![other], vec![driver]), None);
        assert_eq!(selected(vec![same_release], Vec::new()), None);
    }

    #[test]
    fn a_kept_file_frees_no_space() {
        let files = below(RUNNING, &["kernel/a.ko.zst", "vmlinuz"]);
        let summary =
            Summary { added: vec![replaced(files.clone(), Vec::new())], ..Summary::default() };
        let kept = Kept::select(Some(RUNNING), &summary).unwrap();
        let files: Vec<PathBuf> = files.into_iter().map(PathBuf::from).collect();
        assert_eq!(&*freed(&files, Some(&kept)), files.get(1..).unwrap());
        assert_eq!(*freed(&files, None), files);
    }

    #[test]
    fn another_root_and_a_release_that_is_not_a_name_keep_nothing() {
        let files = ["kernel/a.ko.zst", "vmlinuz"];
        for release in ["..", "", "a/b", "a\nb"] {
            let summary = Summary {
                added: vec![replaced(below(release, &files), Vec::new())],
                ..Summary::default()
            };
            assert!(Kept::select(Some(release), &summary).is_none(), "{release:?}");
            assert!(Kept::select(None, &summary).is_none());
        }
    }

    /// Root deletes what a record lists, so a record lists nothing outside its kernel.
    #[test]
    fn a_record_that_names_another_path_is_refused_whole() {
        for line in [
            "etc/passwd",
            "/etc/passwd",
            "usr/lib/modules/6.6.1-1-lts/kernel/a.ko",
            "usr/lib/modules/6.12.1-1-MANJARO",
            "usr/lib/modules/6.12.1-1-MANJARO/../../../../etc/passwd",
            "",
        ] {
            let root = tempfile::tempdir().unwrap();
            let directory = root.path().join(RECORD_DIR);
            std::fs::create_dir_all(&directory).unwrap();
            let good = "usr/lib/modules/6.12.1-1-MANJARO/kernel/a.ko";
            std::fs::write(directory.join(RUNNING), format!("{good}\n")).unwrap();
            assert_eq!(read(root.path(), RUNNING).unwrap().len(), 1);
            std::fs::write(directory.join(RUNNING), format!("{good}\n{line}\n")).unwrap();
            assert!(read(root.path(), RUNNING).is_err(), "{line:?}");
            assert!(recorded(root.path()).is_empty(), "{line:?}");
        }
    }

    /// A directory at the path of a module stands for a file the system refuses to delete.
    #[test]
    fn a_failed_cleanup_says_why() {
        let db = piko_db::fixture::DbFixture::new();
        let local = LocalDatabase::open(db.path()).unwrap();
        let root = tempfile::tempdir().unwrap();
        let records = root.path().join(RECORD_DIR);
        std::fs::create_dir_all(&records).unwrap();
        let module = format!("usr/lib/modules/{RUNNING}/kernel/a.ko");
        std::fs::write(records.join(RUNNING), format!("{module}\n")).unwrap();
        std::fs::create_dir_all(root.path().join(&module)).unwrap();

        let problems = delete(root.path(), &local, &[RUNNING.to_owned()]).unwrap();

        assert_eq!(problems.len(), 1, "{problems:?}");
        let said = problems.first().unwrap().to_string();
        assert!(said.contains("a.ko: Is a directory"), "{said}");
        assert!(records.join(RUNNING).exists());
    }

    #[test]
    fn a_record_another_user_can_write_is_refused() {
        use std::os::unix::fs::PermissionsExt as _;

        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join(RECORD_DIR);
        std::fs::create_dir_all(&directory).unwrap();
        let file = format!("usr/lib/modules/{RUNNING}/kernel/a.ko\n");
        std::fs::write(directory.join(RUNNING), file).unwrap();
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(read(root.path(), RUNNING).is_err());
    }
}
