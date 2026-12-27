//! The transaction itself: a typestate that cannot be committed out of order.
//!
//! ```text
//! Transaction<Planned> --verify--> Transaction<Verified> --stage--> Transaction<Staged> --commit--> Report
//! ```
//!
//! libalpm enforces the same sequence with a runtime `ASSERT` on `trans->state`. It returns
//! `ALPM_ERR_TRANS_NOT_INITIALIZED` when a caller gets it wrong (`trans.c`). Here each step
//! consumes the previous value and returns the next. Getting it wrong does not compile.
//!
//! The states are not decoration. Each is a point where something is guaranteed:
//!
//! - **`Planned`** — the steps are known. Nothing has been read or written.
//! - **`Verified`** — the database lock is held, and has been since before the first check.
//!   Every package the transaction needs has been located *and read*, every `.PKGINFO` is one
//!   piko can record, and every entry it will remove exists. The commit can still fail, but not
//!   for want of a package file or its metadata.
//! - **`Staged`** — the journal is on disk and fsynced. This is the last state in which
//!   abandoning the transaction leaves the system untouched.
//! - committing consumes `Staged` and mutates.
//!
//! # This is where piko can change a real system
//!
//! Every other module reads, decides, or writes somewhere the caller named. This one is handed
//! a root and a dbpath and applies a whole plan to them. The tests here use a
//! `tempfile::TempDir` for both.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::OnceLock,
};

use crate::pkginfo::PkgInfo;
use alpm_types::{PackageFileName, PackageInstallReason, PackageValidation};
use piko_db::{EntryName, local::LocalDatabase, local::LocalPackage, resolve::PatternList};
use piko_db_write::DbLock;
use piko_i18n::Message;
use piko_sig::{Keyring, Policy, Verdict};

use crate::{
    ahead::{self, Candidate},
    conflict::{self, Overwrite, WalkLimits, filelist::FileList},
    error::{Error, Result},
    exec::Runner,
    extract::{Disposition, EntryContext, EntryKind, Existing, Ownership, PackageLimits, decide},
    history::{Former, Outcome as HistoryOutcome, Recorder, Recording},
    hook::{self, Hooks, When},
    install::Extraction,
    journal::{Intent, Journal},
    kept_modules::{self, Kept},
    parallel,
    progress::{Event, VerifyEvent},
    rootfs::RootDir,
    scriptlet::{self, MAX_SCRIPTLET_BYTES},
};

mod commit;
mod expected;
mod published;
mod step;

pub use expected::Expected;
pub use published::Published;

use commit::{Commit, group_end};
use step::{InstallStep, RemoveStep, deleted_unsaved};

/// One thing a transaction will do.
#[derive(Clone, Debug)]
pub enum Step {
    /// Install a package file.
    Install {
        /// Which package, by cache file name.
        package: PackageFileName,
        /// Whether the user asked for it or a dependency pulled it in.
        reason: PackageInstallReason,
    },
    /// Remove an installed package.
    Remove {
        /// The installed entry, `<name>-<version>`.
        entry: EntryName,
        /// Whether to skip `.pacsave` files (`-Rn`).
        no_save: bool,
    },
}

impl Step {
    /// The journal line for this step.
    fn intent(&self) -> Intent {
        match self {
            Self::Install { package, reason } => {
                Intent::Install { package: package.to_string(), reason: Some(*reason) }
            }
            Self::Remove { entry, .. } => Intent::Remove { entry: entry.as_str().to_owned() },
        }
    }
}

/// What a transaction did.
///
/// [`crate::session::Stopped`] holds one too, for a transaction that stopped part-way. It then
/// covers the steps that ran.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct Report {
    /// Packages installed, with what their extraction did.
    pub installed: Vec<(String, Extraction)>,
    /// Packages removed, and how many files each removal touched.
    pub removed: Vec<(String, usize)>,
    /// `.pacnew` files left on disk, by root-relative path, in step order.
    ///
    /// The package shipped a version of a backup file the user had edited, so both are on
    /// disk now. libalpm reports this through `ALPM_EVENT_PACNEW_CREATED`, fired mid-extraction
    /// and kept nowhere; a front end that wants to act on it afterwards has to read its own log
    /// back. See [`crate::merge`] for what acts on this.
    pub pacnews: Vec<PathBuf>,
    /// `.pacsave` files created, by root-relative path, in step order.
    ///
    /// A file rotated out of the way to make room for one of these is not here. It was already
    /// the user's to resolve before this transaction ran.
    pub pacsaves: Vec<PathBuf>,
    /// Every scriptlet function that ran, in order, with how it ended.
    ///
    /// A scriptlet that failed lands here rather than in an error. libalpm discards the return
    /// value at every call site, and piko matches that — see [`crate::scriptlet`]. Unlike
    /// libalpm, piko does not *drop* the outcome: what happened comes back to the caller.
    pub scriptlets: Vec<ScriptletRun>,
    /// Every hook that ran, before and after, in order.
    pub hooks: Vec<hook::Run>,
    /// Every hook file that could not be read or parsed, in the order they were met.
    ///
    /// Collected per phase rather than once up front, so a warning about a file is reported
    /// twice, once for each phase that read the directory. libalpm does the same:
    /// `_alpm_hook_run` re-runs `_alpm_hook_validate` on every call. A file that cannot be used
    /// when the `PreTransaction` hooks are read refuses the transaction with
    /// [`Error::HooksUnusable`], which names it, so only the `PostTransaction` read reports one
    /// here.
    pub hook_problems: Vec<hook::Problem>,
    /// Everything that went wrong recording the transaction.
    ///
    /// Returned rather than raised: neither `pacman.log` nor the history store may fail a
    /// transaction. See [`crate::history`].
    pub history_problems: Vec<crate::history::Problem>,
    /// Everything that stopped a backup file from being preserved.
    ///
    /// Returned rather than raised. The package is going away either way, so a file left in
    /// place is a warning about that file rather than a broken transaction.
    pub backup_problems: Vec<BackupProblem>,
    /// Every file of a removed package, or of a replaced version, that is still on disk.
    ///
    /// Returned rather than raised, for the same reason. No package owns these files any more.
    pub removal_problems: Vec<RemovalProblem>,
    /// The installed packages that call for a restart, by name, in step order.
    ///
    /// Each replaced an installed version that the running system keeps in memory: the
    /// running kernel, CPU microcode, `glibc` or `systemd`. Empty for a root other than `/`,
    /// where nothing runs, and for a transaction that stopped. libalpm has no counterpart.
    pub restart_advised: Vec<String>,
    /// The release of the running kernel, when the transaction left its modules on disk without an
    /// owner. See [`crate::kept_modules`].
    pub modules_kept: Option<String>,
    /// Why the modules of the running kernel were deleted instead.
    pub modules_problem: Option<crate::kept_modules::Problem>,
    /// The programs that still run a file this transaction replaced or removed. A frontend can
    /// offer [`crate::services::restart`] for the services.
    ///
    /// Read once the `PostTransaction` hooks are done, because a hook can restart a service.
    /// Empty for a root other than `/`, for a transaction that stopped, and for one that replaced
    /// `glibc` or `systemd`: every program is then an old version, and
    /// [`Report::restart_advised`] says so.
    pub stale: crate::services::Stale,
    /// The files whose contents the transaction destroyed and no package holds, relative to the
    /// root: the ones that `--overwrite` replaced, and the edited backup files that `--nosave`
    /// deleted.
    ///
    /// A transaction that stopped can name a file that it did not reach.
    pub destroyed: Vec<PathBuf>,
    /// Those of [`Report::destroyed`] that the stash holds a copy of. An undo brings them back.
    pub stashed: Vec<PathBuf>,
    /// What the stash could not do. [`Transaction::stash_problems`] names what was known before
    /// the commit.
    pub stash_problems: Vec<crate::stash::Problem>,
}

impl Report {
    /// The sentence that names the files the stash copied, and why, or `None` when it copied none.
    ///
    /// The paths are joined onto `root`. The first ten are named and the others counted, because
    /// one `--overwrite` pattern can release thousands. Nothing is wrong, so it is not one of
    /// [`Report::warnings`].
    #[must_use]
    pub fn stash_note(&self, root: &Path) -> Option<Message> {
        if self.stashed.is_empty() {
            return None;
        }
        let note = Message::new("txn-stashed").arg("count", self.stashed.len());
        Some(crate::stash::with_paths(note, &self.stashed, root))
    }

    /// The sentence that says the modules of the running kernel are still there, or `None` when the
    /// transaction kept none.
    #[must_use]
    pub fn modules_note(&self) -> Option<Message> {
        let release = self.modules_kept.as_ref()?;
        Some(Message::new("txn-modules-kept").arg("release", piko_db::printable(release)))
    }

    /// The sentence that says other programs than the services of [`Report::stale`] still run old
    /// versions, and how to end them, or `None` when there is none.
    ///
    /// `None` too when a restart is advised: it ends them all, and the user already reads that.
    #[must_use]
    pub fn stale_note(&self) -> Option<Message> {
        let says_more = self.stale.others && self.restart_advised.is_empty();
        says_more.then(|| Message::new("txn-stale-programs"))
    }

    /// What the user must read about a transaction, one message per problem, whether it
    /// completed or stopped.
    ///
    /// It covers a scriptlet or a hook whose output was cut, a hook that failed or was skipped,
    /// a hook file that could not be used, a record that could not be written, a backup file
    /// that was not preserved, a file that could not be removed, and what the stash could not do,
    /// and modules of the running kernel that were not kept. None of them changes the outcome of
    /// the transaction.
    ///
    /// The hook that stopped a transaction is not here: the error names it.
    ///
    /// A failed scriptlet is not here. A frontend shows it with its output, from
    /// [`Report::scriptlets`].
    #[must_use]
    pub fn warnings(&self) -> Vec<Message> {
        let mut warnings = Vec::new();
        for run in self.scriptlets.iter().filter(|run| run.outcome.truncated) {
            warnings.push(
                Message::new("txn-scriptlet-truncated")
                    .arg("package", piko_db::printable(&run.package)),
            );
        }
        let problems = (self.hook_problems.iter().map(ToString::to_string))
            .chain(self.backup_problems.iter().map(ToString::to_string))
            .chain(self.removal_problems.iter().map(ToString::to_string));
        warnings.extend(problems.map(|problem| {
            Message::new("txn-error-quoted").arg("text", piko_db::printable_lines(&problem))
        }));
        warnings.extend(self.history_problems.iter().map(piko_i18n::Localize::message));
        warnings.extend(self.stash_problems.iter().map(piko_i18n::Localize::message));
        warnings.extend(self.modules_problem.iter().map(piko_i18n::Localize::message));
        for run in &self.hooks {
            let hook = piko_db::printable(&run.name);
            if run.outcome.as_ref().is_some_and(|outcome| outcome.truncated) {
                warnings.push(Message::new("txn-hook-truncated").arg("hook", hook.clone()));
            }
            if !run.succeeded() && !run.fatal {
                warnings.push(
                    Message::new("txn-hook-failed")
                        .arg("hook", hook)
                        .arg("reason", piko_db::printable(&run.failure_reason())),
                );
            }
        }
        warnings
    }
}

/// Why a backup file could not be preserved the way a removal intended.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum BackupProblem {
    /// The file was left where it is, because the `.pacsave` beside it could not be rotated.
    #[error("{} was left in place: {}", piko_db::printable_path(path), piko_db::printable(reason))]
    RotationImpossible {
        /// The file that is still there.
        path: PathBuf,
        /// What stopped the rotation.
        reason: String,
    },
}

/// Why a file that a removal or an upgrade had to delete is still on disk.
///
/// Its package no longer lists it, so nothing but this names it.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum RemovalProblem {
    /// The system refused the deletion.
    #[error("cannot remove {}: {}", piko_db::printable_path(path), piko_db::printable(reason))]
    Refused {
        /// The file that is still there, relative to the root.
        path: PathBuf,
        /// What the system answered.
        reason: String,
    },
    /// The file is beneath a symbolic link, which piko does not follow.
    #[error(
        "{} was left in place: {} is a symbolic link",
        piko_db::printable_path(path),
        piko_db::printable_path(link)
    )]
    BeneathLink {
        /// The file that is still there, relative to the root.
        path: PathBuf,
        /// The link on the way to it.
        link: PathBuf,
    },
}

/// One scriptlet function that piko ran.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ScriptletRun {
    /// The package whose scriptlet it was.
    pub package: String,
    /// Which of the six functions.
    pub kind: scriptlet::Kind,
    /// How it ended.
    pub outcome: crate::exec::Outcome,
}

/// Steps are known; nothing has been touched.
#[derive(Debug)]
pub struct Planned {
    steps: Vec<Step>,
}

/// How package signatures are checked.
///
/// A transaction a solver planned takes its verification from its
/// [`crate::TransactionPlan`], built from `pacman.conf`'s `SigLevel`. It cannot be set apart
/// from that configuration: `SigLevel = Never` is how such a transaction checks nothing.
///
/// [`Transaction::new`], for steps no solver planned, takes one as an argument. It has no
/// default: a caller that checks nothing writes [`Verification::Disabled`], and the choice is
/// then in its code rather than in a default it never read. `Disabled` keeps this crate usable
/// without a keyring, and a chroot built from scratch has none. libalpm's handle is zeroed
/// instead (`handle.c:46`), so nothing is checked until the frontend sets a `SigLevel`.
///
/// Neither constructor lets a caller change the verification afterwards. A setter would also
/// apply to [`Transaction::from_plan`], and remove the check its plan decided.
#[derive(Debug)]
pub enum Verification {
    /// Do not check signatures. `%VALIDATION%` will record `none`, truthfully.
    Disabled,
    /// Check every package against `keyring`, under `policy`.
    Enabled {
        /// The GnuPG keyring to verify against — pacman's is `/etc/pacman.d/gnupg`.
        keyring: Keyring,
        /// What the configured `SigLevel` demands of a package.
        policy: Policy,
    },
}

/// What a package's validation checked. `%VALIDATION%` records it.
///
/// The distinction between "accepted having verified" and "accepted because the policy asked
/// for nothing" is not cosmetic. It is exactly what `%VALIDATION%` records. Conflating them
/// would write `pgp` into the database for a package nobody checked.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub struct Validation {
    /// The file's SHA-256 matched the one its repository database publishes.
    pub sha256: bool,
    /// A signature over the file was checked and accepted.
    pub signature: bool,
}

impl Validation {
    /// The `%VALIDATION%` values, in the order libalpm writes them (`be_local.c:1058`).
    #[must_use]
    pub fn recorded(self) -> Vec<PackageValidation> {
        let mut recorded = Vec::new();
        if self.sha256 {
            recorded.push(PackageValidation::Sha256);
        }
        if self.signature {
            recorded.push(PackageValidation::Pgp);
        }
        if recorded.is_empty() {
            recorded.push(PackageValidation::None);
        }
        recorded
    }
}

/// Validates one package file, as `_alpm_pkg_validate_internal` does (`be_package.c:279`).
///
/// `published` is what the package's repository database says about its file. It is `None` for
/// a package file named on the command line, which has no repository. The checks are libalpm's:
///
/// - When the policy checks signatures and the database publishes a `%PGPSIG%`, the file is
///   verified against that signature alone. The `.sig` beside the file is not read.
/// - Otherwise, when the policy checks signatures, the `.sig` beside the file is verified.
/// - When `published` is known, `%SHA256SUM%` is compared in every case except the first.
///   So under `SigLevel = Never` a repository package is still compared with its database. A
///   signature from the database covers the whole file, so the checksum adds nothing there.
///
/// A database signature binds the file to the database that planned it, as the checksum does.
/// A `.sig` from the mirror binds the file to its signer only.
///
/// The policy applied is `policy_overrides`' entry for `file_name`, keyed by cache file name —
/// a repository's `SigLevel` can differ from another's. It falls back to
/// [`Verification::Enabled`]'s own `policy` when `file_name` has no more specific answer. In
/// current practice that is only a candidate whose repository could not be resolved.
///
/// This is a free function rather than a method, because `piko install -w` verifies what it
/// downloaded without ever building a [`Transaction`]. libalpm checks under `-Sw` too:
/// `check_validity` (`sync.c:1275`) runs before `_alpm_sync_load`'s
/// `ALPM_TRANS_FLAG_DOWNLOADONLY` return. One shared function keeps the two answers from
/// drifting. [`Transaction::verify`] and the download path share `Keyring::check` for the same
/// reason, rather than each deciding what a missing `.sig` means.
///
/// # Errors
///
/// [`Error::ChecksumMismatch`] if the file is not the one the database publishes.
/// [`Error::SignatureUncheckable`] if the keyring could not answer at all, or
/// [`Error::SignatureRejected`] if it answered and the policy refuses the result.
pub fn validate_package(
    verification: &Verification,
    policy_overrides: &HashMap<String, Policy>,
    published: Option<&Published>,
    file_name: &PackageFileName,
    package: &Path,
) -> Result<Validation> {
    let checking = match verification {
        Verification::Enabled { keyring, policy } => {
            let policy = policy_overrides.get(&file_name.to_string()).copied().unwrap_or(*policy);
            policy.check.then_some((keyring, policy))
        }
        Verification::Disabled => None,
    };
    let from_database = checking.is_some() && published.is_some_and(Published::has_signature);

    let mut validation = Validation::default();
    if let Some(published) = published
        && !from_database
    {
        published.check_checksum(package)?;
        validation.sha256 = true;
    }
    let Some((keyring, policy)) = checking else { return Ok(validation) };

    let embedded = match published {
        Some(published) => published.decoded_signature(package)?,
        None => None,
    };
    // `Keyring::check` owns the rule that a missing `.sig` is the policy's problem, not an
    // error. The repository-database check shares it, so the two cannot drift.
    let verdict = match &embedded {
        Some(signature) => keyring.check_bytes(package, signature, policy),
        None => keyring.check(package, policy),
    }
    .map_err(|error| Error::SignatureUncheckable { package: package.to_path_buf(), error })?;

    match verdict {
        Verdict::Accepted { verified } => {
            validation.signature = verified;
            Ok(validation)
        }
        Verdict::Rejected(rejection) => Err(Error::SignatureRejected {
            package: package.to_path_buf(),
            repository: published.and_then(Published::repository).cloned().map(Box::new),
            unsigned: rejection == piko_sig::Rejection::MissingRequired,
            refusal: crate::SignatureRefusal::Policy(rejection),
            discarded: crate::Discarded::No,
        }),
    }
}

/// What [`validate_package`] needs to know besides the file: the same for a whole plan.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Rules<'a> {
    /// What the configured `SigLevel` demands.
    pub(crate) verification: &'a Verification,
    /// The policy of each package that has its own, keyed by cache file name.
    pub(crate) policies: &'a HashMap<String, Policy>,
    /// What the repository databases publish, keyed by cache file name.
    pub(crate) published: &'a HashMap<String, Published>,
}

impl Rules<'_> {
    /// Validates `file` as the package `package`, with [`validate_package`].
    pub(crate) fn validate(&self, package: &PackageFileName, file: &Path) -> Result<Validation> {
        validate_package(
            self.verification,
            self.policies,
            self.published.get(&package.to_string()),
            package,
            file,
        )
    }
}

/// What [`prepare`] answers: the package and its target, or its refusal, with `true` when the
/// file must be removed from the cache.
type Preparation = std::result::Result<(Prepared, conflict::Target), (Box<Error>, bool)>;

/// Why the packages of a plan were refused, before its error is built.
enum Refused {
    /// Something other than the check of one package.
    Plan(Error),
    /// The package at this index. The refusal is in the slot of the check that made it.
    Package(usize),
}

impl From<Error> for Refused {
    fn from(error: Error) -> Self {
        Self::Plan(error)
    }
}

/// What [`Transaction::check_packages`] learned about every step, in step order.
struct Checked {
    /// Each package to install.
    packages: Vec<Prepared>,
    /// What each of [`Self::packages`] writes, in the same order.
    targets: Vec<conflict::Target>,
    /// Each entry to remove.
    doomed: Vec<Doomed>,
}

/// What [`Transaction::locate_steps`] found, up to the first step that failed.
struct Located {
    /// How many packages are located, from the first one.
    located: usize,
    /// The entries to remove, in step order.
    doomed: Vec<Doomed>,
    /// Why the pass stopped before the last step, if it did.
    stopped: Option<Error>,
}

/// One install step's package, with everything `verify` learned about it.
///
/// Gathered while the archive is open for conflict detection. So what a scriptlet runs is what
/// was verified. The commit reads the archive again for its payload alone.
#[derive(Clone, Debug)]
struct Prepared {
    path: PathBuf,
    /// Its `pkgname`, from the `.PKGINFO` already read.
    name: String,
    /// Its `pkgver`, likewise. The `pre_*` scriptlet needs it before extraction happens.
    version: String,
    /// The database entry it will become.
    ///
    /// Built at verify time, from [`Self::info`]. A name and version that do not form an entry
    /// mean the package cannot be recorded. That has to be known before anything is written.
    entry: EntryName,
    /// Its `.PKGINFO`, parsed.
    ///
    /// Parsed here rather than during the commit, and that placement is the point. A parse
    /// after [`crate::install::install`] has run would fail the step on a `.PKGINFO` the
    /// parser refuses. The package's payload would already be written into the root.
    info: PkgInfo,
    /// What its validation checked.
    ///
    /// Carried rather than recomputed. This is what `%VALIDATION%` records. Re-deriving it at
    /// write time would let the database claim a verification that never happened.
    validation: Validation,
    /// The bounds its archive is read under, its declared size included. Extraction reads the
    /// archive a second time, under the same bounds.
    limits: PackageLimits,
    /// Its `.INSTALL`, if it ships one.
    script: Option<Vec<u8>>,
    /// Every path it ships, as its archive spells them.
    ///
    /// libalpm's `newpkg` file list. The fake removal consults it to decide what it must not
    /// delete.
    files: FileList,
    /// Every path it declares `backup =` in its `.PKGINFO`.
    ///
    /// Two things need it. Extraction diverts the path to a `.pacnew` rather than overwrite
    /// the user's copy. The fake removal leaves that copy alone.
    backups: BTreeSet<String>,
    /// The version already installed under this package's name, which the install must replace.
    /// `None` for a fresh install.
    replaces: Option<Superseded>,
    /// What each of its payload members will occupy, for the disk-space estimate. Only the archive
    /// holds these sizes before the install.
    footprint: Vec<crate::space::MemberFootprint>,
    /// What its programs and libraries need. Emptied once the link check is over.
    links: crate::links::Collected,
}

impl Prepared {
    /// What this package ships, as a removal asks about it — libalpm's `newpkg`.
    ///
    /// `in_place` says that the old copy of a file this package also ships stays until its new
    /// version takes its place.
    const fn as_replacement(&self, in_place: bool) -> Replacement<'_> {
        Replacement { files: &self.files, backups: &self.backups, in_place }
    }

    /// Whether installing this package calls a function of its `.INSTALL` before extraction:
    /// `pre_upgrade` when it replaces an installed version, `pre_install` otherwise.
    ///
    /// [`scriptlet::run`] asks the same question before it starts the function, so the two
    /// always agree.
    fn calls_scriptlet_before(&self) -> bool {
        let kind = scriptlet::Kind::before_install(self.replaces.is_some());
        self.script.as_deref().is_some_and(|script| scriptlet::declares(script, kind.as_str()))
    }
}

/// The installed version an install replaces, read while its entry is still there.
///
/// This is libalpm's `oldpkg`. Carrying it is what lets [`extract_step`] run the "fake remove
/// transaction" of `add.c:508`, spelled
/// `_alpm_remove_single_package(handle, oldpkg, newpkg, 0, 0)`. That deletes the old version's
/// files before the new version is extracted. Without it, a package that drops a file between
/// versions leaves that file on disk owned by nobody.
#[derive(Clone, Debug)]
struct Superseded {
    /// The installed entry, `<name>-<version>`.
    entry: EntryName,
    /// Its architecture and install reason, for the history. `None` when its `desc` cannot be
    /// read: a record never refuses a transaction.
    former: Option<Former>,
    /// Its `%FILES%`, in database order — directories keep their trailing `/`.
    files: Vec<PathBuf>,
    /// Its `%BACKUP%` hashes, keyed by path.
    ///
    /// Two things need it, and they ask different questions. A `.pacsave` decision asks
    /// whether the user edited a file that is going away. Extraction asks what the *previous*
    /// package shipped, so it can tell an edited file from an untouched one.
    backups: BTreeMap<PathBuf, String>,
    /// The directories of [`Self::files`] that another installed package also lists, without
    /// their trailing `/`. Taking this entry apart leaves them in place, even when empty.
    ///
    /// Filled by `mark_shared_directories` once every step is known, since which packages still
    /// count as owners depends on what the transaction removes.
    shared_directories: BTreeSet<PathBuf>,
}

/// The `pacman.conf` path patterns a transaction obeys.
///
/// Shell globs, each list a [`PatternList`], the matcher the hook triggers use too. `NoExtract`
/// decides both what extraction writes and what a hook is told changed. Those two answers have to
/// come from one matcher, or they disagree about a `!` inversion.
///
/// This holds patterns rather than the predicates [`crate::install::Filters`] takes. This is the
/// *configured* policy, and it has to be handed on to [`hook::Summary`] as data. `Filters` stays
/// a predicate, so a test can supply an exact answer instead of a pattern that has to be right
/// twice.
#[derive(Clone, Debug, Default)]
pub struct Patterns {
    /// `NoExtract`: never written, and therefore never owned.
    ///
    /// libalpm consults this in exactly two places, and only one of them decides anything:
    /// extraction (`add.c:224`). The other suppresses a warning in the disk-space estimate,
    /// which charges for a `NoExtract` path regardless. piko does not count what it will not
    /// write. Neither implementation consults it in conflict detection, so a `NoExtract` path
    /// is still checked for conflicts.
    pub no_extract: PatternList,
    /// `NoUpgrade`: never overwritten; the packaged version lands beside it as `.pacnew`.
    ///
    /// Consulted by extraction (`add.c:303`) *and* by removal (`remove.c:592`). A file the
    /// user asked piko never to touch is not one a removal may delete either.
    pub no_upgrade: PatternList,
}

impl Patterns {
    /// Whether `path` is never extracted.
    pub(crate) fn skips(&self, path: &Path) -> bool {
        self.no_extract.matches(&path.to_string_lossy())
    }

    /// Whether `path` is never overwritten or removed.
    fn preserves(&self, path: &Path) -> bool {
        self.no_upgrade.matches(&path.to_string_lossy())
    }
}

/// What the package replacing a removed one ships — libalpm's `newpkg`.
#[derive(Clone, Copy, Debug)]
struct Replacement<'a> {
    files: &'a FileList,
    backups: &'a BTreeSet<String>,
    /// Whether a file this package also ships stays until its new version takes its place.
    in_place: bool,
}

impl Replacement<'_> {
    /// `should_skip_file`'s third clause (`remove.c:594`).
    ///
    /// The replacement ships this path *and* declares it a backup file. The user's copy stays
    /// where it is, and the packaged version lands beside it as a `.pacnew`. Deleting it here
    /// would throw away edits a moment before that happens.
    fn keeps(&self, stripped: &str) -> bool {
        self.backups.contains(stripped) && self.files.contains(stripped)
    }

    /// Whether the replacement ships the path exactly as spelled (`remove.c:487`).
    fn ships(&self, spelled: &str) -> bool {
        self.files.contains(spelled)
    }
}

/// Every package is available and verified, every entry to remove exists and is readable, and
/// no file is contested, all read under the database lock this state holds.
#[derive(Debug)]
pub struct Verified<'lock> {
    steps: Vec<Step>,
    /// Located packages, parallel to the install steps.
    packages: Vec<Prepared>,
    /// Entries to be removed, parallel to the removal steps.
    removals: Vec<Doomed>,
    /// Paths a removal step must leave alone because an install step now owns them.
    skip_remove: std::collections::BTreeSet<PathBuf>,
    /// What the hooks will be asked about.
    ///
    /// Built here, before anything changes, because it describes the *old* state as much as
    /// the new one. An upgrade's `old_files` and a removal's file list are only readable while
    /// the packages are still installed.
    summary: hook::Summary,
    /// What the disk-space estimate could not measure, if it ran at all.
    ///
    /// Returned rather than logged, like every other diagnostic this crate produces. Empty
    /// when `CheckSpace` is off, and empty on the ordinary system where everything measured.
    space_problems: Vec<crate::space::Problem>,
    /// The packages the transaction leaves without a library they need.
    link_problems: Vec<crate::links::Problem>,
    /// What the end of the transaction writes in the index of the libraries.
    link_update: crate::links::Update,
    /// The files the transaction destroys, and which of them it copies first.
    stash: crate::stash::Selection,
    /// The files that stay for the running kernel.
    kept: Option<Kept>,
    /// The lock every check above was made under, held until the commit ends.
    lock: &'lock DbLock,
}

/// The lock is held, the journal is written, and the records are open.
#[derive(Debug)]
pub struct Staged<'lock> {
    steps: Vec<Step>,
    packages: Vec<Prepared>,
    removals: Vec<Doomed>,
    skip_remove: std::collections::BTreeSet<PathBuf>,
    summary: hook::Summary,
    stash: crate::stash::Selection,
    link_update: crate::links::Update,
    kept: Option<Kept>,
    /// The root every step writes into, opened before the journal.
    root: RootDir,
    /// What runs scriptlets and hooks. `None` when neither can run.
    ///
    /// Built before the journal, like `root`. A failure here leaves nothing behind.
    runner: Option<Runner>,
    journal: Journal,
    /// Where this transaction records what it does. Opened with the journal, before the
    /// first mutation, so an unwritable `LogFile` is reported while nothing has changed.
    ///
    /// An `Option` so the commit can take it out of the state. The ending is then written
    /// from one place, after the apply loop has returned however it returned.
    recorder: Option<Recorder>,
    lock: &'lock DbLock,
}

/// A transaction against one root and one database.
#[derive(Debug)]
pub struct Transaction<S> {
    root_path: PathBuf,
    dbpath: PathBuf,
    limits: PackageLimits,
    ownership: Ownership,
    overwrite: Overwrite,
    walk_limits: WalkLimits,
    verification: Verification,
    policy_overrides: HashMap<String, Policy>,
    expectations: HashMap<String, Expected>,
    published: HashMap<String, Published>,
    patterns: Patterns,
    scriptlets: bool,
    hook_dirs: Vec<PathBuf>,
    recording: Recording,
    undoes: Option<String>,
    /// The installed and incoming packages that no repository holds, when they are known.
    foreign: Option<BTreeSet<String>>,
    /// Whether the transaction updates the whole system.
    updates_system: bool,
    allow_broken_links: bool,
    check_space: bool,
    cancel: Option<piko_net::Cancel>,
    /// The release of the running kernel, when the root is the running system's.
    running: Option<String>,
    state: S,
}

impl<S> Transaction<S> {
    /// The database directory this transaction records into.
    pub(crate) fn dbpath(&self) -> &Path {
        &self.dbpath
    }

    /// This transaction in the state `next` makes of its current one, with its configuration
    /// unchanged.
    fn map_state<T>(self, next: impl FnOnce(S) -> T) -> Transaction<T> {
        Transaction {
            root_path: self.root_path,
            dbpath: self.dbpath,
            limits: self.limits,
            ownership: self.ownership,
            overwrite: self.overwrite,
            walk_limits: self.walk_limits,
            verification: self.verification,
            policy_overrides: self.policy_overrides,
            expectations: self.expectations,
            published: self.published,
            patterns: self.patterns,
            scriptlets: self.scriptlets,
            hook_dirs: self.hook_dirs,
            recording: self.recording,
            undoes: self.undoes,
            foreign: self.foreign,
            updates_system: self.updates_system,
            allow_broken_links: self.allow_broken_links,
            check_space: self.check_space,
            cancel: self.cancel,
            running: self.running,
            state: next(self.state),
        }
    }
}

impl Transaction<Planned> {
    /// Whether the plan holds no step at all.
    pub(crate) fn has_no_step(&self) -> bool {
        self.state.steps.is_empty()
    }

    /// Plans a solved plan's steps against `root` and `dbpath`, with everything `verify`
    /// compares the incoming packages with.
    ///
    /// This is the constructor for a transaction a solver planned. [`TransactionPlan`] carries
    /// the steps, the fields each `.PKGINFO` must repeat, and each repository package's
    /// `%SHA256SUM%` and `%PGPSIG%`, built together from one plan. See there for what each
    /// adds.
    ///
    /// The signature check comes from `plan` too: the keyring, and each package's own policy,
    /// the repository's `SigLevel` or a named file's `LocalFileSigLevel`/`RemoteFileSigLevel`.
    /// So a caller cannot leave it off by forgetting it, or change it apart from the
    /// configuration the plan was built from.
    ///
    /// [`TransactionPlan`]: crate::TransactionPlan
    #[must_use]
    pub fn from_plan(root: &Path, dbpath: &Path, plan: crate::plan::TransactionPlan) -> Self {
        let parts = plan.into_parts();
        let planned = Self::new(root, dbpath, parts.steps, parts.verification)
            .policy_overrides(parts.policies)
            .expectations(parts.expectations)
            .published(parts.published);
        Self {
            undoes: parts.undoes,
            foreign: parts.foreign,
            updates_system: parts.updates_system,
            ..planned
        }
    }

    /// Plans `steps` against `root` and `dbpath`, checking signatures as `verification` says.
    ///
    /// For steps that no solver planned. `verify` then checks each archive's name and version
    /// against its step, and its signature against the `.sig` beside it, under
    /// `verification`. It compares no other field, and no `%SHA256SUM%` or `%PGPSIG%`, because
    /// nothing here says what they should be. [`Verification::Disabled`] checks no signature;
    /// see [`Verification`]. A caller with a solved plan uses [`Transaction::from_plan`].
    #[must_use]
    pub fn new(root: &Path, dbpath: &Path, steps: Vec<Step>, verification: Verification) -> Self {
        Self {
            root_path: root.to_path_buf(),
            dbpath: dbpath.to_path_buf(),
            limits: PackageLimits::default(),
            ownership: Ownership::FromArchive,
            overwrite: Overwrite::default(),
            walk_limits: WalkLimits::default(),
            verification,
            policy_overrides: HashMap::new(),
            expectations: HashMap::new(),
            published: HashMap::new(),
            patterns: Patterns::default(),
            // Off by default, unlike pacman, for the same reason `--root` has no default: this
            // runs vendor shell code with piko's privileges. The CLI turns it on, so `piko
            // install` behaves like pacman. A library caller has to say so explicitly.
            scriptlets: false,
            hook_dirs: Vec::new(),
            // Records nothing by default, like `scriptlets`. A library caller opts in.
            recording: Recording::default(),
            undoes: None,
            foreign: None,
            updates_system: false,
            allow_broken_links: false,
            // Off by default. libalpm's own default is off too; it is Arch's shipped
            // `pacman.conf` that turns `CheckSpace` on, and the CLI reads that directive.
            check_space: false,
            // No flag by default, so the commit runs to the end. A library caller opts in.
            cancel: None,
            running: crate::restart::running(root),
            state: Planned { steps },
        }
    }

    /// Runs each package's `.INSTALL` scriptlet at the six points libalpm does.
    ///
    /// Off by default — see [`Transaction::new`]. pacman's `--noscriptlet` is the CLI's way of
    /// turning it back off.
    #[must_use]
    pub const fn scriptlets(mut self, enabled: bool) -> Self {
        self.scriptlets = enabled;
        self
    }

    /// Refuses the transaction during [`Transaction::verify`] unless every filesystem it writes
    /// to can hold its peak occupancy — `pacman.conf`'s `CheckSpace`.
    ///
    /// Off by default, as it is in libalpm. Only the transaction's own writes are weighed here.
    /// The space a download needs is a separate question, asked by
    /// [`crate::DownloadingSource::check_space`] before anything is fetched.
    ///
    /// A transaction that installs nothing runs no check. A removal can only free space, and
    /// libalpm skips the whole check for one for that reason.
    #[must_use]
    pub const fn check_space(mut self, enabled: bool) -> Self {
        self.check_space = enabled;
        self
    }

    /// Runs the hooks found in `directories` before and after the transaction.
    ///
    /// The default is an empty list, which runs nothing. These are the configured `HookDir`s —
    /// **host** paths, not paths inside the root. See [`crate::hook`] for why that asymmetry is
    /// deliberate.
    ///
    /// The directories are taken rather than an already-collected [`Hooks`] **on purpose**. The
    /// set of hook files is read once per phase, at the moment that phase runs. So a hook file
    /// the transaction itself installs or deletes is seen exactly as libalpm sees it.
    #[must_use]
    pub fn hook_dirs(mut self, directories: Vec<PathBuf>) -> Self {
        self.hook_dirs = directories;
        self
    }

    /// Sets whether the archive's ownership is applied. Requires privilege when it is.
    #[must_use]
    pub const fn ownership(mut self, ownership: Ownership) -> Self {
        self.ownership = ownership;
        self
    }

    /// Sets the per-package bounds.
    #[must_use]
    pub const fn limits(mut self, limits: PackageLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Lets [`Transaction::verify`] pass a transaction that leaves a package of a repository without
    /// a library it needs. Each one is then a warning of [`Transaction::link_problems`].
    ///
    /// Off by default: `verify` refuses it with [`Error::BrokenLinks`]. An undo is never refused.
    #[must_use]
    pub const fn allow_broken_links(mut self, allowed: bool) -> Self {
        self.allow_broken_links = allowed;
        self
    }

    /// Releases the paths `overwrite` accepts from file-conflict detection.
    ///
    /// pacman's `--overwrite`. It excuses a *file* whose owner disagrees, including one the
    /// package replaces with a directory. It never excuses a directory on disk. See
    /// [`conflict::decision::Resolution::Overwritten`].
    #[must_use]
    pub fn overwrite(mut self, overwrite: Overwrite) -> Self {
        self.overwrite = overwrite;
        self
    }

    /// Overrides the verification's policy for specific package files, keyed by cache file
    /// name (matching [`crate::source::CacheDirSource`]'s own key — `PackageFileName` has no
    /// `Hash` impl).
    ///
    /// A repository's `SigLevel` can differ from another's, unlike a database's single value.
    /// So a package is checked against the policy that governs *its* repository, rather than
    /// against one value for the whole transaction. The verification's own `policy` remains the
    /// fallback for a file this map has no answer for. [`Transaction::from_plan`] sets it from
    /// the plan. It is not public, for the reason [`Verification`] gives.
    #[must_use]
    pub(crate) fn policy_overrides(mut self, overrides: HashMap<String, Policy>) -> Self {
        self.policy_overrides = overrides;
        self
    }

    /// What the plan says each incoming package is, keyed by cache file name.
    ///
    /// `verify` compares every archive's `.PKGINFO` with its entry: the installed size and the
    /// five relation lists `check_pkg_matches_db` compares (`sync.c:1113`). The name and the
    /// version are compared for every install, from the step's own file name. A file with no
    /// entry here gets only that half. [`Transaction::from_plan`] sets it; the default is empty.
    #[must_use]
    pub(crate) fn expectations(mut self, expectations: HashMap<String, Expected>) -> Self {
        self.expectations = expectations;
        self
    }

    /// What each incoming package's repository database publishes about its file, keyed by
    /// cache file name.
    ///
    /// `verify` checks every file with an entry here against its `%SHA256SUM%`, and against its
    /// `%PGPSIG%` in place of the `.sig` beside it. See `validate_package` for which check
    /// runs when. A file with no entry gets the `.sig` check alone, as a named file does.
    /// [`Transaction::from_plan`] sets it; the default is empty.
    #[must_use]
    pub(crate) fn published(mut self, published: HashMap<String, Published>) -> Self {
        self.published = published;
        self
    }

    /// Applies `pacman.conf`'s `NoExtract` and `NoUpgrade` patterns, to extraction and to the hook
    /// triggers. The default is empty, which treats no path specially.
    #[must_use]
    pub fn patterns(mut self, patterns: Patterns) -> Self {
        self.patterns = patterns;
        self
    }

    /// Records what the transaction does, into `pacman.log` and the history store.
    ///
    /// The default records nothing, the same posture [`Transaction::scriptlets`] takes: a
    /// library caller says where its records go, or gets none. Neither record can fail a
    /// transaction — see [`crate::history`].
    #[must_use]
    pub fn recording(mut self, recording: Recording) -> Self {
        self.recording = recording;
        self
    }

    /// Lets `cancel` stop the commit between two steps.
    ///
    /// The default is no flag, which runs every step.
    ///
    /// [`Transaction::verify_with_progress`] reads the flag at each phase boundary and once
    /// per package. It applies nothing, so it stops with [`Error::Cancelled`] and leaves no
    /// journal.
    ///
    /// [`Transaction::commit_with_progress`] reads it once per step, before that step starts.
    /// The step already running therefore finishes. The commit then stops with the same error
    /// and leaves the journal in place. The journal names what was applied. A stop before the
    /// first step applied nothing, and removes the journal instead.
    ///
    /// This is the same flag a download reads, so one Ctrl+C covers every phase. Each read
    /// sits on a boundary. A flag raised inside one long extraction waits for that
    /// extraction.
    #[must_use]
    pub fn cancel(mut self, cancel: piko_net::Cancel) -> Self {
        self.cancel = Some(cancel);
        self
    }

    /// Returns [`Error::Cancelled`] when [`Transaction::cancel`]'s flag is raised.
    ///
    /// [`Transaction::verify_with_progress`] calls this at each phase boundary, and once per
    /// package inside its loops. Verification reads whole package files, so one phase can run
    /// for a long time on a large transaction. A flag read only at the end of a phase leaves
    /// the user waiting. Nothing on screen says the stop was taken.
    ///
    /// Nothing is applied during verification, so `completed` is always zero here.
    fn stop_if_cancelled(&self, total: usize) -> Result<()> {
        if self.cancel.as_ref().is_some_and(piko_net::Cancel::is_requested) {
            return Err(Error::Cancelled { completed: 0, total });
        }
        Ok(())
    }

    /// Locates and reads every package, verifies its signature, checks every entry to be
    /// removed, and finds file conflicts.
    ///
    /// This up-front pass shortens the commit's failure modes. Three failures are found before
    /// anything has changed, rather than half-way through:
    ///
    /// - a missing package file,
    /// - a `.PKGINFO` that cannot be recorded,
    /// - a file two packages both claim.
    ///
    /// It runs under `lock`, the `db.lck` of this transaction's `dbpath`. The checks read the
    /// local database: which files each installed package owns, which entries exist. Another
    /// package manager changing that database between this check and the commit would make
    /// every answer stale, and a conflict check would then clear a write over a file it never
    /// saw. So the lock is taken first, and the transaction holds it until the commit ends.
    ///
    /// # Errors
    ///
    /// [`Error::Database`] wrapping `WrongLock` if `lock` is not this `dbpath`'s.
    /// [`Error::UnfinishedTransaction`] or [`Error::JournalUnreadable`] if a previous transaction
    /// left its journal. [`Error::NotAvailable`] if a package cannot be supplied.
    /// [`Error::UnusableSource`] if an entry to be removed is not installed, or a package's
    /// `.PKGINFO` cannot be read.
    /// [`Error::FileConflicts`] if the transaction would write a file it does not own.
    pub fn verify<'lock>(
        self,
        lock: &'lock DbLock,
        source: &dyn crate::source::PackageSource,
    ) -> Result<Transaction<Verified<'lock>>> {
        self.verify_with_progress(lock, source, &mut |_| {})
    }

    /// As [`Transaction::verify`], reporting progress through `progress` as it runs.
    ///
    /// # Errors
    ///
    /// As [`Transaction::verify`].
    pub fn verify_with_progress<'lock>(
        self,
        lock: &'lock DbLock,
        source: &dyn crate::source::PackageSource,
        progress: &mut dyn FnMut(VerifyEvent),
    ) -> Result<Transaction<Verified<'lock>>> {
        // A lock over another database protects nothing this transaction reads.
        if lock.path().parent() != Some(self.dbpath.as_path()) {
            return Err(Error::Database(piko_db_write::Error::WrongLock {
                lock: lock.path().to_path_buf(),
                dbpath: self.dbpath,
            }));
        }
        // First, before anything is downloaded or read. `stage` refuses again, under `db.lck`,
        // when it writes the journal.
        crate::journal::refuse_if_present(&self.dbpath)?;
        let local = LocalDatabase::open(self.dbpath.join("local"))
            .map_err(|error| Error::local_db(self.dbpath.join("local"), error))?;

        let Checked { mut packages, targets, doomed: mut doomed_entries } =
            self.check_packages(&local, source, progress)?;
        let summary = self.summarize(&packages, &targets, &doomed_entries);
        let kept = Kept::select(self.running.as_deref(), &summary);
        let removals: Vec<String> =
            doomed_entries.iter().map(|doomed| doomed.installed.entry.name().to_string()).collect();
        let total_steps = self.state.steps.len();

        {
            let removed: BTreeSet<&str> = removals.iter().map(String::as_str).collect();
            // Every entry a step takes apart, removed or replaced, in one pass over the file
            // lists.
            let mut taken_apart: Vec<(&mut Superseded, Option<Replacement<'_>>)> = doomed_entries
                .iter_mut()
                .map(|doomed| (&mut doomed.installed, None))
                .chain(packages.iter_mut().filter_map(|package| {
                    let Prepared { replaces, files, backups, .. } = package;
                    let replacement = Replacement { files, backups, in_place: false };
                    replaces.as_mut().map(|old| (old, Some(replacement)))
                }))
                .collect();
            self::mark_shared_directories(&local, &targets, &mut taken_apart, &removed);
        }

        // The last read before the conflict check. That check walks the filesystem once for
        // the whole plan, so it cannot be interrupted part-way.
        self.stop_if_cancelled(total_steps)?;
        let root = RootDir::open(&self.root_path)?;
        progress(VerifyEvent::ConflictCheckStarted);
        let check =
            conflict::check(&root, &local, &targets, &removals, &self.overwrite, &self.walk_limits);
        if !check.is_clear() {
            return Err(Error::FileConflicts { conflicts: check.conflicts });
        }

        let (link_problems, link_update) =
            self.check_links(&root, &local, &packages, &doomed_entries, progress)?;
        // An undo repairs a system, so nothing here stops it.
        if !self.allow_broken_links && self.undoes.is_none() {
            let problems: Vec<_> =
                link_problems.iter().filter(|problem| problem.breaks()).cloned().collect();
            if !problems.is_empty() {
                return Err(Error::BrokenLinks { problems, updates_system: self.updates_system });
            }
        }
        for package in &mut packages {
            package.links = crate::links::Collected::default();
        }

        // Where `_alpm_sync_check` asks it, and the last point at which refusing costs nothing:
        // `stage` writes the journal. An install-free transaction is not asked at all, matching
        // libalpm, which keeps the whole of `_alpm_sync_check` behind `if(trans->add)`.
        let space_problems = if self.check_space && !packages.is_empty() {
            progress(VerifyEvent::DiskSpaceCheckStarted);
            self.weigh_space(&root, &packages, &doomed_entries, kept.as_ref())?
        } else {
            Vec::new()
        };

        let destroyed = self.destroyed(&root, &check, &doomed_entries);
        let installs = packages
            .iter()
            .flat_map(|package| &package.footprint)
            .fold(0_u64, |total, member| total.saturating_add(member.size));
        let stash = crate::stash::select(&root, &self.dbpath, destroyed, installs);

        Ok(self.map_state(|planned| Verified {
            steps: planned.steps,
            packages,
            removals: doomed_entries,
            skip_remove: check.skip_remove,
            summary,
            space_problems,
            link_problems,
            link_update,
            stash,
            kept,
            lock,
        }))
    }

    /// The packages this transaction leaves without a library they need. See [`crate::links`].
    ///
    /// # Errors
    ///
    /// [`Error::Cancelled`] alone. A file that cannot be read never refuses the transaction.
    fn check_links(
        &self,
        root: &RootDir,
        local: &LocalDatabase,
        packages: &[Prepared],
        doomed: &[Doomed],
        progress: &mut dyn FnMut(VerifyEvent),
    ) -> Result<(Vec<crate::links::Problem>, crate::links::Update)> {
        let replaced = packages.iter().filter_map(|package| package.replaces.as_ref());
        let outgoing = replaced.chain(doomed.iter().map(|doomed| &doomed.installed));
        let cancel = self.cancel.as_ref();
        let input = crate::links::Input {
            root,
            dbpath: &self.dbpath,
            local,
            incoming: packages
                .iter()
                .map(|package| crate::links::Incoming {
                    entry: &package.entry,
                    collected: &package.links,
                    ships: &package.files,
                    depends: &package.info.depends,
                    provides: &package.info.provides,
                })
                .collect(),
            outgoing: outgoing.map(|old| (old.entry.name_str(), old.files.as_slice())).collect(),
            skips: &|path| self.patterns.skips(path),
            keeps: &|path| self.patterns.preserves(path),
            foreign: self.foreign.as_ref(),
            threads: self::verify_threads(),
            cancelled: &|| cancel.is_some_and(piko_net::Cancel::is_requested),
        };
        crate::links::check(&input, &mut || progress(VerifyEvent::LinkCheckStarted)).map_err(
            |crate::links::Cancelled| Error::Cancelled {
                completed: 0,
                total: self.state.steps.len(),
            },
        )
    }

    /// The files whose contents this transaction destroys and no package holds.
    ///
    /// None when it could not be undone from them: an undo is not undone, and a transaction with no
    /// history store cannot be found again.
    fn destroyed(
        &self,
        root: &RootDir,
        check: &conflict::Check,
        doomed: &[Doomed],
    ) -> BTreeSet<PathBuf> {
        if self.undoes.is_some() || self.recording.store.is_none() {
            return BTreeSet::new();
        }
        let replaced = check.overwritten.iter().filter(|file| {
            let entry = if conflict::is_directory(&file.path.to_string_lossy()) {
                EntryKind::Directory
            } else {
                EntryKind::Other
            };
            // An overwritten path is new to the package, so no old version recorded a hash.
            let context = EntryContext {
                entry,
                existing: Existing::Other,
                in_file_list: true,
                no_extract: self.patterns.skips(&file.path),
                no_upgrade: self.patterns.preserves(&file.path),
                old_backup_hash: None,
                new_is_backup: file.backup,
            };
            decide(&context) == Disposition::Extract
        });
        // Collected without the `/` of a directory: the path names the file it replaces.
        let replaced = replaced.map(|file| file.path.components().collect());
        let removals = self.state.steps.iter().filter_map(|step| match step {
            Step::Remove { no_save, .. } => Some(*no_save),
            Step::Install { .. } => None,
        });
        let deleted =
            removals.zip(doomed).filter(|(no_save, _)| *no_save).flat_map(|(_, entry)| {
                deleted_unsaved(root, entry, &check.skip_remove, &self.patterns)
            });
        replaced.chain(deleted).collect()
    }

    /// Locates, validates and reads every package, and reads every entry to remove.
    ///
    /// `progress` receives each package as it is checked.
    ///
    /// # Errors
    ///
    /// The first failure in step order, whatever finished first.
    fn check_packages(
        &self,
        local: &LocalDatabase,
        source: &dyn crate::source::PackageSource,
        progress: &mut dyn FnMut(VerifyEvent),
    ) -> Result<Checked> {
        let incoming: Vec<PackageFileName> = self
            .state
            .steps
            .iter()
            .filter_map(|step| match step {
                Step::Install { package, .. } => Some(package.clone()),
                Step::Remove { .. } => None,
            })
            .collect();
        let candidates: Vec<Candidate<'_>> = incoming.iter().map(Candidate::new).collect();
        let preparations: Vec<OnceLock<Preparation>> =
            incoming.iter().map(|_| OnceLock::new()).collect();
        // Known up front, so `SignatureChecked` can report a total before a single package is
        // checked. Signature checking hashes the whole file, and can be the slowest step here
        // for a large package.
        let total_installs =
            self.state.steps.iter().filter(|step| matches!(step, Step::Install { .. })).count();
        let total_steps = self.state.steps.len();

        // The two checks of one package, each run once, by the first thread that asks for it. The
        // packages are independent. An archive is opened only after its own validation passed, so
        // a package that fails it is not read further, and a hostile archive gets no chance to
        // exercise the extractor.
        let rules = Rules {
            verification: &self.verification,
            policies: &self.policy_overrides,
            published: &self.published,
        };
        let validated = |index: usize| {
            candidates
                .get(index)
                .and_then(|candidate| candidate.validate(&rules))
                .is_some_and(Result::is_ok)
        };
        let prepared = |index: usize| {
            let candidate = candidates.get(index)?;
            let Some(Ok(validation)) = candidate.validate(&rules) else { return None };
            let (location, slot) = (candidate.location()?, preparations.get(index)?);
            Some(slot.get_or_init(|| {
                self::prepare(
                    local,
                    &self.expectations,
                    self.limits,
                    candidate.package,
                    location,
                    *validation,
                )
            }))
        };
        let threads = self::verify_threads();
        let cancel = self.cancel.as_ref();
        let cancelled = || cancel.is_some_and(piko_net::Cancel::is_requested);
        // A package that is already here, or that has just arrived, is checked while the others
        // are downloaded. Its refusal waits in its slot, so the order of the checks below does
        // not change. A file that cannot be located is left to the pass that reports it.
        let early = |index: usize| {
            if let Some(candidate) = candidates.get(index)
                && !cancelled()
                && source.contains(candidate.package)
                && candidate.locate(source).is_ok()
                && validated(index)
                && !cancelled()
            {
                let _ = prepared(index);
            }
        };

        let checked = ahead::during_prefetch(source, &incoming, threads, early, |fetched| {
            // The packages are fetched up front, `ParallelDownloads` at a time, so the loop below
            // finds every one already in the cache. A download that failed is simply still
            // missing, and `locate` reports it in its usual place. See `PackageSource::prefetch`.
            fetched?;
            let pass = self.locate_steps(local, source, &candidates);

            // Every package is validated, then every archive is read, each on a few threads. What
            // ran during the downloads answers at once. The failure returned is the first one in
            // step order, and a refused package comes before an archive that cannot be used.
            let stop = || Error::Cancelled { completed: 0, total: total_steps };
            let indexes: Vec<usize> = (0..pass.located).collect();
            let mut signature_checked = 0_usize;
            parallel::map_ordered(
                &indexes,
                threads,
                |&index| match index {
                    _ if cancelled() => Err(Refused::Plan(stop())),
                    index if validated(index) => Ok(()),
                    index => Err(Refused::Package(index)),
                },
                || {
                    signature_checked = signature_checked.saturating_add(1);
                    progress(VerifyEvent::SignatureChecked {
                        index: signature_checked,
                        total: total_installs,
                    });
                },
            )
            .map_err(|(_, refused)| refused)?;
            if let Some(error) = pass.stopped {
                return Err(Refused::Plan(error));
            }

            // Reading each archive answers two questions, and nothing else can answer either. What
            // will a package not yet installed write? And is its `.PKGINFO` one piko can record?
            // pacman loads the same files for the same reason before its own check, so this is not
            // a cost piko added. One walk answers both questions. Everything else that concerns one
            // package alone runs on the same thread, so the first failure in step order is still
            // the one returned.
            let mut verified_installs = 0_usize;
            parallel::map_ordered(
                &indexes,
                threads,
                |&index| match index {
                    _ if cancelled() => Err(Refused::Plan(stop())),
                    index if prepared(index).is_some_and(Result::is_ok) => Ok(()),
                    index => Err(Refused::Package(index)),
                },
                || {
                    verified_installs = verified_installs.saturating_add(1);
                    progress(VerifyEvent::PackageVerified {
                        index: verified_installs,
                        total: total_installs,
                    });
                },
            )
            .map_err(|(_, refused)| refused)?;
            Ok(pass.doomed)
        });

        // The checks are over, so each slot gives up what it holds.
        let mut checks =
            candidates.into_iter().zip(preparations.into_iter().map(OnceLock::into_inner));
        let doomed = match checked {
            Ok(doomed) => doomed,
            Err(Refused::Plan(error)) => return Err(error),
            Err(Refused::Package(index)) => {
                return Err(match checks.nth(index) {
                    Some((candidate, preparation)) => {
                        let unusable = preparation.and_then(Result::err);
                        self::refusal(
                            source,
                            candidate,
                            unusable.map(|(error, remove)| (*error, remove)),
                        )
                    }
                    None => self::not_located(),
                });
            }
        };
        let (packages, targets) = checks.filter_map(|(_, preparation)| preparation?.ok()).unzip();
        Ok(Checked { packages, targets, doomed })
    }

    /// Takes the steps in order, for what reads the local database or asks the package source.
    ///
    /// The first step that fails stops this pass. Its error waits until the packages located before
    /// it are validated, so that the failure of an earlier step still comes first.
    fn locate_steps(
        &self,
        local: &LocalDatabase,
        source: &dyn crate::source::PackageSource,
        candidates: &[Candidate<'_>],
    ) -> Located {
        let mut pass = Located { located: 0, doomed: Vec::new(), stopped: None };
        for step in &self.state.steps {
            let taken = self.stop_if_cancelled(self.state.steps.len()).and_then(|()| match step {
                Step::Install { package, .. } => {
                    // Before the download: a stale plan is refused without fetching anything.
                    if let Some(expected) = self.expectations.get(&package.to_string()) {
                        self::check_installed(local, package.name(), expected.replaced())?;
                    }
                    if let Some(candidate) = candidates.get(pass.located) {
                        candidate.locate(source)?;
                    }
                    pass.located = pass.located.saturating_add(1);
                    Ok(())
                }
                Step::Remove { entry, .. } => {
                    let Some(package) = self::check_installed(local, entry.name(), Some(entry))?
                    else {
                        return Err(Error::PlanStale {
                            name: entry.name().to_string(),
                            planned: Some(entry.as_str().to_owned()),
                            installed: None,
                        });
                    };
                    // Read here rather than left to the removal step, so the step needs no
                    // database of its own. Forcing the file list here also forces the backup
                    // list — see [`Doomed`].
                    pass.doomed.push(self::doomed(entry, package, self.scriptlets)?);
                    Ok(())
                }
            });
            if let Err(error) = taken {
                pass.stopped = Some(error);
                break;
            }
        }
        pass
    }

    /// What the hooks are asked about: every path and every package the transaction changes.
    ///
    /// `packages` and `targets` are the same packages, in the same order.
    fn summarize(
        &self,
        packages: &[Prepared],
        targets: &[conflict::Target],
        doomed: &[Doomed],
    ) -> hook::Summary {
        let added = packages.iter().zip(targets).map(|(package, target)| hook::trigger::Added {
            name: target.name.clone(),
            files: target.files.iter().map(str::to_owned).collect(),
            old_files: package.replaces.as_ref().map(|old| spell(&old.files)).unwrap_or_default(),
            replaces_installed: package.replaces.is_some(),
        });
        let removed = doomed.iter().map(|doomed| hook::trigger::Removed {
            name: doomed.installed.entry.name().to_string(),
            files: spell(&doomed.installed.files),
        });
        hook::Summary {
            added: added.collect(),
            removed: removed.collect(),
            // The list extraction obeys: a hook must not hear of a path that `NoExtract` stopped.
            no_extract: self.patterns.no_extract.clone(),
        }
    }

    /// Weighs what this transaction will write against what each filesystem has free.
    ///
    /// The root is canonicalized once. The mount table is the host's. So a relative `--root`,
    /// or one reached through a symlink, would match no mount point at all. It would then fail
    /// the coherence check for a reason that has nothing to do with disk space. libalpm
    /// resolves only its cache directory, and would mis-attribute such a root.
    fn weigh_space(
        &self,
        root: &RootDir,
        packages: &[Prepared],
        removals: &[Doomed],
        kept: Option<&Kept>,
    ) -> Result<Vec<crate::space::Problem>> {
        let canonical =
            std::fs::canonicalize(&self.root_path).unwrap_or_else(|_| self.root_path.clone());
        let removed: Vec<Cow<'_, [PathBuf]>> = removals
            .iter()
            .map(|entry| kept_modules::freed(&entry.installed.files, kept))
            .collect();
        let replaced: Vec<Option<Cow<'_, [PathBuf]>>> = (packages.iter())
            .map(|package| {
                package.replaces.as_ref().map(|old| kept_modules::freed(&old.files, kept))
            })
            .collect();
        let doomed: Vec<&[PathBuf]> = removed.iter().map(AsRef::as_ref).collect();
        let installs: Vec<crate::space::Install<'_>> = packages
            .iter()
            .zip(&replaced)
            .map(|(package, replaced)| crate::space::Install {
                footprint: &package.footprint,
                replaced: replaced.as_deref(),
            })
            .collect();
        crate::space::check_install(
            crate::space::mounts::MountTable::load()?,
            &canonical,
            root,
            &doomed,
            &installs,
            // Unlike libalpm, piko does not count the bytes it will not write.
            &|path| self.patterns.skips(path),
        )
    }
}

/// Refuses a step when the entry installed under `name` is not `planned`.
///
/// The plan is read and confirmed before `verify` takes `db.lck`, so another package manager
/// may have changed the database in between. A removal of a version no longer installed would
/// delete the files of the version that is, and then fail to remove its entry. An upgrade from a
/// version no longer installed could turn into a downgrade no one confirmed. `planned` is `None`
/// for a fresh install, which expects the name not to be installed. The entries are compared as
/// directory names, the local database's own source of truth.
///
/// Returns the installed package, which is `Some` whenever `planned` is.
///
/// # Errors
///
/// [`Error::PlanStale`] naming both entries.
fn check_installed<'a>(
    local: &'a LocalDatabase,
    name: &alpm_types::Name,
    planned: Option<&EntryName>,
) -> Result<Option<&'a LocalPackage>> {
    let installed = local.get(name);
    let entry = installed.map(LocalPackage::entry);
    if entry.map(EntryName::as_str) == planned.map(EntryName::as_str) {
        return Ok(installed);
    }
    Err(Error::PlanStale {
        name: name.to_string(),
        planned: planned.map(|entry| entry.as_str().to_owned()),
        installed: entry.map(|entry| entry.as_str().to_owned()),
    })
}

/// Fails unless the archive at `path` holds the package the plan named: by name and version,
/// and, when the plan supplied `expected`, by the fields `check_pkg_matches_db` compares.
///
/// The plan was built from a repository `desc`, or from a named file's `.PKGINFO` read before the
/// confirmation prompt. The archive read here can hold something else: a cache file under a
/// name it does not match, a mirror serving an older signed build under a newer file name, or a
/// named file replaced after the plan was shown. Each is signed by a trusted key, so the
/// signature check passes, and only this comparison refuses it.
///
/// This is `check_pkg_matches_db` (`sync.c:1113`): the name, the version, the installed size,
/// and `depend`, `conflict`, `replaces`, `provides` and `group`. libalpm runs it on every
/// repository package (`sync.c:1202`) and skips a named file, whose plan it built from that same
/// file. piko checks a named file too: the plan read it before the confirmation prompt, and the
/// transaction reads it again after.
///
/// # Errors
///
/// [`Error::UnusableSource`] naming what was planned and what the archive holds, or every
/// field that differs from the plan.
fn matches_plan(
    planned: &PackageFileName,
    expected: Option<&Expected>,
    path: &Path,
    info: &PkgInfo,
) -> Result<()> {
    let (name, version) = crate::pkginfo::name_and_version(info);
    if name != planned.name() || version != planned.version() {
        return Err(Error::UnusableSource {
            path: path.to_path_buf(),
            reason: format!(
                "it holds {name} {version}, but the plan installs {} {}",
                planned.name(),
                planned.version()
            ),
        });
    }
    let Some(expected) = expected else { return Ok(()) };
    let differences = expected.differences(&Expected::of_archive(info));
    if differences.is_empty() {
        return Ok(());
    }
    Err(Error::UnusableSource {
        path: path.to_path_buf(),
        reason: format!(
            "its .PKGINFO does not match the plan for {name} {version}: {} differ",
            differences.join(", ")
        ),
    })
}

/// Removes a cache file that was refused, through the source that served it, and says what
/// happened in `refusal`'s reason.
///
/// Three refusals remove a file: a `.PKGINFO` that does not match the plan, a SHA-256 that does
/// not match the database, and a signature that was read and refused. libalpm removes on all
/// three (`sync.c:1202`, and `sync.c:1055` for the other two). A package with no signature at
/// all is not removed, as libalpm's `ALPM_ERR_PKG_MISSING_SIG` is not. Neither is one whose
/// signature could not be checked: the keyring is at fault, not the file. libalpm asks
/// `ALPM_QUESTION_CORRUPTED_PKG` first (`sync.c:705`), and pacman answers yes by default. piko
/// removes without asking, which is that default. A file left in place is served again by the
/// next run and refused again, rather than downloaded afresh. A removal that fails is reported
/// beside the refusal and never replaces it: the refusal is the answer. Any other error is
/// returned as it is.
pub(crate) fn discard(
    source: &dyn crate::source::PackageSource,
    location: &crate::source::Location,
    mut refusal: Error,
) -> Error {
    let removal = || match source.discard(location) {
        Ok(true) => crate::Discarded::Removed,
        Ok(false) => crate::Discarded::No,
        Err(error) => crate::Discarded::Failed { reason: piko_db::with_causes(&error) },
    };
    match &mut refusal {
        Error::ChecksumMismatch { discarded, .. }
        | Error::SignatureRejected { discarded, unsigned: false, .. } => *discarded = removal(),
        // The reason of an unusable source is English text, and the removal is said in it.
        Error::UnusableSource { reason, .. } => reason.push_str(&removal().to_string()),
        _ => {}
    }
    refusal
}

/// The error for a package that a check refused. Removes the file from the cache when the refusal
/// is about its contents.
///
/// `candidate` holds the refusal of its validation. `unusable` is the refusal of a package that
/// passed it, from [`prepare`].
pub(crate) fn refusal(
    source: &dyn crate::source::PackageSource,
    candidate: Candidate<'_>,
    unusable: Option<(Error, bool)>,
) -> Error {
    let Some((location, validation)) = candidate.into_parts() else { return self::not_located() };
    let (refusal, remove) = match (validation, unusable) {
        (Err(refusal), _) => {
            let remove = matches!(
                refusal,
                Error::ChecksumMismatch { .. } | Error::SignatureRejected { unsigned: false, .. }
            );
            (refusal, remove)
        }
        (Ok(_), Some(unusable)) => unusable,
        (Ok(_), None) => return self::not_located(),
    };
    if remove { self::discard(source, &location, refusal) } else { refusal }
}

/// The error for a package that no check could reach. A check that refuses a package leaves its
/// refusal behind, so this is never met unless the checks and their reader disagree.
fn not_located() -> Error {
    Error::UnusableSource {
        path: PathBuf::new(),
        reason: "verification did not locate this package".to_owned(),
    }
}

/// The database entry a package will become, from its `.PKGINFO`.
///
/// Asked during [`Transaction::verify`], for the same reason the `.PKGINFO` is parsed there. A
/// name and version that do not form an entry mean the package cannot be recorded. That has to
/// be known before anything is written.
fn entry_name(package: &Path, info: &PkgInfo) -> Result<EntryName> {
    let (name, version) = crate::pkginfo::name_and_version(info);
    EntryName::new(name, version).map_err(|error| Error::UnusableSource {
        path: package.to_path_buf(),
        reason: format!(
            "its name and version do not form an entry: {}",
            piko_db::with_causes(&error)
        ),
    })
}

/// How many threads check signatures and read archives at `verify`.
///
/// For 100 packages (734 MB) on 4 cores and 8 threads, reading the archives takes 5.0 s on one
/// thread, 1.6 s on four and 1.3 s on eight. Past four, a thread gains little, and each one holds a
/// zstd window and runs its own `gpg`.
const VERIFY_THREADS: usize = 4;

/// [`VERIFY_THREADS`], or fewer on a machine with fewer threads.
pub(crate) fn verify_threads() -> usize {
    std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get).min(VERIFY_THREADS)
}

/// Reads one validated package, and checks it against the plan and the entry format.
///
/// This is all of `verify`'s work that concerns one package alone, so it can run on any thread.
/// It reads the archive, compares its `.PKGINFO` with the plan, checks that its entry can be
/// recorded, and reads the installed version it replaces.
///
/// # Errors
///
/// The error, with `true` when the package file must be removed from the cache: the archive is
/// not the one the plan showed. The caller removes it, because only the caller holds the
/// source.
fn prepare(
    local: &LocalDatabase,
    expectations: &HashMap<String, Expected>,
    limits: PackageLimits,
    package: &PackageFileName,
    location: &crate::source::Location,
    validation: Validation,
) -> Preparation {
    let plain = |error| (Box::new(error), false);
    let path = location.path().to_path_buf();
    let expected = expectations.get(&package.to_string());
    // Bounded by the size the plan declares, so an archive that inflates past it is refused
    // near that size, on this read and on the extraction's.
    let limits =
        expected.map_or(limits, |expected| limits.with_declared_size(expected.installed_size()));
    let conflict::LoadedPackage { target, info, footprint, links, .. } =
        conflict::load_package(&path, &limits).map_err(plain)?;
    self::matches_plan(package, expected, &path, &info)
        .map_err(|refusal| (Box::new(refusal), true))?;
    let entry = self::entry_name(&path, &info).map_err(plain)?;
    // Before anything is extracted: a value the entry format cannot hold refuses the package
    // here, rather than after its files are already in the root.
    crate::record::check(&info, target.files.iter(), target.backups.iter().map(String::as_str))
        .map_err(|error| {
            plain(Error::UnusableSource {
                path: path.clone(),
                reason: format!("its entry cannot be recorded: {error}"),
            })
        })?;

    let replaces = superseded(local.get_str(&target.name)).map_err(plain)?;

    let prepared = Prepared {
        path,
        name: target.name.clone(),
        version: target.version.clone(),
        entry,
        info,
        validation,
        limits,
        script: target.install_script.clone(),
        files: target.files.clone(),
        backups: target.backups.clone(),
        replaces,
        footprint,
        links,
    };
    Ok((prepared, target))
}

/// A file list as a hook trigger compares it: plain strings, directories keeping their `/`.
fn spell(files: &[PathBuf]) -> Vec<String> {
    files.iter().map(|path| path.to_string_lossy().into_owned()).collect()
}

/// What an install has to take apart first, gathered while the old entry is still readable.
///
/// `None` when nothing of this name is installed. That is the ordinary fresh install.
///
/// # Errors
///
/// [`Error::UnreadableEntry`] if the installed entry exists but its `%FILES%` or `%BACKUP%`
/// cannot be read. An empty list is not an acceptable default here. The install is about to
/// delete that entry. An empty list would then leave every file it owned on disk, with nothing
/// recording who put them there. Raising it at `verify` also keeps the promise `Verified` makes:
/// the commit does not fail for something that could have been read up front.
fn superseded(installed: Option<&LocalPackage>) -> Result<Option<Superseded>> {
    let Some(package) = installed else { return Ok(None) };
    self::installed_state(package.entry(), package).map(Some)
}

/// One installed entry's `%FILES%`, `%BACKUP%`, architecture and install reason, read while it is still on disk.
///
/// Shared by the two things that take an installed entry apart, rather than written twice.
/// Those two are an upgrade's fake removal and a real removal. This way the rule that neither
/// list may be defaulted cannot be applied in one place and skipped in the other.
/// `remove_files` is one function with two callers for the same reason.
///
/// # Errors
///
/// [`Error::UnreadableEntry`] if either list cannot be read.
fn installed_state(entry: &EntryName, package: &LocalPackage) -> Result<Superseded> {
    let files = package
        .file_list()
        .map_err(|error| Error::UnreadableEntry {
            entry: entry.as_str().to_owned(),
            reason: format!("its file list is unreadable: {}", piko_db::with_causes(&error)),
        })?
        .map(PathBuf::from)
        .collect();
    let backups = package
        .backups()
        .map_err(|error| Error::UnreadableEntry {
            entry: entry.as_str().to_owned(),
            reason: format!("its backup list is unreadable: {}", piko_db::with_causes(&error)),
        })?
        .iter()
        // A `(null)` entry has no hash to compare against: it names a file the package does
        // not ship. So it gives neither a `.pacsave` nor a `.pacnew` decision a baseline.
        .filter_map(|backup| {
            Some((backup.path.inner().to_path_buf(), backup.md5.as_ref()?.to_string()))
        })
        .collect();

    let former = package.desc().ok().map(|desc| Former {
        entry: entry.clone(),
        architecture: desc.architecture().clone(),
        reason: desc.install_reason(),
    });

    Ok(Superseded {
        entry: entry.clone(),
        former,
        files,
        backups,
        shared_directories: BTreeSet::new(),
    })
}

/// Records, for each installed entry a step takes apart, the directories it lists that another
/// installed package also lists.
///
/// This is the last check `unlink_file` makes before an `rmdir` (`remove.c:495-513`). A directory
/// another package owns stays, even when it is empty now: it is that package's directory too, with
/// the mode and owner that package gave it. libalpm walks the whole local database per directory.
/// This reads every file list once, for the whole transaction, and only when some step takes an
/// entry apart, so no step opens a database.
///
/// A package this transaction installs is counted as an owner, from the file list of its archive.
/// libalpm finds such a package in its database when a later step asks, because it records each
/// package as it goes. The answer here does not depend on the step order: a directory kept for a
/// package that a later step installs is the one that step would create.
///
/// A package this transaction removes is not counted as an owner. libalpm takes a removed package
/// out of its database as it goes, so the last of several owners being removed sees the directory
/// unowned. The entry itself is not counted either, removed or upgraded.
///
/// A file list that cannot be read owns nothing, as in the conflict check's index.
///
/// Two filters keep the cost to the directories that the steps can remove. Neither one changes an
/// answer:
///
/// - A directory that the replacement ships is not looked up. `decide_removal` tests
///   `replacement_ships_it` before `directory_has_other_owner`, so the step never asks about it. An
///   upgrade of 100 packages leaves 23 of 4413 directories to look up.
/// - A package is parsed only if [`LocalPackage::files_may_list`] finds one of those directories in
///   its text. The parse of every installed package takes about 0.7 s for 1245 packages. The text
///   search only rules out a package, and the parse still decides which directories a package owns.
fn mark_shared_directories(
    local: &LocalDatabase,
    incoming: &[conflict::Target],
    entries: &mut [(&mut Superseded, Option<Replacement<'_>>)],
    removed: &BTreeSet<&str>,
) {
    let mut wanted: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, (entry, replacement)) in entries.iter().enumerate() {
        for path in &entry.files {
            let spelled = path.to_string_lossy();
            if spelled.ends_with('/') && !replacement.is_some_and(|new| new.ships(&spelled)) {
                wanted.entry(spelled.into_owned()).or_default().push(index);
            }
        }
    }
    if wanted.is_empty() {
        return;
    }
    let names: Vec<String> =
        entries.iter().map(|(entry, _)| entry.entry.name().to_string()).collect();

    let mut shared: Vec<(usize, PathBuf)> = Vec::new();
    for package in local.iter() {
        let owner = package.name().to_string();
        if removed.contains(owner.as_str()) {
            continue;
        }
        if !package.files_may_list(|line| wanted.contains_key(line)) {
            continue;
        }
        let Ok(files) = package.file_list() else { continue };
        for spelled in files {
            let Some(indices) = wanted.get(spelled) else { continue };
            for &index in indices {
                if names.get(index).is_some_and(|name| *name != owner) {
                    let directory = spelled.strip_suffix('/').unwrap_or(spelled);
                    shared.push((index, PathBuf::from(directory)));
                }
            }
        }
    }
    // A package this transaction installs owns its directories too, under another name than
    // the entry. The local database read above does not hold it yet.
    for target in incoming {
        for (spelled, indices) in &wanted {
            if !target.files.contains(spelled) {
                continue;
            }
            for &index in indices {
                if names.get(index).is_some_and(|name| *name != target.name) {
                    let directory = spelled.strip_suffix('/').unwrap_or(spelled);
                    shared.push((index, PathBuf::from(directory)));
                }
            }
        }
    }
    for (index, directory) in shared {
        if let Some((entry, _)) = entries.get_mut(index) {
            entry.shared_directories.insert(directory);
        }
    }
}

/// Everything a removal step needs, read while the entry is still installed.
///
/// The mirror of [`Prepared`]. It exists to stop the local database being re-opened once per
/// removal step. The step only ever wants one entry. Opening a database to reach it means a
/// `readdir` of every installed package, ~1200 of them on this machine. That `readdir`
/// repeats for every package a `-Rcs` removes.
///
/// **Reading `%BACKUP%` here rather than in the step buys the `readdir`, and nothing about
/// safety.** It looks like it closes a hole in what `Verified` promises. A step reads its
/// entry after `pre_remove` has already run. It closes nothing. `%FILES%` and `%BACKUP%` are one
/// `files` file behind a single `Lazy<DbFiles>` in `LocalPackage`. Forcing the file list, which
/// `verify` does, forces the backup list with it. So `backups()` cannot fail where
/// `file_list()` succeeded. See
/// `a_malformed_backup_hash_makes_the_whole_entry_unreadable_at_verify`, which pins that.
#[derive(Clone, Debug)]
struct Doomed {
    /// Its `%FILES%` and `%BACKUP%`, read exactly as an upgrade reads the version it replaces.
    installed: Superseded,
    /// Its `install` scriptlet, if it ships one and scriptlets are turned on.
    ///
    /// `post_remove` runs after the entry has been deleted, so the bytes have to be held
    /// somewhere regardless. They are held from `verify` rather than from the top of the step.
    /// That removes the last reason for that step to open a database.
    script: Option<Vec<u8>>,
}

/// Reads what [`remove_step`] will need from an entry that is still on disk.
///
/// # Errors
///
/// [`Error::UnreadableEntry`] if `%FILES%` or `%BACKUP%` cannot be read, as for [`superseded`].
fn doomed(entry: &EntryName, package: &LocalPackage, want_script: bool) -> Result<Doomed> {
    Ok(Doomed {
        installed: self::installed_state(entry, package)?,
        // Only when something will run it. A missing or unreadable scriptlet is not an error
        // either way — see [`read_entry_scriptlet`].
        script: want_script.then(|| read_entry_scriptlet(package.path())).flatten(),
    })
}

impl<'lock> Transaction<Verified<'lock>> {
    /// What the disk-space estimate could not measure.
    ///
    /// Empty when `CheckSpace` is off, and empty on a system where every path mapped to a
    /// readable filesystem. A problem here means part of the estimate is missing. It does not
    /// mean the transaction was refused: a refusal is [`Error::DiskSpace`], raised by
    /// [`Transaction::verify`] in place of a return value.
    #[must_use]
    pub fn space_problems(&self) -> &[crate::space::Problem] {
        &self.state.space_problems
    }

    /// The packages the transaction leaves without a library they need, as warnings: one that
    /// refuses the transaction is [`Error::BrokenLinks`]. See [`crate::links`].
    #[must_use]
    pub fn link_problems(&self) -> &[crate::links::Problem] {
        &self.state.link_problems
    }

    /// The files the transaction destroys with no copy kept, and why.
    ///
    /// An undo cannot bring them back. See [`crate::stash`].
    #[must_use]
    pub fn stash_problems(&self) -> &[crate::stash::Problem] {
        &self.state.stash.problems
    }

    /// What each package's `.PKGINFO` holds that the install reads past, by `pkgname`.
    ///
    /// A package with no problem is not listed. A problem here never refuses the package:
    /// an invalid shown key is recorded as written, and an unknown key is not recorded.
    /// libalpm warns about each unknown key as it loads a package.
    #[must_use]
    pub fn package_problems(&self) -> Vec<(&str, Vec<crate::pkginfo::Problem>)> {
        self.state
            .packages
            .iter()
            .map(|package| (package.name.as_str(), package.info.problems()))
            .filter(|(_, problems)| !problems.is_empty())
            .collect()
    }

    /// [`Error::Cancelled`] when [`Transaction::cancel`]'s flag is raised, and `None` otherwise.
    ///
    /// Nothing is applied before the commit, so `completed` is always zero here.
    pub(crate) fn cancelled(&self) -> Option<Error> {
        self.cancel
            .as_ref()
            .is_some_and(piko_net::Cancel::is_requested)
            .then(|| Error::Cancelled { completed: 0, total: self.state.steps.len() })
    }

    /// Writes the journal under the lock `verify` was given, reaching the point of no return.
    ///
    /// The transaction's records are opened here too, beside the journal and for the same
    /// reason. An unwritable `LogFile` is worth reporting while nothing has changed yet.
    /// Unlike the journal, a record that cannot be opened does not stop the transaction. See
    /// [`crate::history`].
    ///
    /// The root and the exec helper are opened first, before the journal. A failure there is a
    /// refusal with nothing changed, and must not leave a journal that reads as an interrupted
    /// transaction. The exec helper is needed only when scriptlets or hooks can run.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if the root or the exec helper cannot be opened,
    /// [`Error::UnfinishedTransaction`] if a journal appeared since `verify` checked, and
    /// [`Error::Io`] if the journal cannot be written.
    pub fn stage(self) -> Result<Transaction<Staged<'lock>>> {
        let root = RootDir::open(&self.root_path)?;
        let runner = if self.scriptlets || !self.hook_dirs.is_empty() {
            Some(Runner::new(&self.root_path)?)
        } else {
            None
        };
        let intents: Vec<Intent> = self.state.steps.iter().map(Step::intent).collect();
        let journal =
            Journal::begin(&self.dbpath, &self.root_path, &intents, self.undoes.as_deref())?;
        let recorder =
            Recorder::open(&self.recording, &self.root_path, &self.dbpath, crate::history::now())
                .undoing(self.undoes.clone());

        Ok(self.map_state(|verified| Staged {
            steps: verified.steps,
            packages: verified.packages,
            removals: verified.removals,
            skip_remove: verified.skip_remove,
            summary: verified.summary,
            stash: verified.stash,
            link_update: verified.link_update,
            kept: verified.kept,
            root,
            runner,
            journal,
            recorder: Some(recorder),
            lock: verified.lock,
        }))
    }
}

impl Transaction<Staged<'_>> {
    /// Abandons the transaction, removing the journal.
    ///
    /// Valid only because nothing has been mutated yet — which is exactly what the `Staged`
    /// state means.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if the journal cannot be removed.
    pub fn abandon(self) -> Result<()> {
        // Nothing was applied, so nothing is recorded — not even a `transaction failed` line.
        // A refused transaction must not look like one that ran, in the log any more than in
        // the journal.
        drop(self.state.recorder.map(Recorder::abandon));
        self.state.journal.finish()
    }

    /// Applies every step, in order.
    ///
    /// # Errors
    ///
    /// Whatever the underlying step fails with. **The journal is deliberately left behind on
    /// failure.** A partly applied transaction is exactly the state it exists to record.
    /// Removing it would erase the only evidence.
    pub fn commit(self) -> Result<Report> {
        self.commit_with_progress(&mut |_| {})
    }

    /// As [`Transaction::commit`], reporting progress through `progress` as it happens.
    ///
    /// # Errors
    ///
    /// As [`Transaction::commit`].
    pub fn commit_with_progress(self, progress: &mut dyn FnMut(Event<'_>)) -> Result<Report> {
        let mut report = Report::default();
        self.commit_into(&mut report, progress)?;
        Ok(report)
    }

    /// As [`Transaction::commit_with_progress`], with the report filled in as the steps run.
    ///
    /// So a caller still has it after an error: the steps that ran can have left a `.pacnew`, a
    /// failed scriptlet or a record that could not be written, and nothing else says so.
    pub(crate) fn commit_into(
        mut self,
        report: &mut Report,
        progress: &mut dyn FnMut(Event<'_>),
    ) -> Result<()> {
        // Taken out of the state, so that one place writes the ending, however `apply` returns.
        let mut recorder = self.state.recorder.take();
        let id = recorder.as_ref().map(|recorder| recorder.id().to_owned()).unwrap_or_default();
        if let Some(recorder) = recorder.as_mut() {
            recorder.started();
        }

        let result = {
            // Every event reaches the records and the caller alike. The event stream is what
            // keeps the records behind the journal. `StepFinished` is emitted only once
            // `journal.completed` has returned, so nothing can be recorded that the journal
            // does not already know.
            let mut observed = |event: Event<'_>| {
                if let Some(recorder) = recorder.as_mut() {
                    recorder.observe(&event);
                }
                progress(event);
            };
            self.apply(&id, report, &mut observed)
        };

        if let Some(recorder) = recorder {
            let outcome = match &result {
                Ok(()) => HistoryOutcome::Completed,
                // A cancellation is not a failure. The steps it counts did run, and the user
                // asked for the stop. `piko history` renders the two differently.
                Err(Error::Cancelled { .. }) => HistoryOutcome::Cancelled,
                Err(Error::JournalNotRemoved { error, .. })
                    if matches!(**error, Error::Cancelled { .. }) =>
                {
                    HistoryOutcome::Cancelled
                }
                Err(error) => HistoryOutcome::Failed { reason: piko_db::with_causes(error) },
            };
            report.history_problems =
                recorder.finish(outcome, &report.destroyed, crate::history::now());
        }
        result
    }

    /// Applies every step, reporting through `progress` and into `report`.
    ///
    /// Split out of [`Transaction::commit_into`] so that its every `?` still passes
    /// through one place that writes the transaction's ending.
    ///
    /// `id` is the transaction's, which names its archive in the stash.
    fn apply(
        self,
        id: &str,
        report: &mut Report,
        progress: &mut dyn FnMut(Event<'_>),
    ) -> Result<()> {
        let Staged {
            steps,
            packages,
            removals,
            skip_remove,
            summary,
            stash,
            link_update,
            kept,
            root,
            runner,
            ..
        } = self.state;
        let (journal, lock) = (self.state.journal, self.state.lock);
        let runner = runner.as_ref();
        let mut commit = Commit::new(journal, steps.len(), report, progress);

        // Runs before anything changes. A `PreTransaction` hook with `AbortOnFail` that fails
        // stops the transaction here, with the system still untouched. That is the whole reason
        // the flag is `PreTransaction`-only. A hook that cannot be run at all stops it the same
        // way.
        let refusal = match self::run_hooks(
            runner,
            &self.dbpath,
            &self.hook_dirs,
            When::PreTransaction,
            &summary,
            commit.report,
            commit.progress,
        ) {
            Ok(aborted) => aborted,
            Err(error) => Some(error),
        };
        if let Some(error) = refusal {
            return Err(commit.refused(error));
        }

        let scriptlet_runner = if self.scriptlets { runner } else { None };
        // Filled before the first step, once the record of the files is on disk.
        let recorded_modules = std::cell::OnceCell::new();
        let mut incoming = packages.iter().enumerate();
        let mut outgoing = removals.iter();
        for (index, step) in steps.iter().enumerate() {
            // Read before the step starts, so a raised flag never splits one. The steps before
            // it are recorded first, each with its journal line fsynced. The journal left
            // behind therefore names exactly what was applied. The remaining steps stay
            // unattempted.
            //
            // `PostTransaction` hooks are skipped by the early return. `alpm-hooks(5)`
            // requires that: they do not run when a transaction does not complete.
            //
            // A stop before the first step applied nothing, so the journal goes, as for a
            // refusal. Kept, it would refuse the next transaction and ask for a reinstall of
            // every target. The flag is often raised during a slow `PreTransaction` hook.
            if self.cancel.as_ref().is_some_and(piko_net::Cancel::is_requested) {
                return Err(commit.stop(index));
            }
            // Here and not earlier: a hook can refuse the transaction until now.
            if index == 0 && !stash.destroyed.is_empty() {
                let report = &mut *commit.report;
                report.stashed = stash.write(&root, &self.dbpath, id, &mut report.stash_problems);
                report.destroyed = stash.destroyed.iter().cloned().collect();
            }
            if index == 0
                && let Some(kept) = &kept
            {
                match kept.write(&self.root_path) {
                    Ok(()) => {
                        commit.report.modules_kept = Some(kept.release.clone());
                        let _ = recorded_modules.set(kept);
                    }
                    Err(problem) => commit.report.modules_problem = Some(problem),
                }
            }
            match step {
                Step::Install { reason, .. } => {
                    let Some((position, package)) = incoming.next() else {
                        return Err(self::not_located());
                    };
                    if commit.group_is_over() {
                        commit.start_group(index, {
                            let scriptlets = scriptlet_runner.is_some();
                            group_end(
                                &steps,
                                &packages,
                                &summary.added,
                                index,
                                position,
                                scriptlets,
                            )
                        })?;
                    }
                    let install = InstallStep {
                        root: &root,
                        dbpath: &self.dbpath,
                        lock,
                        package,
                        reason: *reason,
                        ownership: self.ownership,
                        skip_remove: &skip_remove,
                        kept: recorded_modules.get().copied(),
                        patterns: &self.patterns,
                        replace_in_place: summary
                            .added
                            .get(position)
                            .is_some_and(crate::restart::needed_to_start),
                        runner: scriptlet_runner,
                    };
                    commit.install(index, step, install)?;
                }
                Step::Remove { entry, no_save } => {
                    let Some(doomed) = outgoing.next() else {
                        return Err(Error::UnusableSource {
                            path: PathBuf::from(entry.as_str()),
                            reason: "verification did not read this entry".to_owned(),
                        });
                    };
                    let removal = RemoveStep {
                        root: &root,
                        dbpath: &self.dbpath,
                        lock,
                        entry,
                        doomed,
                        no_save: *no_save,
                        skip_remove: &skip_remove,
                        kept: recorded_modules.get().copied(),
                        patterns: &self.patterns,
                        runner: scriptlet_runner,
                    };
                    commit.remove(index, step, &removal)?;
                }
            }
        }

        // Before the hooks, which can read a file that comes back.
        if let Some(undone) = &self.undoes {
            let report = &mut *commit.report;
            let written = report
                .installed
                .iter()
                .flat_map(|(_, extraction)| &extraction.outcomes)
                .filter(|(_, outcome)| *outcome == crate::install::Outcome::Written)
                .map(|(path, _)| path.as_path())
                .collect();
            let problems =
                crate::stash::restore(&root, &self.dbpath, undone, &written, self.ownership);
            report.stash_problems.extend(problems);
        }

        // `alpm-hooks(5)` says: "PostTransaction hooks will not run if the transaction
        // fails to complete for any reason." So this runs after the loop. The `?`s above skip
        // it entirely.
        // `AbortOnFail` is meaningless here and is ignored, as in libalpm.
        //
        // Every step is applied, so a phase that cannot run is reported, never returned.
        // Returned, it would keep the journal and record a failure for a transaction that
        // completed. `trans.c:238` ignores `_alpm_hook_run`'s result here too.
        if let Err(error) = self::run_hooks(
            runner,
            &self.dbpath,
            &self.hook_dirs,
            When::PostTransaction,
            &summary,
            commit.report,
            commit.progress,
        ) {
            commit.report.hook_problems.push(hook::Problem::PostTransactionNotRun {
                reason: piko_db::with_causes(&error),
            });
        }

        commit.report.restart_advised =
            crate::restart::advised(&summary.added, self.running.as_deref());
        commit.journal.finish()?;
        // Once every entry is in place, because the index holds the change time of each one.
        link_update.write(&self.dbpath);
        // The transaction is complete. A read of `/proc` can wait for a process that is stuck, so
        // it must not keep the journal open.
        if self.running.is_some() {
            commit.report.stale = crate::services::left_by(&summary, &self.root_path);
        }
        Ok(())
    }
}

/// Runs the hooks for one phase, appending each to `report`.
///
/// Returns the refusal a hook raises when it demands the transaction be abandoned, if one does. The
/// error is built here, where the [`hook::Run`] carrying the cause is still in hand.
///
/// # The hook files are read here, not once up front
///
/// `_alpm_hook_run` does its own `opendir`/`readdir` of every `HookDir` (`hook.c:536`), before the
/// transaction and after it (`trans.c:202` and `trans.c:238`). So the two phases can see different
/// sets.
///
/// Arch ships a hook in the same package as the program it runs. A removal deletes both, and the
/// `PostTransaction` pass never finds the hook. A set collected once before the transaction would
/// run a hook whose command was just deleted. `Depends` does not protect it: 8 of 46 installed
/// hooks declare one.
fn run_hooks(
    runner: Option<&Runner>,
    dbpath: &Path,
    hook_dirs: &[PathBuf],
    when: When,
    summary: &hook::Summary,
    report: &mut Report,
    progress: &mut dyn FnMut(Event<'_>),
) -> Result<Option<Error>> {
    // `stage` builds the runner whenever a hook directory is configured, so `None` means
    // there is none.
    let Some(runner) = runner.filter(|_| !hook_dirs.is_empty()) else {
        return Ok(None);
    };

    let (hooks, problems) = Hooks::collect(hook_dirs);
    // A file that cannot be read can hold a hook that must run first, or one that sets
    // `AbortOnFail`. Before the transaction, that refuses it, as `hook.c:625` does. After it,
    // every step is applied, and the problem is reported.
    let (unusable, others): (Vec<_>, Vec<_>) = problems
        .into_iter()
        .partition(|problem| when == When::PreTransaction && problem.leaves_a_hook_unread());
    report.hook_problems.extend(others);
    if !unusable.is_empty() {
        let problems = unusable.iter().map(ToString::to_string).collect();
        return Ok(Some(Error::HooksUnusable { problems }));
    }

    let triggered = hooks.triggered(when, summary);
    if triggered.is_empty() {
        return Ok(None);
    }

    // Re-opened per phase rather than held. A `PostTransaction` hook's `Depends` must be
    // judged against the database as the transaction left it. That is exactly what
    // `_alpm_hook_run_hook` reads (`hook.c:505`) at the moment it runs.
    let local = LocalDatabase::open(dbpath.join("local"))
        .map_err(|error| Error::local_db(dbpath.join("local"), error))?;

    let total = triggered.len();
    progress(Event::HooksStarted { total });
    for (index, (hook, targets)) in triggered.into_iter().enumerate() {
        progress(Event::HookStarted {
            index,
            total,
            name: &hook.name,
            description: hook.description.as_deref(),
        });
        let run = match hook::run(runner, &local, hook, &targets, &mut |line| {
            progress(Event::HookOutputLine { index, total, line });
        }) {
            Ok(run) => run,
            // Every step is applied, and the next hooks do not depend on this one: one of them can
            // be what makes the system start.
            Err(error) if when == When::PostTransaction => {
                report.hook_problems.push(hook::Problem::NotRun {
                    hook: hook.name.clone(),
                    reason: piko_db::with_causes(&error),
                });
                continue;
            }
            Err(error) => return Err(error),
        };
        let fatal = run.fatal.then(|| Error::HookAborted {
            hook: run.name.clone(),
            reason: run.failure_reason(),
            output: run.outcome.as_ref().map_or_else(Vec::new, |outcome| outcome.output.clone()),
        });
        progress(Event::HookFinished { index, total, run: &run });
        report.hooks.push(run);
        if let Some(error) = fatal {
            return Ok(Some(error));
        }
    }
    Ok(None)
}

/// The `install` file inside a database entry, if it has one.
///
/// A missing scriptlet is the common case and not an error — `_alpm_runscriptlet` returns
/// success for a path it cannot read (`trans.c:346`). An unreadable one is treated the same
/// way. A removal must not be blocked by a file it is about to delete anyway.
///
/// Read as bytes, as the install read it out of the archive: a scriptlet that ran at install is
/// one its `pre_remove` runs from too, whatever its encoding.
fn read_entry_scriptlet(entry_path: &Path) -> Option<Vec<u8>> {
    piko_db::fs_util::read_capped_in(
        entry_path,
        "install",
        piko_db::Limit::Desc,
        MAX_SCRIPTLET_BYTES,
    )
    .ok()
}

#[cfg(test)]
#[expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "a failing assertion in a test should abort it loudly"
)]
#[expect(
    clippy::single_range_in_vec_init,
    reason = "a journal's groups are a list of step ranges, and one group is a list of one range"
)]
pub(crate) mod tests;
