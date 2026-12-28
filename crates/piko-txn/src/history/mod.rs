//! A durable record of what transactions did.
//!
//! The [journal](crate::journal) is deliberately short-lived. It exists so an *interrupted*
//! transaction is detectable, and it is deleted the moment one finishes. Nothing else records that
//! a transaction happened at all. A package removed last month leaves no trace, and `%INSTALLDATE%`
//! answers only "when was what is here now put here".
//!
//! This module writes two records, because they answer different questions.
//!
//! # `pacman.log`, the shared record
//!
//! Without it, a system driven by both tools has a hole in `/var/log/pacman.log` exactly where piko
//! acts. `PacmanLog` reproduces `_alpm_log_leader`'s format (`log.c`), so one file holds both
//! tools' lines and existing readers keep working.
//!
//! piko's lines are spelled `[PIKO]` where libalpm spells `[ALPM]`, so the file always says which
//! tool acted. The cost is that third-party tooling that greps for `[ALPM]` does not see piko's
//! transactions.
//!
//! # `piko-history`, the detailed record
//!
//! `pacman.log`'s line format cannot carry what piko knows. That is the exact command line, the
//! transaction's outcome as a value rather than a sentence, and the `.pacnew` files left. [`store`]
//! appends one self-delimiting block per transaction to `<dbpath>/piko-history`, beside the journal
//! and the lock.
//!
//! # Neither one can fail a transaction
//!
//! Both sinks are best-effort. Problems come back as [`Problem`] values on [`crate::Report`] rather
//! than as errors.
//!
//! For `pacman.log` this diverges from libalpm, which raises `ALPM_ERR_BADPERMS`. Refusing a
//! transaction because `<root>/var/log/` does not exist would break bootstrapping a new root and
//! buy nothing. The store's block is appended *after* every step succeeded, so failing there would
//! report a completed transaction as a failed one.

mod installed_set;
mod last_refresh;
pub mod pacman_log;
pub mod store;
pub mod sync;
mod time_fmt;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use alpm_types::{Architecture, PackageInstallReason, Sha256Checksum};
use piko_db::EntryName;

pub(crate) use self::installed_set::checksum as set_checksum;
pub use self::last_refresh::{LastRefresh, last_recorded_refresh, last_refresh};
pub(crate) use self::pacman_log::CALLER;
use self::pacman_log::{PacmanLog, SCRIPTLET_CALLER, UNDOING};
pub use self::time_fmt::{LocalZone, now, parse as parse_timestamp, render as render_timestamp};
use crate::{
    RemovalProblem,
    progress::{Event, StepOutcome},
};

/// What one finished step did, in libalpm's own vocabulary.
///
/// The four install verbs are `add.c:641-655`'s, and the removal verb is `remove.c:722`'s.
/// Which one applies is decided **here and nowhere else**, so the two sinks cannot come to
/// different conclusions about the same step.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Action {
    /// Nothing of this name was installed before.
    Installed {
        /// The package name.
        name: String,
        /// The version now installed.
        version: String,
    },
    /// A lower version was installed before.
    Upgraded {
        /// The package name.
        name: String,
        /// The version that was installed before.
        from: String,
        /// The version now installed.
        to: String,
    },
    /// A higher version was installed before.
    Downgraded {
        /// The package name.
        name: String,
        /// The version that was installed before.
        from: String,
        /// The version now installed.
        to: String,
    },
    /// The same version was installed before.
    Reinstalled {
        /// The package name.
        name: String,
        /// The version, unchanged.
        version: String,
    },
    /// The package is no longer installed.
    Removed {
        /// The package name.
        name: String,
        /// The version that was removed.
        version: String,
    },
}

impl Action {
    /// The action an install step performed, from the entry written and the entry replaced.
    ///
    /// The direction is decided by [`alpm_types::FullVersion`]'s `Ord`, which implements the
    /// same epoch/`pkgver`/`pkgrel` algorithm as `alpm_pkg_vercmp` (`version.c`). Comparing
    /// the rendered strings instead would call `1.10-1` a downgrade from `1.9-1`.
    #[must_use]
    pub fn installed(entry: &EntryName, replaced: Option<&EntryName>) -> Self {
        let name = entry.name_str().to_owned();
        let to = entry.version().to_string();
        let Some(previous) = replaced else {
            return Self::Installed { name, version: to };
        };
        let from = previous.version().to_string();
        match entry.version().cmp(previous.version()) {
            std::cmp::Ordering::Greater => Self::Upgraded { name, from, to },
            std::cmp::Ordering::Less => Self::Downgraded { name, from, to },
            std::cmp::Ordering::Equal => Self::Reinstalled { name, version: to },
        }
    }

    /// The action a removal step performed.
    #[must_use]
    pub fn removed(entry: &EntryName) -> Self {
        Self::Removed { name: entry.name_str().to_owned(), version: entry.version().to_string() }
    }

    /// The verb, as both records spell it.
    #[must_use]
    pub const fn verb(&self) -> &'static str {
        match self {
            Self::Installed { .. } => "installed",
            Self::Upgraded { .. } => "upgraded",
            Self::Downgraded { .. } => "downgraded",
            Self::Reinstalled { .. } => "reinstalled",
            Self::Removed { .. } => "removed",
        }
    }

    /// The package this action is about.
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Installed { name, .. }
            | Self::Upgraded { name, .. }
            | Self::Downgraded { name, .. }
            | Self::Reinstalled { name, .. }
            | Self::Removed { name, .. } => name,
        }
    }

    /// The version the package is at after this action — the version removed, for a removal.
    #[must_use]
    pub fn version(&self) -> &str {
        match self {
            Self::Installed { version, .. }
            | Self::Reinstalled { version, .. }
            | Self::Removed { version, .. } => version,
            Self::Upgraded { to, .. } | Self::Downgraded { to, .. } => to,
        }
    }

    /// The version installed before this action, when it replaced one.
    #[must_use]
    pub fn previous(&self) -> Option<&str> {
        match self {
            Self::Upgraded { from, .. } | Self::Downgraded { from, .. } => Some(from),
            Self::Installed { .. } | Self::Reinstalled { .. } | Self::Removed { .. } => None,
        }
    }

    /// The `pacman.log` message, exactly as libalpm spells it.
    #[must_use]
    pub fn log_message(&self) -> String {
        match self.previous() {
            Some(from) => {
                format!("{} {} ({from} -> {})", self.verb(), self.name(), self.version())
            }
            None => format!("{} {} ({})", self.verb(), self.name(), self.version()),
        }
    }

    /// The history store's line for this action.
    #[must_use]
    pub fn store_line(&self) -> String {
        match self.previous() {
            Some(from) => {
                format!("{} {} {from} {}", self.verb(), self.name(), self.version())
            }
            None => format!("{} {} {}", self.verb(), self.name(), self.version()),
        }
    }

    /// Parses what [`Action::store_line`] wrote.
    #[must_use]
    pub fn parse_store_line(line: &str) -> Option<Self> {
        let mut fields = line.split_whitespace();
        let verb = fields.next()?;
        let name = fields.next()?.to_owned();
        let first = fields.next()?.to_owned();
        let second = fields.next().map(ToOwned::to_owned);
        match (verb, second) {
            ("installed", None) => Some(Self::Installed { name, version: first }),
            ("reinstalled", None) => Some(Self::Reinstalled { name, version: first }),
            ("removed", None) => Some(Self::Removed { name, version: first }),
            ("upgraded", Some(to)) => Some(Self::Upgraded { name, from: first, to }),
            ("downgraded", Some(to)) => Some(Self::Downgraded { name, from: first, to }),
            _ => None,
        }
    }
}

/// An installed package, as it was before a step replaced or removed it.
///
/// The entry and the architecture name the package file that brings it back. The install reason
/// is in no package file: once the entry is gone, this is its only record.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Former {
    /// The installed entry, `<name>-<version>`.
    pub entry: EntryName,
    /// The architecture it was built for.
    pub architecture: Architecture,
    /// Why it was installed.
    pub reason: PackageInstallReason,
}

impl Former {
    /// The history store's line for this package.
    #[must_use]
    pub fn store_line(&self) -> String {
        format!(
            "former {} {} {}",
            self.entry.as_str(),
            self.architecture,
            crate::journal::reason_word(self.reason)
        )
    }

    /// Parses what [`Former::store_line`] wrote.
    #[must_use]
    pub fn parse_store_line(line: &str) -> Option<Self> {
        let mut fields = line.split_whitespace();
        if fields.next()? != "former" {
            return None;
        }
        let former = Self {
            entry: EntryName::parse(fields.next()?).ok()?,
            architecture: fields.next()?.parse().ok()?,
            reason: crate::journal::parse_reason(fields.next()?)?,
        };
        fields.next().is_none().then_some(former)
    }
}

/// A package whose install reason was changed outside a transaction. See [`crate::session::mark`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Marked {
    /// The package name.
    pub name: String,
    /// The reason it has since.
    pub reason: PackageInstallReason,
}

impl Marked {
    /// The history store's line for this package.
    #[must_use]
    pub fn store_line(&self) -> String {
        format!("marked {} {}", self.name, crate::journal::reason_word(self.reason))
    }

    /// Parses what [`Marked::store_line`] wrote.
    #[must_use]
    pub fn parse_store_line(line: &str) -> Option<Self> {
        let mut fields = line.split_whitespace();
        if fields.next()? != "marked" {
            return None;
        }
        let name = fields.next()?.to_owned();
        let reason = crate::journal::parse_reason(fields.next()?)?;
        fields.next().is_none().then_some(Self { name, reason })
    }
}

/// How a transaction ended.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Outcome {
    /// Every step ran and the post-transaction hooks were given their turn.
    Completed,
    /// A step failed, or a `PreTransaction` hook with `AbortOnFail` refused the run.
    Failed {
        /// What went wrong, as the error described it.
        reason: String,
    },
    /// The user cancelled the transaction between two steps.
    ///
    /// This is not [`Outcome::Interrupted`]. That one is what a reader reports for a record
    /// with no ending at all. A cancelled transaction has an ending. The steps before the
    /// cancellation ran, and the transaction then stopped on request. See
    /// [`crate::Error::Cancelled`].
    Cancelled,
    /// The record was found unfinished: the process did not live to write an ending.
    ///
    /// Never written by a transaction. This is what a reader reports for a block that has no
    /// `end` line, and what [`crate::journal::read`] finding a leftover journal means.
    Interrupted,
}

impl Outcome {
    /// The word the store writes for this outcome.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed { .. } => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
        }
    }
}

/// A problem with one of the records.
///
/// A problem writing one is returned on [`crate::Report`] rather than raised, because neither
/// record may fail a transaction. See this module's documentation. [`read`] returns the only
/// problem of a read, [`Problem::Unreadable`].
#[derive(Clone, Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Problem {
    /// The `LogFile` could not be opened or written.
    #[error("cannot write the transaction log at {}: {reason}", path.display())]
    Log {
        /// The `LogFile` that was tried.
        path: PathBuf,
        /// The underlying failure.
        reason: String,
    },
    /// The history store could not be appended to.
    #[error("cannot write the transaction history at {}: {reason}", path.display())]
    Store {
        /// The history file that was tried.
        path: PathBuf,
        /// The underlying failure.
        reason: String,
    },
    /// The record of the repository databases a refresh checked could not be written. See
    /// [`sync`].
    #[error("cannot write the record of the refreshed databases at {}: {reason}", path.display())]
    Sync {
        /// The record that was tried.
        path: PathBuf,
        /// The underlying failure.
        reason: String,
    },
    /// The `LogFile` or the history store exists, and could not be read.
    #[error("cannot read the transaction history in {}: {reason}", path.display())]
    Unreadable {
        /// The file that was tried.
        path: PathBuf,
        /// The underlying failure.
        reason: String,
    },
}

/// One transaction, or one change of install reasons, as the history store records it.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct Entry {
    /// Identifies this transaction, and joins its store block to its `pacman.log` lines.
    pub id: String,
    /// When it started, in epoch seconds.
    pub started: i64,
    /// When it ended, in epoch seconds. Absent for an entry that never ended.
    pub finished: Option<i64>,
    /// The installation root it targeted.
    pub root: PathBuf,
    /// The database path it targeted.
    pub dbpath: PathBuf,
    /// The command line that asked for it, when the caller supplied one.
    pub command: Option<String>,
    /// The [`Entry::id`] of the transaction this one undoes, when it undoes one.
    pub undoes: Option<String>,
    /// The checksum of the packages that were installed before it, which only an undo reads. `None`
    /// when the build that wrote the entry did not record it, and for a change of install reasons.
    pub set_before: Option<Sha256Checksum>,
    /// What each step did, in the order the steps ran.
    pub actions: Vec<Action>,
    /// The packages the steps replaced or removed, in the order the steps ran.
    ///
    /// A package whose `desc` could not be read is missing here, and its action is still listed.
    pub former: Vec<Former>,
    /// The packages whose install reason it changed, for a change made outside a transaction. Such
    /// an entry has no action.
    pub marked: Vec<Marked>,
    /// The files it destroyed and no package holds, relative to the root. See
    /// [`crate::Report::destroyed`]. `None` when the build that wrote the entry did not record
    /// them.
    pub destroyed: Option<Vec<PathBuf>>,
    /// `.pacnew` files left behind.
    pub pacnew: Vec<PathBuf>,
    /// The files of [`Entry::pacnew`] that took the place of an earlier `.pacnew`, which nobody had
    /// merged. `None` when the build that wrote the entry did not record them.
    ///
    /// They date the installed file: it does not descend from the version this transaction
    /// replaced, but from an older one.
    pub pacnew_replaced: Option<Vec<PathBuf>>,
    /// `.pacsave` files left behind.
    pub pacsave: Vec<PathBuf>,
    /// The hooks that ran, in order, both phases together.
    pub hooks: Vec<String>,
    /// How it ended.
    pub outcome: Outcome,
}

/// Where a transaction should record what it does.
///
/// This is configuration only. Nothing is opened until the transaction stages. Both paths are
/// optional, and the default records nothing. A library caller opts in, the same way it opts
/// in to scriptlets.
#[derive(Clone, Debug, Default)]
pub struct Recording {
    /// The `LogFile` to append `[PIKO]` lines to.
    pub log_file: Option<PathBuf>,
    /// The history store to append a block to. Conventionally `<dbpath>/piko-history`.
    pub store: Option<PathBuf>,
    /// The command line to record, as the user typed it.
    pub command: Option<String>,
    /// The time zone timestamps are rendered in. See [`LocalZone`].
    pub zone: LocalZone,
}

impl Recording {
    /// Records into `<dbpath>/piko-history` and, when `log_file` names one, into that log.
    #[must_use]
    pub fn new(dbpath: &Path, log_file: Option<PathBuf>, zone: LocalZone) -> Self {
        Self { log_file, store: Some(store::path(dbpath)), command: None, zone }
    }

    /// Records `command` as the command line that asked for the transaction.
    #[must_use]
    pub fn command(mut self, command: String) -> Self {
        self.command = Some(command);
        self
    }
}

/// One transaction as a reader sees it, from whichever records described it.
///
/// The log is the spine: it covers pacman's transactions as well as piko's, since both tools
/// write to the same file. The store fills in what the log's line format cannot hold, for the
/// transactions piko ran.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Record {
    /// The transaction's id, when whoever wrote it stamped one.
    pub id: Option<String>,
    /// The tool that ran it, as the log's caller field named it.
    pub tool: String,
    /// When it started.
    pub started: Option<i64>,
    /// When it ended.
    pub finished: Option<i64>,
    /// The command line, when either record held one.
    pub command: Option<String>,
    /// The id of the transaction this one undoes. Only the store records it.
    pub undoes: Option<String>,
    /// The checksum of the packages that were installed before it. See [`Entry::set_before`].
    pub set_before: Option<Sha256Checksum>,
    /// What it did, in order.
    pub actions: Vec<Action>,
    /// The packages it replaced or removed. Only the store records these, and a build of piko
    /// that did not know them recorded none: compare with [`Record::actions`].
    pub former: Vec<Former>,
    /// The packages whose install reason it changed. See [`Entry::marked`].
    pub marked: Vec<Marked>,
    /// The files it destroyed and no package holds. See [`Entry::destroyed`].
    pub destroyed: Option<Vec<PathBuf>>,
    /// The hooks it ran, in order.
    pub hooks: Vec<String>,
    /// `.pacnew` files it left. The store holds a path relative to the root, and the log an
    /// absolute one.
    pub pacnew: Vec<PathBuf>,
    /// The files of [`Record::pacnew`] that took the place of an earlier one. Only the store
    /// records these. See [`Entry::pacnew_replaced`].
    pub pacnew_replaced: Option<Vec<PathBuf>>,
    /// `.pacsave` files it left, spelled as [`Record::pacnew`].
    pub pacsave: Vec<PathBuf>,
    /// How it ended.
    pub outcome: Outcome,
    /// Whether the store described this transaction, as well as the log.
    pub detailed: bool,
}

impl Record {
    /// Whether this record touched a package named in `names`.
    #[must_use]
    pub fn touches(&self, names: &[String]) -> bool {
        names.is_empty()
            || self
                .actions
                .iter()
                .map(Action::name)
                .chain(self.marked.iter().map(|marked| marked.name.as_str()))
                .any(|touched| names.iter().any(|name| name == touched))
    }
}

/// The ids of the transactions in `records` that a completed undo names.
///
/// An undo that stopped part way leaves its transaction out: something of it is still there.
#[must_use]
pub fn undone(records: &[Record]) -> HashSet<&str> {
    records
        .iter()
        .filter(|record| record.outcome == Outcome::Completed)
        .filter_map(|record| record.undoes.as_deref())
        .collect()
}

/// Which transactions [`read`] should return.
#[derive(Clone, Debug, Default)]
pub struct Query {
    /// Keep at most this many, newest. `None` keeps every one.
    pub last: Option<usize>,
    /// Keep only transactions touching one of these packages. Empty keeps every one.
    pub packages: Vec<String>,
    /// Keep only transactions that started at or after this epoch second.
    pub since: Option<i64>,
    /// Keep only transactions that started at or before this epoch second.
    pub until: Option<i64>,
}

/// Reads both records and merges them into one history, oldest first. See [`merge`] for the order.
///
/// A missing file is an empty record rather than an error. A system that has run no
/// transaction through a given tool has no file for it. That is not a failure to report.
///
/// # Errors
///
/// [`Problem::Unreadable`] if a file exists but cannot be read.
pub fn read(
    log: Option<&Path>,
    store: Option<&Path>,
    query: &Query,
) -> Result<Vec<Record>, Problem> {
    let unreadable = |path: &Path, error: &std::io::Error| Problem::Unreadable {
        path: path.to_path_buf(),
        reason: piko_db::with_causes(error),
    };
    let sessions = match log {
        Some(path) => match pacman_log::read(path) {
            Ok(lines) => pacman_log::sessions(&lines),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(unreadable(path, &error)),
        },
        None => Vec::new(),
    };

    let entries = match store {
        // The limit is applied after merging, so the store is read whole up to its own tail
        // bound. Trimming here would drop detail for a session the log still shows.
        Some(path) => store::read_last(path, usize::MAX, store::DEFAULT_TAIL_BYTES)
            .map_err(|error| unreadable(path, &error))?,
        None => Vec::new(),
    };

    Ok(self::merge(sessions, entries, query))
}

/// Joins log sessions and store entries by id, then filters and trims.
///
/// The records are in the order the transactions ran in, which is the order of the two files. The
/// dates do not give it: after a clock is set back, a transaction has an earlier date than the one
/// before it. Sorted by date, an undo would then take an older transaction for the newest one.
///
/// A date is only used for a transaction that one file alone holds, when nothing else places it
/// among those that the other file alone holds. In doubt it goes first, so that an undo meets the
/// transaction of another tool and refuses.
#[must_use]
pub fn merge(
    sessions: Vec<pacman_log::Session>,
    entries: Vec<Entry>,
    query: &Query,
) -> Vec<Record> {
    let mut logged: HashMap<&str, usize> = HashMap::new();
    for (index, session) in sessions.iter().enumerate() {
        if let Some(id) = &session.id {
            logged.entry(id).or_insert(index);
        }
    }
    let described: HashSet<usize> =
        entries.iter().filter_map(|entry| logged.get(entry.id.as_str()).copied()).collect();

    // The store knows some transactions the log does not. Either the log was unwritable when
    // one ran, or it went to a different `LogFile`. Dropping such a transaction would hide
    // exactly the ones whose recording went wrong. Each is kept with the session it goes before.
    let mut unlogged: Vec<(usize, Entry)> = Vec::new();
    let mut details: HashMap<usize, Entry> = HashMap::new();
    let mut next = 0_usize;
    for entry in entries {
        if let Some(&index) = logged.get(entry.id.as_str()) {
            next = next.max(index.saturating_add(1));
            details.insert(index, entry);
            continue;
        }
        while !described.contains(&next)
            && let Some(session) = sessions.get(next)
            && session.started.is_none_or(|started| started <= entry.started)
        {
            next = next.saturating_add(1);
        }
        unlogged.push((next, entry));
    }

    let mut records: Vec<Record> = Vec::new();
    let mut unlogged = unlogged.into_iter().peekable();
    for (index, session) in sessions.into_iter().enumerate() {
        while let Some((_, entry)) = unlogged.next_if(|(before, _)| *before <= index) {
            records.push(Record::from(entry));
        }
        records.push(self::joined(session, details.remove(&index)));
    }
    records.extend(unlogged.map(|(_, entry)| Record::from(entry)));

    records.retain(|record| {
        record.touches(&query.packages)
            && query.since.is_none_or(|since| record.started.is_none_or(|at| at >= since))
            && query.until.is_none_or(|until| record.started.is_none_or(|at| at <= until))
    });
    if let Some(last) = query.last
        && records.len() > last
    {
        records.drain(..records.len().saturating_sub(last));
    }
    records
}

/// One log session, with the store's detail folded in where there is any.
fn joined(session: pacman_log::Session, detail: Option<Entry>) -> Record {
    let Some(detail) = detail else {
        return Record {
            id: session.id,
            tool: session.caller,
            started: session.started,
            finished: session.finished,
            command: session.command,
            undoes: session.undoes,
            set_before: None,
            actions: session.actions,
            former: Vec::new(),
            marked: Vec::new(),
            destroyed: None,
            hooks: session.hooks,
            pacnew: session.pacnew,
            pacnew_replaced: None,
            pacsave: session.pacsave,
            outcome: session.outcome,
            detailed: false,
        };
    };

    Record {
        id: Some(detail.id),
        tool: session.caller,
        started: session.started.or(Some(detail.started)),
        finished: session.finished.or(detail.finished),
        // The store's command line is the one piko recorded for itself; the log's was
        // reassembled from a line of text. Prefer the recorded one.
        command: detail.command.or(session.command),
        undoes: detail.undoes,
        set_before: detail.set_before,
        // Likewise the actions: the store holds them as values, where the log holds a rendering
        // of them. They describe the same steps, so taking one side wholesale keeps them
        // consistent rather than interleaving two orderings.
        actions: detail.actions,
        former: detail.former,
        marked: detail.marked,
        destroyed: detail.destroyed,
        hooks: detail.hooks,
        pacnew: detail.pacnew,
        pacnew_replaced: detail.pacnew_replaced,
        pacsave: detail.pacsave,
        // The store's outcome carries a reason where the log carries only a word.
        outcome: detail.outcome,
        detailed: true,
    }
}

impl From<Entry> for Record {
    fn from(entry: Entry) -> Self {
        Self {
            id: Some(entry.id),
            tool: CALLER.to_owned(),
            started: Some(entry.started),
            finished: entry.finished,
            command: entry.command,
            undoes: entry.undoes,
            set_before: entry.set_before,
            actions: entry.actions,
            former: entry.former,
            marked: entry.marked,
            destroyed: entry.destroyed,
            hooks: entry.hooks,
            pacnew: entry.pacnew,
            pacnew_replaced: entry.pacnew_replaced,
            pacsave: entry.pacsave,
            outcome: entry.outcome,
            detailed: true,
        }
    }
}

/// Appends one frontend line to the log `recording` names, if it names one.
///
/// pacman's frontend writes its own lines the same way, under the `PACMAN` caller: the command it
/// was invoked with, `synchronizing package lists`, `starting full system upgrade`. Those happen
/// outside any transaction, so they cannot come from a transaction recorder, which exists only
/// between staging and committing.
///
/// # Errors
///
/// [`Problem::Log`] if the line cannot be written. Callers report it; nothing here may fail
/// what the user actually asked for.
pub fn note(recording: &Recording, message: &str) -> Result<(), Problem> {
    self::note_at(recording, now(), message)
}

/// As [`note`], stamped with `epoch` rather than the current time: a caller that records the
/// same instant elsewhere gives both records one time.
///
/// # Errors
///
/// [`Problem::Log`] if the line cannot be written.
pub fn note_at(recording: &Recording, epoch: i64, message: &str) -> Result<(), Problem> {
    let Some(path) = recording.log_file.as_ref() else {
        return Ok(());
    };
    let mut log = PacmanLog::open(path, recording.zone)
        .map_err(|error| Problem::Log { path: path.clone(), reason: error.to_string() })?;
    log.line_at(epoch, CALLER, message)
        .map_err(|error| Problem::Log { path: path.clone(), reason: error.to_string() })
}

/// The open sinks, held for the duration of a transaction.
///
/// Driven by [`crate::progress::Event`] rather than by its own call sites. That is not a
/// shortcut. `StepFinished` is emitted only after the journal has durably recorded the step.
/// So feeding this from the event stream makes it structurally impossible for the log to
/// claim something the journal does not.
#[derive(Debug)]
pub(crate) struct Recorder {
    log: Option<PacmanLog>,
    log_path: Option<PathBuf>,
    store_path: Option<PathBuf>,
    zone: LocalZone,
    entry: Entry,
    problems: Vec<Problem>,
}

impl Recorder {
    /// Opens both sinks and stamps the transaction's start.
    ///
    /// Never fails: a sink that cannot be opened is dropped, with a [`Problem`] recorded. The
    /// caller holds `db.lck`, so the installed packages it reads are the ones the steps change.
    pub(crate) fn open(recording: &Recording, root: &Path, dbpath: &Path, started: i64) -> Self {
        let mut problems = Vec::new();
        let log = recording.log_file.as_ref().and_then(|path| {
            match PacmanLog::open(path, recording.zone) {
                Ok(log) => Some(log),
                Err(error) => {
                    problems.push(Problem::Log { path: path.clone(), reason: error.to_string() });
                    None
                }
            }
        });

        let set_before =
            recording.store.as_ref().and_then(|_| self::installed_set::read_checksum(dbpath));

        Self {
            log,
            log_path: recording.log_file.clone(),
            store_path: recording.store.clone(),
            zone: recording.zone,
            entry: Entry {
                id: self::transaction_id(started),
                started,
                finished: None,
                root: root.to_path_buf(),
                dbpath: dbpath.to_path_buf(),
                command: recording.command.clone(),
                undoes: None,
                set_before,
                actions: Vec::new(),
                former: Vec::new(),
                marked: Vec::new(),
                destroyed: None,
                pacnew: Vec::new(),
                pacnew_replaced: Some(Vec::new()),
                pacsave: Vec::new(),
                hooks: Vec::new(),
                outcome: Outcome::Interrupted,
            },
            problems,
        }
    }

    /// Records that the transaction undoes the one whose [`Entry::id`] is `undoes`.
    pub(crate) fn undoing(mut self, undoes: Option<String>) -> Self {
        self.entry.undoes = undoes;
        self
    }

    /// `path` joined onto the installation root.
    ///
    /// `pacman.log` names a backup file by its full path. libalpm builds it that way:
    /// `extract_single_file` joins the root before the warning is written
    /// (`filename = handle->root + entryname`, `add.c:215`). The `.pacnew` and `.pacsave`
    /// paths a transaction carries are root-relative, so a log line has to be joined here for
    /// a file driven by pacman and by piko to read the same way.
    fn absolute(&self, path: &Path) -> PathBuf {
        self.entry.root.join(path)
    }

    /// Writes `transaction started`, before the first mutation.
    pub(crate) fn started(&mut self) {
        let id = self.entry.id.clone();
        self.log(&format!("transaction started (id {id})"));
        if let Some(undoes) = self.entry.undoes.clone() {
            self.log(&format!("{UNDOING}{undoes}"));
            // A power failure must not lose the line: the next undo would not know that the steps
            // of this one ran. A line of a step can be lost, because the database shows the step.
            if let Some(Err(error)) = self.log.as_ref().map(PacmanLog::sync) {
                self.note_log_failure(&error);
            }
        }
    }

    /// Records what one progress event says, if it says anything durable.
    pub(crate) fn observe(&mut self, event: &Event<'_>) {
        match *event {
            Event::StepFinished { step, outcome } => self.step(step, &outcome),
            Event::HookStarted { name, .. } => {
                self.entry.hooks.push(name.to_owned());
                self.log(&format!("running '{name}'..."));
            }
            Event::ScriptletOutputLine { line, .. } => self.scriptlet_line(line),
            _ => {}
        }
    }

    /// Records a finished step: what it left behind first, then what it did.
    ///
    /// The `.pacnew`/`.pacsave` warnings precede the verb, matching libalpm. libalpm emits
    /// them from extraction and removal. It writes the final `installed`/`removed` line after
    /// the database entry is updated (`add.c:641`).
    fn step(&mut self, step: &crate::Step, outcome: &StepOutcome<'_>) {
        let (action, former, pacsaves, left) = match *outcome {
            StepOutcome::Installed {
                entry,
                replaced,
                former,
                extraction,
                pacnews,
                pacsaves,
                left,
            } => {
                for directory in &extraction.directory_modes {
                    self.log(&format!(
                        "warning: directory permissions differ on {}, filesystem: {:o}  package: {:o}",
                        self.absolute(&directory.path).display(),
                        directory.on_disk,
                        directory.packaged
                    ));
                }
                for path in pacnews {
                    self.log(&format!(
                        "warning: {} installed as {}",
                        self.absolute(&self::strip_pacnew(path)).display(),
                        self.absolute(path).display()
                    ));
                    self.entry.pacnew.push(path.clone());
                }
                self.entry
                    .pacnew_replaced
                    .get_or_insert_default()
                    .extend(extraction.replaced_pacnews().map(Path::to_path_buf));
                (Action::installed(entry, replaced), former, pacsaves, left)
            }
            // The step names what was removed, not the outcome.
            StepOutcome::Removed { former, pacsaves, left } => match step {
                crate::Step::Remove { entry, .. } => {
                    (Action::removed(entry), former, pacsaves, left)
                }
                crate::Step::Install { .. } => return,
            },
        };

        for path in pacsaves {
            self.log(&format!(
                "warning: {} saved as {}",
                self.absolute(&self::strip_pacsave(path)).display(),
                self.absolute(path).display()
            ));
            self.entry.pacsave.push(path.clone());
        }
        // libalpm's line, at libalpm's level (`remove.c:575`). Once the entry is gone, this is
        // the only lasting record of the file.
        for problem in left {
            let (path, reason) = match problem {
                RemovalProblem::Refused { path, reason } => (path, reason.clone()),
                RemovalProblem::BeneathLink { path, link } => {
                    (path, format!("{} is a symbolic link", self.absolute(link).display()))
                }
            };
            self.log(&format!("error: cannot remove {} ({reason})", self.absolute(path).display()));
        }

        self.log(&action.log_message());
        self.entry.actions.push(action);
        self.entry.former.extend(former.cloned());
    }

    /// Copies one line of a scriptlet's output into the log, as libalpm does (`util.c:527`).
    fn scriptlet_line(&mut self, line: &str) {
        let Some(log) = self.log.as_mut() else {
            return;
        };
        if let Err(error) = log.line(SCRIPTLET_CALLER, line) {
            self.note_log_failure(&error);
        }
    }

    /// Writes one `[PIKO]` line, noting a failure rather than raising it.
    fn log(&mut self, message: &str) {
        let Some(log) = self.log.as_mut() else {
            return;
        };
        if let Err(error) = log.line(CALLER, message) {
            self.note_log_failure(&error);
        }
    }

    /// Drops the log after a write failure. One broken file must not produce one problem per
    /// line for the rest of the transaction.
    fn note_log_failure(&mut self, error: &std::io::Error) {
        self.log = None;
        if let Some(path) = self.log_path.clone() {
            self.problems.push(Problem::Log { path, reason: error.to_string() });
        }
    }

    /// Writes the ending to both records, and returns whatever went wrong along the way.
    ///
    /// `destroyed` is [`crate::Report::destroyed`].
    pub(crate) fn finish(
        mut self,
        outcome: Outcome,
        destroyed: &[PathBuf],
        finished: i64,
    ) -> Vec<Problem> {
        self.entry.destroyed = Some(destroyed.to_vec());
        // A cancellation gets its own line. `pacman.log` is shared, so a reader of it should
        // not have to guess whether a stop was requested. `pacman_log::ending` maps all three
        // words back.
        self.log(match outcome {
            Outcome::Completed => "transaction completed",
            Outcome::Cancelled => "transaction cancelled",
            Outcome::Failed { .. } | Outcome::Interrupted => "transaction failed",
        });
        self.entry.outcome = outcome;
        self.entry.finished = Some(finished);

        if let Some(path) = self.store_path.clone()
            && let Err(error) = store::append(&path, &self.entry, self.zone)
        {
            self.problems.push(Problem::Store { path, reason: error.to_string() });
        }
        self.problems
    }

    /// Drops the recorder without writing an ending, for a transaction that never began.
    pub(crate) fn abandon(self) -> Vec<Problem> {
        self.problems
    }
}

/// Identifies one transaction: when it started, and which process ran it.
///
/// Unique in practice without a counter or any shared state. `db.lck` already serialises
/// transactions against one database. So a collision needs two processes with the same pid,
/// starting in the same second, against two different databases.
fn transaction_id(started: i64) -> String {
    format!("{started}-{}", std::process::id())
}

/// The path a `.pacnew` was diverted from.
pub(crate) fn strip_pacnew(path: &Path) -> PathBuf {
    self::strip_suffix(path, ".pacnew")
}

/// The path a `.pacsave` was rotated from.
///
/// pacman numbers repeated saves `.pacsave.1`, `.pacsave.2`, and so on. So the suffix is
/// matched at the last `.pacsave`, not only at the end of the string.
fn strip_pacsave(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    match text.rfind(".pacsave") {
        Some(index) => PathBuf::from(text.get(..index).unwrap_or_default()),
        None => path.to_path_buf(),
    }
}

/// `path` without `suffix`, or `path` unchanged if it does not end with it.
fn strip_suffix(path: &Path, suffix: &str) -> PathBuf {
    let text = path.to_string_lossy();
    text.strip_suffix(suffix).map_or_else(|| path.to_path_buf(), PathBuf::from)
}

/// Opens a record for appending, creating it at `mode` if it is absent.
///
/// Both records are appended to as root, in directories the caller names. So the open refuses a
/// symbolic link at the name (`O_NOFOLLOW`), which would send root's lines into any file. It does
/// not wait on a FIFO (`O_NONBLOCK`), and it refuses anything that is not a regular file once
/// open. libalpm's `open` (`log.c:61`) does none of the three. Only `EINTR` is retried,
/// as libalpm retries it.
///
/// # Errors
///
/// [`std::io::Error`] if the file cannot be opened, or is not a regular file.
pub(crate) fn open_for_append(path: &Path, mode: u32) -> std::io::Result<std::fs::File> {
    use rustix::fs::OFlags;
    use std::os::unix::fs::OpenOptionsExt as _;

    let mut options = std::fs::OpenOptions::new();
    options.write(true).append(true).create(true).mode(mode);
    options
        .custom_flags((OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK).bits().cast_signed());

    let file = loop {
        match options.open(path) {
            Ok(file) => break file,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    };
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    Ok(file)
}

/// Opens a record for reading, through the audited door: a final symbolic link is followed, as
/// for any file the configuration names, but a FIFO or a device is refused rather than waited
/// on.
///
/// # Errors
///
/// [`std::io::Error`] if the file cannot be opened, or is not a regular file. An absent file
/// keeps [`std::io::ErrorKind::NotFound`].
pub(crate) fn open_for_reading(path: &Path) -> std::io::Result<std::fs::File> {
    piko_db::fs_util::open_following_symlinks(path).map_err(|error| match error {
        piko_db::Error::Io { source, .. } => source,
        other => std::io::Error::other(other),
    })
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;

    fn entry(raw: &str) -> EntryName {
        EntryName::parse(raw).unwrap()
    }

    #[test]
    fn a_record_that_cannot_be_read_names_its_file_and_a_missing_one_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let (unusable, missing) = (dir.path(), dir.path().join("missing"));
        for (log, store) in [(unusable, missing.as_path()), (missing.as_path(), unusable)] {
            let problem = read(Some(log), Some(store), &Query::default()).unwrap_err();
            assert!(
                matches!(&problem, Problem::Unreadable { path, .. } if path == unusable),
                "{problem}"
            );
        }
        assert!(read(Some(&missing), Some(&missing), &Query::default()).unwrap().is_empty());
    }

    /// The transactions `merge` returns for a log of `sessions` and a store of `entries`, each given
    /// by its name and its start. The sessions of piko have an id, and `pacman` has none.
    fn merged(sessions: &[(&str, i64)], entries: &[(&str, i64)]) -> Vec<String> {
        let log: String = sessions
            .iter()
            .map(|(name, started)| {
                let at = render_timestamp(*started, LocalZone::UTC);
                let (caller, id) = match *name {
                    "pacman" => ("ALPM", String::new()),
                    name => (CALLER, format!(" (id {name})")),
                };
                format!("[{at}] [{caller}] transaction started{id}\n")
            })
            .collect();
        let store: String = entries
            .iter()
            .map(|(name, started)| {
                let at = render_timestamp(*started, LocalZone::UTC);
                format!("txn 1 {name} {at}\nroot /\ndbpath /db\nend completed {at}\n")
            })
            .collect();
        let lines: Vec<_> = log.lines().filter_map(pacman_log::Line::parse).collect();
        merge(pacman_log::sessions(&lines), store::parse(&store), &Query::default())
            .into_iter()
            .map(|record| record.id.unwrap_or_else(|| "pacman".to_owned()))
            .collect()
    }

    /// The date of `a` is from before the clock was set back.
    #[test]
    fn a_clock_set_back_does_not_change_the_order_of_the_history() {
        let both = [("a", 9000), ("b", 100), ("c", 200)];
        assert_eq!(merged(&both, &both), ["a", "b", "c"]);
        assert_eq!(merged(&[], &both), ["a", "b", "c"]);
        // The log does not hold `b`.
        assert_eq!(merged(&[("a", 9000), ("c", 200)], &both), ["a", "b", "c"]);
        let log = [("a", 9000), ("pacman", 50), ("c", 200)];
        assert_eq!(merged(&log, &both), ["a", "pacman", "b", "c"]);
    }

    /// An undo that takes `a` for the newest would leave out what pacman installed.
    #[test]
    fn a_transaction_that_no_date_places_goes_before_the_one_of_another_tool() {
        assert_eq!(merged(&[("pacman", 100)], &[("a", 200)]), ["pacman", "a"]);
        assert_eq!(merged(&[("pacman", 300)], &[("a", 200)]), ["a", "pacman"]);
        let log = [("pacman", 300), ("pacman", 100)];
        assert_eq!(merged(&log, &[("a", 200)]), ["a", "pacman", "pacman"]);
    }

    #[test]
    fn a_fresh_install_is_installed() {
        let action = Action::installed(&entry("foo-1.0.0-1"), None);
        assert_eq!(
            action,
            Action::Installed { name: "foo".to_owned(), version: "1.0.0-1".to_owned() }
        );
        assert_eq!(action.log_message(), "installed foo (1.0.0-1)");
    }

    #[test]
    fn a_higher_version_is_an_upgrade() {
        let action = Action::installed(&entry("foo-1.1.0-1"), Some(&entry("foo-1.0.0-1")));
        assert_eq!(action.log_message(), "upgraded foo (1.0.0-1 -> 1.1.0-1)");
    }

    #[test]
    fn a_lower_version_is_a_downgrade() {
        let action = Action::installed(&entry("foo-1.0.0-1"), Some(&entry("foo-1.1.0-1")));
        assert_eq!(action.log_message(), "downgraded foo (1.1.0-1 -> 1.0.0-1)");
    }

    #[test]
    fn the_same_version_is_a_reinstall() {
        let action = Action::installed(&entry("foo-1.0.0-1"), Some(&entry("foo-1.0.0-1")));
        assert_eq!(action.log_message(), "reinstalled foo (1.0.0-1)");
    }

    /// The direction must come from `alpm_pkg_vercmp`'s algorithm, not from string order.
    /// Compared as text, `1.10-1` sorts below `1.9-1` and an upgrade is logged as a
    /// downgrade.
    #[test]
    fn the_direction_is_a_version_comparison_not_a_string_comparison() {
        let action = Action::installed(&entry("foo-1.10-1"), Some(&entry("foo-1.9-1")));
        assert_eq!(action.verb(), "upgraded");
    }

    /// An epoch outranks a numerically higher pkgver, the same way `piko_db::updates` treats
    /// it.
    #[test]
    fn an_epoch_bump_is_an_upgrade() {
        let action = Action::installed(&entry("foo-1:0.1-1"), Some(&entry("foo-9.9-1")));
        assert_eq!(action.verb(), "upgraded");
    }

    #[test]
    fn a_removal_names_what_went() {
        let action = Action::removed(&entry("foo-1.0.0-1"));
        assert_eq!(action.log_message(), "removed foo (1.0.0-1)");
    }

    #[test]
    fn store_lines_round_trip() {
        let actions = [
            Action::installed(&entry("foo-1.0.0-1"), None),
            Action::installed(&entry("foo-1.1.0-1"), Some(&entry("foo-1.0.0-1"))),
            Action::installed(&entry("foo-1.0.0-1"), Some(&entry("foo-1.1.0-1"))),
            Action::installed(&entry("foo-1.0.0-1"), Some(&entry("foo-1.0.0-1"))),
            Action::removed(&entry("bar-2.0-1")),
        ];
        for action in actions {
            let line = action.store_line();
            assert_eq!(Action::parse_store_line(&line), Some(action.clone()), "{line}");
        }
    }

    #[test]
    fn a_malformed_store_line_is_refused() {
        assert_eq!(Action::parse_store_line(""), None);
        assert_eq!(Action::parse_store_line("installed"), None);
        assert_eq!(Action::parse_store_line("exploded foo 1.0.0-1"), None);
        assert_eq!(Action::parse_store_line("installed foo 1.0.0-1 2.0.0-1"), None);
    }

    #[test]
    fn a_former_package_round_trips() {
        for (architecture, reason) in
            [("x86_64", PackageInstallReason::Explicit), ("any", PackageInstallReason::Depend)]
        {
            let former = Former {
                entry: entry("lib-foo-1:1.0.0-1"),
                architecture: architecture.parse().unwrap(),
                reason,
            };
            assert_eq!(Former::parse_store_line(&former.store_line()), Some(former));
        }
    }

    #[test]
    fn a_malformed_former_package_is_refused() {
        for line in [
            "",
            "former",
            "former foo-1.0.0-1 any",
            "former foo any explicit",
            "former foo-1.0.0-1 any 0",
            "former foo-1.0.0-1 any explicit more",
            "removed foo-1.0.0-1 any explicit",
        ] {
            assert_eq!(Former::parse_store_line(line), None, "{line}");
        }
    }

    #[test]
    fn a_pacsave_names_the_file_it_came_from() {
        assert_eq!(strip_pacsave(Path::new("/etc/foo.conf.pacsave")), Path::new("/etc/foo.conf"));
        assert_eq!(strip_pacsave(Path::new("/etc/foo.conf.pacsave.3")), Path::new("/etc/foo.conf"));
        assert_eq!(strip_pacnew(Path::new("/etc/foo.conf.pacnew")), Path::new("/etc/foo.conf"));
    }

    /// Two transactions in the same second from different processes must not share an id, so
    /// the id carries the process id beside the second.
    #[test]
    fn an_id_names_the_second_and_the_process() {
        assert_eq!(transaction_id(1_757_000_000), format!("1757000000-{}", std::process::id()));
        assert_ne!(transaction_id(1_757_000_000), transaction_id(1_757_000_001));
    }
}
