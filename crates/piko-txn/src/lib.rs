//! The commit engine. It turns a planned transaction into a changed system.
//!
//! This is the only crate in the workspace that can modify a machine. Every other one reads,
//! decides, or writes where its caller pointed it. A [`Transaction`] is handed a root and a
//! `dbpath` and applies a whole [`solve::Plan`](piko_db::solve::Plan)'s worth of work to them:
//! extraction, file-conflict detection, `.pacnew`/`.pacsave` resolution, scriptlets, hooks, the
//! local-database write, and the two history records.
//!
//! # The order is the safety property
//!
//! `transaction` is a typestate. Each step consumes the previous value, so the sequence is
//! not something a caller can get wrong at run time:
//!
//! ```text
//! Transaction<Planned> --verify--> Transaction<Verified> --stage--> Transaction<Staged> --commit--> Report
//! ```
//!
//! Every state is a point where something is guaranteed, and the guarantees are what make the
//! ordering worth enforcing:
//!
//! - **`Planned`** — the steps are known. Nothing has been read or written.
//! - **`Verified`** — the `db.lck` lock is held, and was before the first check. Every package
//!   is located *and read*, every `.PKGINFO` parses, every entry to be removed exists, and no
//!   step would write a file another package owns. All of this happens before anything is
//!   written, never part-way through a commit.
//! - **`Staged`** — the journal is on disk and fsynced. This is the last state in which
//!   dropping the transaction leaves the system untouched.
//! - committing consumes `Staged` and mutates.
//!
//! [`session::execute`] drives that sequence for a frontend. It takes `db.lck` and releases it,
//! reads the cancel flag once more before the journal is written, and says what a failed commit
//! left on disk.
//!
//! libalpm enforces the same sequence with a runtime `ASSERT` on `trans->state`, returning
//! `ALPM_ERR_TRANS_NOT_INITIALIZED` when a caller gets it wrong (`trans.c`). Here it does not
//! compile.
//!
//! # Design
//!
//! - **A pure decision, separately from the write that applies it.** `extract::decision`,
//!   `conflict::decision` and `hook::trigger` are functions over values. That is what makes
//!   libalpm's per-entry rules reviewable and testable without a root to write into.
//! - **Nothing verifies twice, and nothing verifies in two places.** Signature checking lives
//!   in [`Transaction::verify`], reached through a [`PackageSource`] — a package named on the
//!   command line takes exactly the route a downloaded one does. libalpm instead validates in
//!   `alpm_pkg_load` and then skips `check_validity` four times over.
//! - **A path is resolved inside the root, never against the host.** [`rootfs`] opens each
//!   component with `openat`, so a symlink planted in the root cannot redirect a write outside
//!   it. `UnsafePath` is what a refusal looks like.
//! - **Destructive behavior is opt-in.** Scriptlets, hooks and history recording are all off in
//!   [`Transaction::new`], because running vendor shell code with piko's privileges is the
//!   CLI's decision to make, not a library default.
//! - **An interruption is detectable.** [`journal`] records intent before each step and
//!   completion after it. It does not make the step reversible — see the crate's known gaps.
//! - **Diagnostics are returned, never logged**, as everywhere else in the workspace. A failed
//!   scriptlet, an unreadable hook file and a `pacman.log` that cannot be written all come back
//!   on [`Report`] rather than failing the transaction or printing anything.
//!
//! # Nothing here writes to a real system in tests
//!
//! Every test writes into a `tempfile::TempDir`. The real cache and the real database stay
//! read-only inputs.
//!
//! # Stability
//!
//! Each public item has one path. A domain module holds its items, and its submodules are
//! private. [`history::store`] and [`history::pacman_log`] stay public, because their items
//! share names with the items of [`history`]. [`history::sync`] stays public because it is one
//! file, `<dbpath>/piko-sync`, and its `read` and `path` share names with those of
//! [`history::store`].
//!
//! An item hidden from this documentation is there for this workspace's tests. It is one step
//! of a pipeline that a public function already runs, and it is not part of the stable
//! interface.
//!
//! Three rules say which types a later release can extend without a breaking change:
//!
//! - **A result, a report, a diagnostic or a failure is `#[non_exhaustive]`.** A later release
//!   can add a variant or a field. Match it with a wildcard arm.
//! - **A decision, and a closed set, are exhaustive.** A new variant changes what every caller
//!   must do, so it must break the build of each caller. Examples: [`Step`], [`Verification`],
//!   [`merge::Verdict`].
//! - **An input struct is exhaustive, with public fields.** It has a `Default` when a default
//!   value means something, as for options and limits. Change one field with the struct
//!   update syntax, as in
//!   `PackageLimits { inflated_bytes: 1 << 30, ..PackageLimits::default() }`. An added field
//!   keeps that expression valid.
//!
//! A value a frontend also builds, to test what it prints, stays exhaustive:
//! [`history::Record`], [`journal::Recovery`], [`exec::Outcome`], [`hook::Run`].
//!
//! # Example
//!
//! Installing one package file that already sits in a cache directory. The database lock comes
//! first; `verify` reads the package and checks it against the rest of the system under it;
//! `stage` writes the journal; only `commit` writes to the root. The signature is checked
//! against pacman's keyring, and a caller that checks nothing must say
//! [`Verification::Disabled`]. A transaction a solver planned is built with
//! [`Transaction::from_plan`] instead, from a [`TransactionPlan`], so each package is also
//! compared with what the plan says it is.
//!
//! ```rust,no_run
//! use std::path::{Path, PathBuf};
//!
//! use piko_txn::{CacheDirSource, Step, Transaction, Verification};
//! use piko_db_write::DbLock;
//! use alpm_types::{PackageFileName, PackageInstallReason};
//!
//! let root = Path::new("/");
//! let dbpath = Path::new("/var/lib/pacman");
//!
//! let steps = vec![Step::Install {
//!     package: "tree-2.2.1-1-x86_64.pkg.tar.zst".parse::<PackageFileName>()?,
//!     reason: PackageInstallReason::Explicit,
//! }];
//!
//! let source = CacheDirSource::new([PathBuf::from("/var/cache/pacman/pkg")])?;
//! let verification = Verification::Enabled {
//!     keyring: piko_sig::Keyring::open(Path::new("/etc/pacman.d/gnupg"))?,
//!     policy: piko_sig::Policy::for_package(piko_db::config::SigLevel::PACKAGE),
//! };
//!
//! // Every check reads the local database, so it runs under `db.lck`.
//! let lock = DbLock::acquire(dbpath)?;
//!
//! // Reads every package and runs file-conflict detection. Nothing is written yet.
//! let verified = Transaction::new(root, dbpath, steps, verification).verify(&lock, &source)?;
//!
//! // Fsyncs the journal. Dropping here still changes nothing.
//! let report = verified.stage()?.commit()?;
//!
//! for (package, extraction) in &report.installed {
//!     println!("{package}: {} files", extraction.owned.len());
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod ahead;
pub mod conflict;
mod error;
mod error_message;
pub mod exec;
pub mod extract;
pub mod file_target;
pub mod hash;
pub mod history;
pub mod hook;
pub mod install;
pub mod journal;
pub mod merge;
pub mod owner;
mod parallel;
pub mod pkginfo;
mod plan;
pub mod progress;
pub mod record;
mod remove;
mod restart;
pub mod rootfs;
pub mod scriptlet;
pub mod session;
mod source;
pub mod space;
mod target;
mod transaction;

pub use error::{Error, Result};

pub use error::{Discarded, IoAction, MemberType, Obstacle, PackageLimit, SignatureRefusal};
pub use plan::DownloadOnlyOutcome;
pub use plan::{
    PackageOrigins, ReasonPolicy, TransactionPlan, check_architecture, check_compression,
    download_only,
};
pub use source::RejectionReason;
pub use source::{
    CacheDirSource, DownloadDir, DownloadingSource, PackageSource, Skipped, select_download_dir,
};
pub use source::{DownloadTarget, Location, PlanSource, RejectedCacheDir, SkipReason};
pub use target::{TargetKind, classify};
pub use transaction::{BackupProblem, ScriptletRun};
#[doc(hidden)]
pub use transaction::{Expected, Published, validate_package};
pub use transaction::{Patterns, Report, Staged, Step, Transaction, Validation, Verification};
pub use transaction::{Planned, Verified};
