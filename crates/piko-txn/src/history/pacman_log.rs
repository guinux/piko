//! `pacman.log`: the record piko shares with pacman.
//!
//! # Format
//!
//! One line per event, exactly as `_alpm_log_leader` builds it (`log.c`):
//!
//! ```text
//! [2026-09-04T10:11:12+0200] [PIKO] installed foo (1.0.0-1)
//! ```
//!
//! An ISO-8601 timestamp in the machine's own time zone, the writing tool in brackets, then
//! the message. libalpm writes `ALPM` there, and pacman's frontend writes `PACMAN`; piko
//! writes `CALLER` so a line always says which tool acted. A scriptlet's own output is
//! copied through under `SCRIPTLET_CALLER`, one line at a time, as `util.c:527` does.
//!
//! # Reading
//!
//! [`read`] parses the file back, whoever wrote it, and [`sessions`] groups the lines into
//! transactions. That is what lets `piko history` show pacman's transactions beside piko's:
//! the file is the shared record, and neither tool owns it. [`last_refresh`] finds the last
//! refresh of the repository databases, whichever tool ran it.

use std::{
    io::{BufRead, Read as _, Seek as _, Write as _},
    path::{Path, PathBuf},
};

use super::{Action, LocalZone, Outcome, time_fmt};
use crate::merge::{PACNEW_SUFFIX, PACSAVE_SUFFIX};

/// The bracketed name piko writes its own lines under, where libalpm writes `ALPM`.
pub(crate) const CALLER: &str = "PIKO";

/// The bracketed name a scriptlet's copied output is written under.
pub(crate) const SCRIPTLET_CALLER: &str = "PIKO-SCRIPTLET";

/// What piko writes after `transaction started` when the transaction is an undo, before the id of
/// the transaction it undoes. A run that is killed writes nothing to the store, and the next undo
/// must still know what this one was.
pub(crate) const UNDOING: &str = "undoing transaction ";

/// The message a frontend writes when it starts to refresh the repository databases. pacman
/// writes it under `PACMAN` (`sync.c`), pamac under `PAMAC`, and piko under `CALLER`.
pub const SYNCHRONIZING: &str = "synchronizing package lists";

/// How much of the end of a log [`last_refresh`] reads.
///
/// A transaction writes a few dozen lines, and a refresh comes before most of them. So 4 MiB
/// holds thousands of transactions. A last refresh older than that is not found, and a caller
/// falls back on what else dates the databases.
const REFRESH_TAIL_BYTES: u64 = 4 * 1024 * 1024;

/// Mode a log file is created with, matching `log.c`.
const LOG_MODE: u32 = 0o644;

/// How much of the end of a log [`read`] takes in.
///
/// A `pacman.log` on a long-lived system runs to a few megabytes. This bound is generous
/// without being unbounded. A longer log loses its oldest transactions, never the last ones.
/// Every read in piko is bounded, and a log is as attacker-influenced
/// as any other file on disk. It holds the output of every scriptlet that ever ran.
pub(crate) const MAX_LOG_BYTES: u64 = 64 * 1024 * 1024;

/// An open log file, appended to for the duration of a transaction.
#[derive(Debug)]
pub(crate) struct PacmanLog {
    file: std::fs::File,
    zone: LocalZone,
}

impl PacmanLog {
    /// Opens `path` for appending, creating it if it is absent.
    ///
    /// `O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC` at mode `0644`, the flags `log.c` uses,
    /// plus `O_NOFOLLOW | O_NONBLOCK` and a regular-file test: see `open_for_append`. A log
    /// that is a symbolic link is refused, and reported like any log that cannot be opened.
    /// The parent directory is **not** created, and libalpm does not create it either.
    /// A missing `/var/log` means the caller pointed at a root that is not set up yet. That is
    /// worth reporting rather than papering over.
    ///
    /// # Errors
    ///
    /// [`std::io::Error`] if the file cannot be opened.
    pub fn open(path: &Path, zone: LocalZone) -> std::io::Result<Self> {
        let file = super::open_for_append(path, LOG_MODE)?;
        Ok(Self { file, zone })
    }

    /// Appends one line, stamped with the current time.
    ///
    /// A `\n` already ending `message` is not doubled, so a scriptlet line copied verbatim
    /// reads the same as one composed here. Every other line feed or carriage return in
    /// `message` becomes a space. `message` can carry a command line argument or a package's
    /// text, and a line break there would write a line with a leader piko never stamped: a
    /// forged `[ALPM] installed` line, which `piko history` and every other reader of the
    /// shared file would take as real.
    ///
    /// # Errors
    ///
    /// [`std::io::Error`] if the line cannot be written.
    pub fn line(&mut self, caller: &str, message: &str) -> std::io::Result<()> {
        self.line_at(super::now(), caller, message)
    }

    /// As [`PacmanLog::line`], at an explicit timestamp. Tests use this to pin the format.
    ///
    /// # Errors
    ///
    /// [`std::io::Error`] if the line cannot be written.
    pub fn line_at(&mut self, epoch: i64, caller: &str, message: &str) -> std::io::Result<()> {
        let stamp = time_fmt::render(epoch, self.zone);
        let message = message.strip_suffix('\n').unwrap_or(message).replace(['\n', '\r'], " ");
        // One `write_all`, so a concurrent writer on the same `O_APPEND` file cannot land
        // between the leader and the message.
        self.file.write_all(format!("[{stamp}] [{caller}] {message}\n").as_bytes())?;
        // `fflush` per line, as `log.c` does. Not `fsync`: libalpm does not, and a log that
        // costs a disk barrier per line would dominate a transaction's cost.
        self.file.flush()
    }

    /// Writes the log to the disk.
    ///
    /// # Errors
    ///
    /// [`std::io::Error`] if the sync fails.
    pub fn sync(&self) -> std::io::Result<()> {
        self.file.sync_data()
    }
}

/// One parsed line.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct Line {
    /// When it was written, when the leader could be dated.
    pub timestamp: Option<i64>,
    /// The bracketed caller: `PIKO`, `ALPM`, `PACMAN`, `ALPM-SCRIPTLET`, …
    pub caller: String,
    /// Everything after the leader.
    pub message: String,
}

impl Line {
    /// Parses one line of a log file.
    ///
    /// Returns `None` for a line with no `[stamp] [caller] ` leader. Such a line is a
    /// continuation of a multi-line message, or something else entirely; either way it names
    /// no event.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let rest = text.strip_prefix('[')?;
        let (stamp, rest) = rest.split_once(']')?;
        let rest = rest.strip_prefix(" [")?;
        let (caller, message) = rest.split_once("] ")?;
        Some(Self {
            timestamp: time_fmt::parse(stamp),
            caller: caller.to_owned(),
            message: message.to_owned(),
        })
    }

    /// Whether this line is what a scriptlet or a hook printed, and not an event.
    ///
    /// libalpm copies the output under `ALPM-SCRIPTLET` (`util.c:527`), and piko under
    /// `PIKO-SCRIPTLET`. A package chose the text, and it can read as any event.
    #[must_use]
    pub fn is_output(&self) -> bool {
        self.caller.ends_with("-SCRIPTLET")
    }

    /// The action this line reports, if it reports one.
    ///
    /// Parses libalpm's four install verbs and its removal verb, in either tool's spelling.
    /// The message text is identical. Only the caller differs.
    #[must_use]
    pub fn action(&self) -> Option<Action> {
        let (verb, rest) = self.message.split_once(' ')?;
        let (name, versions) = rest.split_once(" (")?;
        let versions = versions.strip_suffix(')')?;
        let name = name.to_owned();
        match (verb, versions.split_once(" -> ")) {
            ("installed", None) => Some(Action::Installed { name, version: versions.to_owned() }),
            ("reinstalled", None) => {
                Some(Action::Reinstalled { name, version: versions.to_owned() })
            }
            ("removed", None) => Some(Action::Removed { name, version: versions.to_owned() }),
            ("upgraded", Some((from, to))) => {
                Some(Action::Upgraded { name, from: from.to_owned(), to: to.to_owned() })
            }
            ("downgraded", Some((from, to))) => {
                Some(Action::Downgraded { name, from: from.to_owned(), to: to.to_owned() })
            }
            _ => None,
        }
    }
}

/// One transaction, as the log describes it.
///
/// This is what the log can say. It is less than [`super::Entry`] knows, carrying no root and no
/// dbpath. It is more than the store holds, because it covers pacman's
/// transactions too.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct Session {
    /// The id piko stamped on the `transaction started` line, when piko wrote it.
    pub id: Option<String>,
    /// The tool that wrote the transaction's lines.
    pub caller: String,
    /// When it started.
    pub started: Option<i64>,
    /// When it ended, absent if the log has no ending for it.
    pub finished: Option<i64>,
    /// The command line, from a `Running '…'` line preceding it.
    pub command: Option<String>,
    /// The id of the transaction it undoes, from an `undoing transaction` line.
    pub undoes: Option<String>,
    /// What it did, in order.
    pub actions: Vec<Action>,
    /// The hooks it ran, in order.
    pub hooks: Vec<String>,
    /// The `.pacnew` files it left, by their absolute path.
    pub pacnew: Vec<PathBuf>,
    /// The `.pacsave` files it left, by their absolute path.
    pub pacsave: Vec<PathBuf>,
    /// How it ended, `Interrupted` when the log has no ending for it.
    pub outcome: Outcome,
}

/// Reads and parses a log file, or its last `MAX_LOG_BYTES` when it is longer.
///
/// Unparseable lines are skipped rather than failing the read. A log file outlives the tools
/// that wrote it. A reader that refuses the whole file over one odd line fails on exactly the
/// system whose history is worth looking at.
///
/// # Errors
///
/// [`std::io::Error`] if the file cannot be opened or read.
pub fn read(path: &Path) -> std::io::Result<Vec<Line>> {
    self::read_last(path, MAX_LOG_BYTES)
}

/// As [`read`], for the last `bytes` of the file.
fn read_last(path: &Path, bytes: u64) -> std::io::Result<Vec<Line>> {
    self::parse_lines(self::tail(path, bytes)?)
}

/// Every line of `log` that parses.
fn parse_lines(log: impl BufRead) -> std::io::Result<Vec<Line>> {
    let mut lines = Vec::new();
    for line in log.lines() {
        let line = match line {
            Ok(line) => line,
            // A log holds scriptlet output, which is whatever a package printed. Invalid UTF-8 is
            // a reason to skip a line, never to fail the read.
            Err(error) if error.kind() == std::io::ErrorKind::InvalidData => continue,
            // Any other failure repeats at the same byte, so to skip it would never end.
            Err(error) => return Err(error),
        };
        if let Some(parsed) = Line::parse(&line) {
            lines.push(parsed);
        }
    }
    Ok(lines)
}

/// The last `bytes` of the log at `path`, from the start of a line.
///
/// The window starts one byte early, so that the line that ends there is dropped, and not a
/// whole line that starts exactly where the window does.
fn tail(path: &Path, bytes: u64) -> std::io::Result<impl BufRead> {
    let mut file = super::open_for_reading(path)?;
    let start = file.metadata()?.len().saturating_sub(bytes);
    file.seek(std::io::SeekFrom::Start(start.saturating_sub(1)))?;
    let mut reader = std::io::BufReader::new(file.take(bytes.saturating_add(1)));
    if start > 0 {
        reader.skip_until(b'\n')?;
    }
    Ok(reader)
}

/// The last line of the log at `path` that starts a refresh of the repository databases
/// ([`SYNCHRONIZING`]), whichever tool wrote it.
///
/// Only the last `REFRESH_TAIL_BYTES` of the file are read. A line that is not UTF-8 is read lossily: it
/// cannot be the line this looks for, and it must not hide the lines after it.
///
/// The line is written when a refresh starts, by every tool. It dates a refresh that was
/// attempted, not one that succeeded.
///
/// # Errors
///
/// [`std::io::Error`] if the file cannot be opened or read. A missing file is an error too:
/// the caller knows whether `LogFile` should exist.
pub fn last_refresh(path: &Path) -> std::io::Result<Option<Line>> {
    let mut window = Vec::new();
    self::tail(path, REFRESH_TAIL_BYTES)?.read_to_end(&mut window)?;
    Ok(window
        .split(|byte| *byte == b'\n')
        .rev()
        .filter_map(|line| Line::parse(&String::from_utf8_lossy(line)))
        .find(|line| line.message == SYNCHRONIZING && !line.is_output()))
}

/// Groups parsed lines into transactions, newest last.
///
/// A session runs from `transaction started` to `transaction completed`/`transaction failed`.
/// A `Running '…'` line seen before a session begins is attached to it as the command line.
/// That is how pacman's own `[PACMAN] Running '…'` reaches the same field piko records
/// explicitly. Lines outside any session are dropped, because they describe no transaction. So is
/// each line of [`Line::is_output`], which a package chose.
#[must_use]
pub fn sessions(lines: &[Line]) -> Vec<Session> {
    let mut sessions: Vec<Session> = Vec::new();
    let mut open: Option<Session> = None;
    let mut pending_command: Option<String> = None;

    for line in lines.iter().filter(|line| !line.is_output()) {
        if let Some(command) = self::running_command(&line.message) {
            pending_command = Some(command);
            continue;
        }

        if let Some(id) = self::started_id(&line.message) {
            if let Some(session) = open.take() {
                // A start with no matching end: the previous transaction did not live to
                // write one.
                sessions.push(session);
            }
            open = Some(Session {
                id,
                caller: line.caller.clone(),
                started: line.timestamp,
                finished: None,
                command: pending_command.take(),
                undoes: None,
                actions: Vec::new(),
                hooks: Vec::new(),
                pacnew: Vec::new(),
                pacsave: Vec::new(),
                outcome: Outcome::Interrupted,
            });
            continue;
        }

        let Some(session) = open.as_mut() else { continue };

        if let Some(outcome) = self::ending(&line.message) {
            session.finished = line.timestamp;
            session.outcome = outcome;
            sessions.extend(open.take());
            continue;
        }

        if let Some(id) = line.message.strip_prefix(UNDOING)
            && line.caller == CALLER
        {
            session.undoes = Some(id.to_owned());
            continue;
        }

        if let Some(hook) = self::hook_name(&line.message) {
            session.hooks.push(hook);
            continue;
        }

        if let Some(pacnew) = self::left_beside(&line.message, " installed as ", PACNEW_SUFFIX) {
            session.pacnew.push(pacnew);
            continue;
        }

        if let Some(pacsave) = self::left_beside(&line.message, " saved as ", PACSAVE_SUFFIX) {
            session.pacsave.push(pacsave);
            continue;
        }

        if let Some(action) = line.action() {
            session.actions.push(action);
        }
    }

    sessions.extend(open);
    sessions
}

/// The command line a `Running '…'` message carries.
fn running_command(message: &str) -> Option<String> {
    let rest = message.strip_prefix("Running '")?;
    Some(rest.strip_suffix('\'')?.to_owned())
}

/// The id a `transaction started` message carries, or `None` for libalpm's un-suffixed form.
///
/// Returns `Some(None)` for a start with no id. It returns `None` for a line that is not a
/// start at all. A caller has to tell those two answers apart.
fn started_id(message: &str) -> Option<Option<String>> {
    let rest = message.strip_prefix("transaction started")?;
    let rest = rest.trim();
    let Some(rest) = rest.strip_prefix("(id ") else {
        return Some(None);
    };
    Some(rest.strip_suffix(')').map(ToOwned::to_owned))
}

/// The outcome a transaction-ending message states, or `None` for any other line.
///
/// libalpm writes two of these three. `transaction cancelled` is piko's own, written when the
/// user stops a commit between two steps. A reader of a shared log sees which happened.
fn ending(message: &str) -> Option<Outcome> {
    match message {
        "transaction completed" => Some(Outcome::Completed),
        "transaction cancelled" => Some(Outcome::Cancelled),
        "transaction failed" => {
            Some(Outcome::Failed { reason: "the log records a failed transaction".to_owned() })
        }
        _ => None,
    }
}

/// The second path of `warning: <path><verb><path><suffix>` (`add.c:350`, `add.c:404`,
/// `remove.c:560`).
fn left_beside(message: &str, verb: &str, suffix: &str) -> Option<PathBuf> {
    let (path, left) = message.strip_prefix("warning: ")?.split_once(verb)?;
    (left.strip_suffix(suffix)? == path).then(|| PathBuf::from(left))
}

/// The hook file a `running '…'...` message names.
fn hook_name(message: &str) -> Option<String> {
    let rest = message.strip_prefix("running '")?;
    Some(rest.strip_suffix("'...")?.to_owned())
}

#[cfg(test)]
#[expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failing assertion in a test should abort it loudly"
)]
mod tests {
    use super::*;

    fn temp() -> tempfile::TempDir {
        tempfile::tempdir().expect("a temporary directory")
    }

    /// The last refresh is the last `synchronizing package lists` line, whichever tool wrote
    /// it, and a line that is not UTF-8 does not hide the lines after it.
    #[test]
    fn the_last_refresh_is_the_last_synchronizing_line_of_any_tool() {
        let dir = temp();
        let path = dir.path().join("pacman.log");
        let mut text = b"[2026-12-09T18:38:09+0100] [PIKO] synchronizing package lists\n\
            [2026-12-10T07:09:58+0100] [PAMAC] synchronizing package lists\n"
            .to_vec();
        text.extend_from_slice(b"[2026-12-10T07:10:01+0100] [ALPM-SCRIPTLET] \xff\xfe\n");
        text.extend_from_slice(
            b"[2026-12-10T07:10:01+0100] [ALPM-SCRIPTLET] synchronizing package lists\n",
        );
        text.extend_from_slice(b"[2026-12-10T07:10:02+0100] [PAMAC] transaction completed\n");
        std::fs::write(&path, text).unwrap();

        let line = last_refresh(&path).unwrap().unwrap();
        assert_eq!(line.caller, "PAMAC");
        assert_eq!(line.timestamp, time_fmt::parse("2026-12-10T07:09:58+0100"));

        std::fs::write(&path, "[2026-12-10T07:10:02+0100] [PACMAN] Running 'pacman -S foo'\n")
            .unwrap();
        assert_eq!(last_refresh(&path).unwrap(), None);
    }

    /// The log is appended to as root. A symbolic link at its name would send those lines into
    /// any file, and a FIFO would hang the transaction until a reader appeared.
    #[test]
    fn a_log_that_is_a_link_or_a_fifo_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let victim = dir.path().join("victim");
        std::fs::write(&victim, b"untouched\n").unwrap();
        let log = dir.path().join("pacman.log");
        std::os::unix::fs::symlink(&victim, &log).unwrap();

        assert!(PacmanLog::open(&log, LocalZone::UTC).is_err(), "a symbolic link was followed");
        assert_eq!(std::fs::read(&victim).unwrap(), b"untouched\n");
        std::fs::remove_file(&log).unwrap();

        // `mkfifo(3)` is `unsafe`, which this workspace forbids, so the utility makes it.
        let made = std::process::Command::new("mkfifo").arg(&log).status();
        if !made.is_ok_and(|status| status.success()) {
            eprintln!("skipping the FIFO half: mkfifo is unavailable");
            return;
        }
        assert!(PacmanLog::open(&log, LocalZone::UTC).is_err(), "a FIFO was opened");
        assert!(read(&log).is_err(), "a FIFO was read");
    }
    #[test]
    fn a_line_matches_the_libalpm_leader() {
        let dir = temp();
        let path = dir.path().join("pacman.log");
        let mut log = PacmanLog::open(&path, LocalZone::from_seconds(7200)).unwrap();
        log.line_at(0, CALLER, "installed foo (1.0.0-1)").unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[1970-01-01T02:00:00+0200] [PIKO] installed foo (1.0.0-1)\n"
        );
    }

    /// A scriptlet's own line already ends with a newline in libalpm's format string. Doubling
    /// it would put a blank line between every two lines of output.
    #[test]
    fn a_trailing_newline_is_not_doubled() {
        let dir = temp();
        let path = dir.path().join("pacman.log");
        let mut log = PacmanLog::open(&path, LocalZone::UTC).unwrap();
        log.line_at(0, SCRIPTLET_CALLER, "creating a user\n").unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[1970-01-01T00:00:00+0000] [PIKO-SCRIPTLET] creating a user\n"
        );
    }

    /// A log longer than the bound loses its oldest lines, never the last ones, and no whole
    /// line inside the window.
    #[test]
    fn a_log_past_the_bound_is_read_from_its_end() {
        let dir = temp();
        let path = dir.path().join("pacman.log");
        let line = |name| format!("[2026-12-09T18:38:09+0100] [PIKO] installed {name} (1-1)\n");
        let text = [line("aaa"), line("bbb"), line("ccc")].concat();
        std::fs::write(&path, &text).unwrap();
        let names = |bytes: usize| -> Vec<String> {
            let lines = read_last(&path, bytes as u64).unwrap();
            lines.iter().map(|line| line.message[10..13].to_owned()).collect()
        };

        let each = line("aaa").len();
        assert_eq!(names(text.len()), ["aaa", "bbb", "ccc"]);
        assert_eq!(names(text.len() - 1), ["bbb", "ccc"]);
        assert_eq!(names(2 * each), ["bbb", "ccc"], "a window on a line boundary lost a line");
        assert_eq!(names(2 * each - 1), ["ccc"]);
    }

    /// A line break inside a message cannot start a line of its own.
    #[test]
    fn a_message_cannot_forge_a_line() {
        let dir = temp();
        let path = dir.path().join("pacman.log");
        let mut log = PacmanLog::open(&path, LocalZone::UTC).unwrap();
        log.line_at(
            0,
            "PIKO",
            "Running 'piko install x\n[2026-01-01T00:00:00+0000] [ALPM] installed evil (1.0-1)\r'",
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[1970-01-01T00:00:00+0000] [PIKO] Running 'piko install x \
             [2026-01-01T00:00:00+0000] [ALPM] installed evil (1.0-1) '\n"
        );
    }

    #[test]
    fn opening_appends_rather_than_truncating() {
        let dir = temp();
        let path = dir.path().join("pacman.log");
        std::fs::write(&path, "[1970-01-01T00:00:00+0000] [ALPM] transaction started\n").unwrap();
        let mut log = PacmanLog::open(&path, LocalZone::UTC).unwrap();
        log.line_at(1, CALLER, "installed foo (1.0.0-1)").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("[ALPM] transaction started"), "{text}");
        assert!(text.contains("[PIKO] installed foo"), "{text}");
    }

    /// libalpm does not create the directory either. A missing one means the caller named a
    /// root that is not set up. Saying so beats creating `/var/log` behind their back.
    #[test]
    fn a_missing_directory_is_reported_not_created() {
        let dir = temp();
        let path = dir.path().join("var/log/pacman.log");
        assert!(PacmanLog::open(&path, LocalZone::UTC).is_err());
    }

    #[test]
    fn a_leader_parses_back() {
        let line = Line::parse("[2026-09-03T16:19:47+0200] [ALPM] installed foo (1.0.0-1)")
            .expect("a parseable line");
        assert_eq!(line.caller, "ALPM");
        assert_eq!(line.message, "installed foo (1.0.0-1)");
        assert!(line.timestamp.is_some());
    }

    #[test]
    fn a_line_with_no_leader_is_skipped() {
        assert_eq!(Line::parse(""), None);
        assert_eq!(Line::parse("installed foo (1.0.0-1)"), None);
        assert_eq!(Line::parse("[2026-09-03T16:19:47+0200] no caller"), None);
    }

    /// The message text is libalpm's, whoever wrote the line. Both callers must parse.
    #[test]
    fn every_verb_parses_from_a_message() {
        let cases = [
            ("installed foo (1.0.0-1)", "installed"),
            ("reinstalled foo (1.0.0-1)", "reinstalled"),
            ("removed foo (1.0.0-1)", "removed"),
            ("upgraded foo (1.0.0-1 -> 1.1.0-1)", "upgraded"),
            ("downgraded foo (1.1.0-1 -> 1.0.0-1)", "downgraded"),
        ];
        for (message, verb) in cases {
            let line =
                Line { timestamp: Some(0), caller: "ALPM".to_owned(), message: message.to_owned() };
            assert_eq!(line.action().expect(message).verb(), verb, "{message}");
        }
    }

    /// What a line reports and what the writer would write for it must agree. Otherwise a
    /// transaction read back says something the transaction did not do.
    #[test]
    fn an_action_round_trips_through_a_message() {
        let action = Action::Upgraded {
            name: "foo".to_owned(),
            from: "1.0.0-1".to_owned(),
            to: "1.1.0-1".to_owned(),
        };
        let line =
            Line { timestamp: Some(0), caller: CALLER.to_owned(), message: action.log_message() };
        assert_eq!(line.action(), Some(action));
    }

    #[test]
    fn a_warning_is_not_an_action() {
        let line = Line {
            timestamp: Some(0),
            caller: "ALPM".to_owned(),
            message: "warning: /etc/foo.conf installed as /etc/foo.conf.pacnew".to_owned(),
        };
        assert_eq!(line.action(), None);
    }

    fn parse_all(text: &str) -> Vec<Line> {
        text.lines().filter_map(Line::parse).collect()
    }

    #[test]
    fn a_pacman_transaction_groups_into_one_session() {
        let lines = parse_all(
            "[2026-09-03T16:19:47+0200] [PACMAN] Running 'pacman -Syu'\n\
             [2026-09-03T16:19:47+0200] [PACMAN] synchronizing package lists\n\
             [2026-09-03T16:19:48+0200] [ALPM] transaction started\n\
             [2026-09-03T16:19:49+0200] [ALPM] upgraded foo (1.0.0-1 -> 1.1.0-1)\n\
             [2026-09-03T16:19:50+0200] [ALPM] transaction completed\n\
             [2026-09-03T16:19:51+0200] [ALPM] running '35-systemd-update.hook'...\n",
        );
        let sessions = sessions(&lines);
        assert_eq!(sessions.len(), 1);
        let session = sessions.first().expect("one session");
        assert_eq!(session.caller, "ALPM");
        assert_eq!(session.command.as_deref(), Some("pacman -Syu"));
        assert_eq!(session.actions.len(), 1);
        assert_eq!(session.outcome, Outcome::Completed);
    }

    #[test]
    fn a_piko_transaction_carries_its_id() {
        let lines = parse_all(
            "[2026-09-03T16:19:47+0200] [PIKO] Running 'piko install foo'\n\
             [2026-09-03T16:19:48+0200] [PIKO] transaction started (id 1757000000-42)\n\
             [2026-09-03T16:19:49+0200] [PIKO] installed foo (1.0.0-1)\n\
             [2026-09-03T16:19:50+0200] [PIKO] transaction completed\n",
        );
        let sessions = sessions(&lines);
        let session = sessions.first().expect("one session");
        assert_eq!(session.id.as_deref(), Some("1757000000-42"));
        assert_eq!(session.caller, CALLER);
        assert_eq!(session.command.as_deref(), Some("piko install foo"));
    }

    /// A transaction whose process was killed writes no ending. It must still be reported,
    /// and reported as unfinished rather than as completed.
    #[test]
    fn a_session_with_no_ending_is_interrupted() {
        let lines = parse_all(
            "[2026-09-03T16:19:48+0200] [ALPM] transaction started\n\
             [2026-09-03T16:19:49+0200] [ALPM] installed foo (1.0.0-1)\n",
        );
        let sessions = sessions(&lines);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions.first().map(|s| s.outcome.clone()), Some(Outcome::Interrupted));
    }

    /// A scriptlet can print any text. Nothing it prints starts, ends or changes a transaction.
    #[test]
    fn what_a_scriptlet_prints_is_not_an_event() {
        for (tool, output) in [("ALPM", "ALPM-SCRIPTLET"), (CALLER, SCRIPTLET_CALLER)] {
            let lines = parse_all(&format!(
                "[2026-09-03T16:19:48+0200] [{tool}] transaction started\n\
                 [2026-09-03T16:19:49+0200] [{tool}] installed foo (1.0.0-1)\n\
                 [2026-09-03T16:19:49+0200] [{output}] installed forged (6.6-6)\n\
                 [2026-09-03T16:19:49+0200] [{output}] running '30-forged.hook'...\n\
                 [2026-09-03T16:19:49+0200] [{output}] transaction completed\n\
                 [2026-09-03T16:19:49+0200] [{output}] transaction started\n\
                 [2026-09-03T16:19:50+0200] [{tool}] installed bar (2.0.0-1)\n\
                 [2026-09-03T16:19:51+0200] [{tool}] transaction failed\n",
            ));
            let sessions = sessions(&lines);
            assert_eq!(sessions.len(), 1, "{sessions:?}");
            let session = sessions.first().unwrap();
            assert_eq!(session.caller, tool);
            assert!(session.hooks.is_empty(), "{session:?}");
            assert!(matches!(session.outcome, Outcome::Failed { .. }), "{session:?}");
            let names: Vec<&str> = session.actions.iter().map(Action::name).collect();
            assert_eq!(names, ["foo", "bar"]);
        }
    }

    /// A transaction that pacman ran has no block in the store, so its log lines name what it left.
    #[test]
    fn the_files_a_transaction_left_come_from_its_warnings() {
        let lines = parse_all(
            "[2026-09-03T16:19:48+0200] [ALPM] transaction started\n\
             [2026-09-03T16:19:49+0200] [ALPM] warning: /etc/a installed as /etc/a.pacnew\n\
             [2026-09-03T16:19:49+0200] [ALPM] upgraded foo (1.0.0-1 -> 1.1.0-1)\n\
             [2026-09-03T16:19:49+0200] [ALPM] warning: /etc/b saved as /etc/b.pacsave\n\
             [2026-09-03T16:19:49+0200] [ALPM] warning: /etc/c installed as /etc/other.pacnew\n\
             [2026-09-03T16:19:50+0200] [ALPM] transaction completed\n",
        );
        let sessions = sessions(&lines);
        let session = sessions.first().unwrap();
        assert_eq!(session.pacnew, [Path::new("/etc/a.pacnew")]);
        assert_eq!(session.pacsave, [Path::new("/etc/b.pacsave")]);
        assert_eq!(session.actions.len(), 1);
    }

    /// A line that is not UTF-8 is skipped. A device that fails gives the same error at each read,
    /// so the error ends the read.
    #[test]
    fn a_read_error_ends_the_read() {
        struct Failing(&'static [u8]);
        impl std::io::Read for Failing {
            fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                match std::io::Read::read(&mut self.0, buffer)? {
                    0 => Err(rustix::io::Errno::IO.into()),
                    count => Ok(count),
                }
            }
        }

        let text: &[u8] = b"\xff\xfe\n[2026-09-03T16:19:48+0200] [PIKO] transaction started\n";
        assert_eq!(parse_lines(text).unwrap().len(), 1);
        let error = parse_lines(std::io::BufReader::new(Failing(text))).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(rustix::io::Errno::IO.raw_os_error()));
    }

    #[test]
    fn a_failed_session_is_reported_as_failed() {
        let lines = parse_all(
            "[2026-09-03T16:19:48+0200] [PIKO] transaction started (id 1-1)\n\
             [2026-09-03T16:19:50+0200] [PIKO] transaction failed\n",
        );
        let sessions = sessions(&lines);
        assert!(matches!(
            sessions.first().map(|s| s.outcome.clone()),
            Some(Outcome::Failed { .. })
        ));
    }

    #[test]
    fn hooks_inside_a_session_are_collected() {
        let lines = parse_all(
            "[2026-09-03T16:19:48+0200] [PIKO] transaction started (id 1-1)\n\
             [2026-09-03T16:19:49+0200] [PIKO] running '30-foo.hook'...\n\
             [2026-09-03T16:19:50+0200] [PIKO] transaction completed\n",
        );
        let sessions = sessions(&lines);
        assert_eq!(sessions.first().map(|s| s.hooks.clone()), Some(vec!["30-foo.hook".to_owned()]));
    }

    #[test]
    fn two_transactions_do_not_merge() {
        let lines = parse_all(
            "[2026-09-03T16:19:48+0200] [PIKO] transaction started (id 1-1)\n\
             [2026-09-03T16:19:49+0200] [PIKO] installed foo (1.0.0-1)\n\
             [2026-09-03T16:19:50+0200] [PIKO] transaction completed\n\
             [2026-09-03T16:20:48+0200] [PIKO] transaction started (id 2-1)\n\
             [2026-09-03T16:20:49+0200] [PIKO] removed foo (1.0.0-1)\n\
             [2026-09-03T16:20:50+0200] [PIKO] transaction completed\n",
        );
        assert_eq!(sessions(&lines).len(), 2);
    }

    #[test]
    fn reading_a_file_skips_what_it_cannot_parse() {
        let dir = temp();
        let path = dir.path().join("pacman.log");
        std::fs::write(
            &path,
            "not a log line\n\
             [2026-09-03T16:19:48+0200] [PIKO] transaction started (id 1-1)\n\
             \n",
        )
        .unwrap();
        assert_eq!(read(&path).unwrap().len(), 1);
    }
}
