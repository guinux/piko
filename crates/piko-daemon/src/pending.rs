//! The `.pacnew` and `.pacsave` files the installed packages left: listed, read and resolved
//! for a caller, through `piko_txn::merge`.
//!
//! A caller names a pending file by the absolute path `ListPending` gave. The service never
//! opens that path. It scans again, finds the entry whose path is that string, and acts on the
//! entry, through the root's descriptors. So a caller can only reach a file the scan reports,
//! and a file that is no longer pending is refused rather than guessed at.
//!
//! The comparison a frontend shows is the frontend's: the service sends the bytes, within
//! `MAX_PENDING_BYTES`, and the frontend computes the difference. It sends them back with a merge, so
//! a file that changed while the user chose is not written over.

use std::path::{Path, PathBuf};

use piko_db::config::PacmanConfig;
use piko_db::local::LocalDatabase;
use piko_dbus::{
    Error, MAX_PENDING_BYTES, PendingContents, PendingEntry, WireMessage, encode_message as encode,
    resolution, verdict,
};
use piko_i18n::{Localize, Message};
use piko_txn::hash::MAX_BACKUP_BYTES;
use piko_txn::history;
use piko_txn::merge::{
    self, Action, BaseCheck, BaseContents, BaseLimits, Pair, Pending, ScanLimits, Verdict,
};
use piko_txn::rootfs::RootDir;
use piko_txn::session::{Overrides, Settings};

/// What a call reads about the system: the configuration, the root and the local database.
struct System {
    root: PathBuf,
    /// The history store, beside the local database.
    store: PathBuf,
    root_dir: RootDir,
    local: LocalDatabase,
    settings: Settings,
}

impl System {
    /// Opens what `pacman_conf` names.
    fn open(pacman_conf: &Path) -> Result<Self, Message> {
        let config = PacmanConfig::open(pacman_conf).map_err(|error| error.message())?;
        let root = config.options.root_dir.clone();
        let settings = Settings::from_config(&config, &root, Overrides::default());
        let root_dir = RootDir::open(&root).map_err(|error| error.message())?;
        let local = LocalDatabase::open(config.options.db_path.join("local"))
            .map_err(|error| error.message())?;
        let store = history::store::path(&config.options.db_path);
        Ok(Self { root, store, root_dir, local, settings })
    }

    fn scan(&self) -> merge::Scan {
        merge::scan(&self.root_dir, &self.local, &ScanLimits::default())
    }

    /// The pending file whose absolute path is `pacfile`, in a fresh scan.
    fn find(&self, pacfile: &str) -> Result<Pending, Error> {
        self.scan()
            .pending()
            .iter()
            .find(|pending| self.root.join(&pending.pacfile).to_str() == Some(pacfile))
            .cloned()
            .ok_or_else(|| Error::InvalidArguments(format!("not a pending file: {pacfile}")))
    }
}

/// The pending files of the system `pacman_conf` names, and the problems met while looking.
pub(crate) fn list(pacman_conf: &Path) -> (Vec<PendingEntry>, Vec<WireMessage>) {
    let system = match System::open(pacman_conf) {
        Ok(system) => system,
        Err(message) => return (Vec::new(), vec![encode(&message)]),
    };
    let scan = system.scan();
    let entries = scan.pending().iter().map(|pending| entry(&system.root, pending)).collect();
    let problems = scan.problems().iter().map(|problem| encode(&problem.message())).collect();
    (entries, problems)
}

/// One pending file, as `ListPending` sends it.
fn entry(root: &Path, pending: &Pending) -> PendingEntry {
    let verdict = match pending.verdict {
        Verdict::TargetMissing => verdict::TARGET_MISSING,
        Verdict::Identical => verdict::IDENTICAL,
        Verdict::Differs if pending.is_protected() => verdict::PROTECTED,
        Verdict::Differs => verdict::DIFFERS,
        Verdict::Unreadable => verdict::UNREADABLE,
    };
    PendingEntry {
        pacfile: root.join(&pending.pacfile).to_string_lossy().into_owned(),
        target: root.join(&pending.target).to_string_lossy().into_owned(),
        kind: pending.kind.label(),
        package: pending.package.to_string(),
        version: pending.installed_version.to_string(),
        verdict: verdict.to_owned(),
    }
}

/// The two files of `pacfile`, and the base of a three-way merge when one is cached.
///
/// # Errors
///
/// [`Error::InvalidArguments`] when `pacfile` is not a pending file.
pub(crate) fn read(pacfile: &str, pacman_conf: &Path) -> Result<PendingContents, Error> {
    let system = match System::open(pacman_conf) {
        Ok(system) => system,
        Err(message) => return Ok(failed(&message)),
    };
    let pending = system.find(pacfile)?;
    let pair = match merge::read_pair(&system.root_dir, &pending, MAX_PENDING_BYTES) {
        Ok(pair) => pair,
        Err(error) => return Ok(failed(&error.message())),
    };
    let Some(pacfile_contents) = pair.pacfile else {
        return Err(Error::InvalidArguments(format!("not a pending file: {pacfile}")));
    };
    let base = if pending.kind.is_mergeable() { base(&system, &pending) } else { None };
    let (target_found, target) = found(pair.target);
    let (base_found, base) = found(base);
    Ok((WireMessage::new(), target_found, target, pacfile_contents, base_found, base))
}

/// The answer of a read that failed: the reason, and no contents.
fn failed(message: &Message) -> PendingContents {
    (encode(message), false, Vec::new(), Vec::new(), false, Vec::new())
}

/// Whether `contents` is there, and its bytes.
fn found(contents: Option<Vec<u8>>) -> (bool, Vec<u8>) {
    contents.map_or((false, Vec::new()), |contents| (true, contents))
}

/// The base of a three-way merge, from a cached build whose signature the keyring accepts.
///
/// A base is optional: a keyring that cannot be opened, a history that does not say which version the
/// file comes from, a cache without that build and a build that cannot be read all give a two-way
/// view.
fn base(system: &System, pending: &Pending) -> Option<Vec<u8>> {
    let signing = &system.settings.signing;
    let check = BaseCheck::new(signing.sig_level, &signing.gpg_dir).ok()?;
    let limits = BaseLimits { max_member_bytes: MAX_PENDING_BYTES, ..BaseLimits::default() };
    let log = Some(system.settings.log_file.as_path());
    let records = history::read(log, Some(&system.store), &history::Query::default()).ok()?;
    let cache_dirs = &system.settings.cache_dirs;
    let lookup =
        merge::base_contents(cache_dirs, &system.root, pending, &records, &limits, &check).ok()?;
    match lookup.contents {
        BaseContents::Found { contents, .. } => Some(contents),
        _ => None,
    }
}

/// Checks the arguments of `ResolvePending`, before polkit is asked.
///
/// # Errors
///
/// [`Error::InvalidArguments`] for an unknown resolution, merged contents with another
/// resolution, or merged contents over `MAX_PENDING_BYTES`.
pub(crate) fn check_resolution(resolution: &str, merged: &[u8]) -> Result<(), Error> {
    match resolution {
        resolution::REMOVE | resolution::OVERWRITE if merged.is_empty() => Ok(()),
        resolution::REMOVE | resolution::OVERWRITE => Err(Error::InvalidArguments(format!(
            "resolution {resolution} takes no merged contents"
        ))),
        resolution::MERGE => check_size("merged contents", merged),
        _ => Err(Error::InvalidArguments(format!("unknown resolution: {resolution}"))),
    }
}

/// Checks the contents of `MergePending`, before polkit is asked.
///
/// # Errors
///
/// [`Error::InvalidArguments`] for contents over `MAX_PENDING_BYTES`.
pub(crate) fn check_merge(target: &[u8], pending: &[u8], merged: &[u8]) -> Result<(), Error> {
    check_size("the installed file's contents", target)?;
    check_size("the pending file's contents", pending)?;
    check_size("merged contents", merged)
}

fn check_size(what: &str, contents: &[u8]) -> Result<(), Error> {
    if contents.len() as u64 > MAX_PENDING_BYTES {
        return Err(Error::InvalidArguments(format!(
            "{what} are larger than {MAX_PENDING_BYTES} bytes"
        )));
    }
    Ok(())
}

/// Resolves `pacfile` as `resolution` says, with the resolutions `piko merge` offers for it.
///
/// A pair that cannot be read can only be left alone. A numbered `.pacsave` and a pending file
/// whose installed file is gone can only be removed, and so can the pending file of a file only
/// this system can fill (`Pending::is_protected`). Only a pair that differs can be overwritten or
/// merged.
///
/// `read` is the pair `merged` was made from. `ResolvePending` does not send it, and then a merge is
/// written over the pair as it is now.
///
/// # Errors
///
/// [`Error::InvalidArguments`] when `pacfile` is not a pending file, or when `resolution` does
/// not apply to it.
pub(crate) fn resolve(
    pacfile: &str,
    resolution: &str,
    merged: &[u8],
    read: Option<&Pair>,
    pacman_conf: &Path,
) -> Result<WireMessage, Error> {
    let system = match System::open(pacman_conf) {
        Ok(system) => system,
        Err(message) => return Ok(encode(&message)),
    };
    let pending = system.find(pacfile)?;
    let replaceable = pending.verdict == Verdict::Differs
        && pending.kind.is_mergeable()
        && !pending.is_protected();
    let applied = match (resolution, pending.verdict) {
        (resolution::REMOVE, verdict) if verdict != Verdict::Unreadable => {
            merge::apply(&system.root_dir, &pending, Action::Remove)
        }
        (resolution::OVERWRITE, _) if replaceable => {
            merge::apply(&system.root_dir, &pending, Action::Overwrite)
        }
        (resolution::MERGE, _) if replaceable => read
            .map_or_else(
                || merge::read_pair(&system.root_dir, &pending, MAX_BACKUP_BYTES),
                |read| Ok(read.clone()),
            )
            .and_then(|read| {
                let action = Action::UseMerged { contents: merged, read: &read };
                merge::apply(&system.root_dir, &pending, action)
            }),
        _ => {
            return Err(Error::InvalidArguments(format!(
                "resolution {resolution} does not apply to {pacfile}"
            )));
        }
    };
    Ok(match applied {
        Ok(_) => WireMessage::new(),
        Err(error) => encode(&error.message()),
    })
}
