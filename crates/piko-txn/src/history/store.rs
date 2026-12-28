//! `<dbpath>/piko-history`: the detailed record, in piko's own format.
//!
//! It sits beside `piko-journal` and `db.lck` rather than inside `local/`, for the reason
//! [`crate::journal::JOURNAL_FILE`] gives.
//!
//! # Format
//!
//! One self-delimiting block per transaction, appended. Line-oriented text, the same grammar
//! family as the journal, so a human reading a broken system reads both the same way:
//!
//! ```text
//! txn 1 1757000000-4211 2026-09-04T10:11:12+0200
//! root /
//! dbpath /var/lib/pacman
//! command piko install foo
//! installed foo 1.0.0-1
//! upgraded bar 2.0-1 3.0-1
//! former bar-2.0-1 x86_64 depend
//! pacnew /etc/foo.conf.pacnew
//! hook 30-foo.hook
//! end completed 2026-09-04T10:11:19+0200
//! ```
//!
//! A `former` line names a package a step replaced or removed, with its architecture and its
//! install reason. A transaction that undoes another has an `undoes <id>` line after `command`.
//!
//! A `set-before <checksum>` line identifies the packages that were installed before the transaction.
//!
//! A `destroyed <path>` line names a file that the transaction destroyed and no package holds. With
//! no path, it says that there is none.
//!
//! A `pacnew-replaced <path>` line names a `.pacnew` that took the place of an earlier one. With no
//! path, it says that there is none.
//!
//! A `marked <name> <reason>` line names a package whose install reason changed outside a transaction.
//! Its block has no line of a step, so a build that does not know the keyword reads an entry that
//! changed no package.
//!
//! There is no file header. A block carries its own format version, so a block written by a
//! future build is skipped without making the rest of the file unreadable. A write that a full disk
//! cuts short can stop inside a line, so [`append`] ends that line before it adds the next block.
//!
//! # Growth
//!
//! Unbounded, exactly as `pacman.log` is. Rotating it is `logrotate`'s job, not piko's.
//! Reading is bounded regardless: `read_last` works from the end of the file and never takes
//! in more than it was asked for.

use std::{
    io::{Read as _, Seek as _, Write as _},
    path::{Path, PathBuf},
};

use super::{Action, Entry, Former, LocalZone, Marked, Outcome, time_fmt};

/// The history's file name, inside the database path.
pub(crate) const HISTORY_FILE: &str = "piko-history";

/// The block format version this build writes.
const VERSION: u32 = 1;

/// Mode the history file is created with. It is world-readable, like `pacman.log`: knowing
/// what was installed is not a privilege.
const FILE_MODE: u32 = 0o644;

/// How much of the file's tail [`read_last`] reads by default.
///
/// A block runs to a few hundred bytes. So this covers thousands of transactions, while keeping
/// the read bounded the way every other read in piko is.
pub(crate) const DEFAULT_TAIL_BYTES: u64 = 8 * 1024 * 1024;

/// The history file inside `dbpath`.
#[must_use]
pub fn path(dbpath: &Path) -> PathBuf {
    dbpath.join(HISTORY_FILE)
}

/// Appends one transaction's block.
///
/// The whole block is built in memory and written with a single `write_all` onto an `O_APPEND`
/// file. So a concurrent writer cannot interleave with it. The write is followed by
/// `sync_data`. This is the record that outlives the journal. A history that loses the last
/// transaction to a power cut is a history nobody can trust.
///
/// # Errors
///
/// [`std::io::Error`] if the file cannot be opened, written, or flushed.
pub fn append(path: &Path, entry: &Entry, zone: LocalZone) -> std::io::Result<()> {
    let mut file = super::open_for_append(path, FILE_MODE)?;
    let mut block = self::render(entry, zone);
    if self::ends_inside_a_line(path)? {
        // The `txn` line would continue the cut line, and this block would join the cut one.
        block.insert(0, '\n');
    }
    file.write_all(block.as_bytes())?;
    file.sync_data()
}

/// Whether the last byte of the file at `path` is not a line feed.
fn ends_inside_a_line(path: &Path) -> std::io::Result<bool> {
    let mut file = super::open_for_reading(path)?;
    let Some(last) = file.metadata()?.len().checked_sub(1) else { return Ok(false) };
    file.seek(std::io::SeekFrom::Start(last))?;
    let mut byte = [0_u8; 1];
    file.read_exact(&mut byte)?;
    Ok(byte != *b"\n")
}

/// Renders one block.
#[must_use]
pub fn render(entry: &Entry, zone: LocalZone) -> String {
    let mut block = String::new();
    block.push_str(&format!(
        "txn {VERSION} {} {}\n",
        entry.id,
        time_fmt::render(entry.started, zone)
    ));
    block.push_str(&format!("root {}\n", entry.root.display()));
    block.push_str(&format!("dbpath {}\n", entry.dbpath.display()));
    if let Some(command) = &entry.command {
        // A command line is one line. A newline inside it would forge a block line, so it is
        // flattened rather than trusted. The journal writes one intent per line and parses
        // nothing else, for the same reason.
        block.push_str(&format!("command {}\n", self::one_line(command)));
    }
    if let Some(id) = &entry.undoes {
        block.push_str(&format!("undoes {}\n", self::one_line(id)));
    }
    if let Some(checksum) = &entry.set_before {
        block.push_str(&format!("set-before {checksum}\n"));
    }
    for action in &entry.actions {
        block.push_str(&action.store_line());
        block.push('\n');
    }
    for former in &entry.former {
        block.push_str(&former.store_line());
        block.push('\n');
    }
    for marked in &entry.marked {
        block.push_str(&marked.store_line());
        block.push('\n');
    }
    match entry.destroyed.as_deref() {
        // Says that nothing was, which a block without the line does not.
        Some([]) => block.push_str("destroyed\n"),
        destroyed => {
            for path in destroyed.unwrap_or_default() {
                block.push_str(&format!("destroyed {}\n", self::one_line(&path.to_string_lossy())));
            }
        }
    }
    for pacnew in &entry.pacnew {
        block.push_str(&format!("pacnew {}\n", self::one_line(&pacnew.to_string_lossy())));
    }
    match entry.pacnew_replaced.as_deref() {
        Some([]) => block.push_str("pacnew-replaced\n"),
        replaced => {
            for path in replaced.unwrap_or_default() {
                let path = self::one_line(&path.to_string_lossy());
                block.push_str(&format!("pacnew-replaced {path}\n"));
            }
        }
    }
    for pacsave in &entry.pacsave {
        block.push_str(&format!("pacsave {}\n", self::one_line(&pacsave.to_string_lossy())));
    }
    for hook in &entry.hooks {
        block.push_str(&format!("hook {}\n", self::one_line(hook)));
    }
    let finished = entry.finished.unwrap_or(entry.started);
    match &entry.outcome {
        Outcome::Failed { reason } => block.push_str(&format!(
            "end failed {} {}\n",
            time_fmt::render(finished, zone),
            self::one_line(reason)
        )),
        outcome => block.push_str(&format!(
            "end {} {}\n",
            outcome.as_str(),
            time_fmt::render(finished, zone)
        )),
    }
    block
}

/// Reads the last `limit` transactions, newest last.
///
/// Reads at most `tail_bytes` from the end of the file, so the cost does not depend on the file's
/// total size. Every *whole* block inside that window is returned. A block whose `txn` header is
/// outside it is dropped.
///
/// A missing file is an empty history, not an error: nothing has been recorded yet.
///
/// # Errors
///
/// [`std::io::Error`] if the file exists but cannot be read.
pub(crate) fn read_last(path: &Path, limit: usize, tail_bytes: u64) -> std::io::Result<Vec<Entry>> {
    let mut file = match super::open_for_reading(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };

    let length = file.metadata()?.len();
    let from = length.saturating_sub(tail_bytes);
    let partial = from > 0;
    // One byte earlier than asked, so the buffer carries the newline that ends the line before
    // it. That byte tells a seek landing mid-line from one landing exactly on a boundary. It
    // makes the first line either a real fragment or empty, so `after_first_line` is right in
    // both cases without a second rule.
    let (start, span) = if partial {
        (from.saturating_sub(1), tail_bytes.saturating_add(1))
    } else {
        (from, tail_bytes)
    };
    file.seek(std::io::SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    (&mut file).take(span).read_to_end(&mut bytes)?;
    // A seek lands mid-character as readily as mid-line. The bytes are decoded leniently, so
    // the damage stays inside the one line `after_first_line` then drops.
    let decoded = String::from_utf8_lossy(&bytes);
    let text = if partial { self::after_first_line(&decoded) } else { &decoded };

    let mut entries = self::parse(text);
    if entries.len() > limit {
        entries.drain(..entries.len().saturating_sub(limit));
    }
    Ok(entries)
}

/// `text` without its first line, for a read that began part-way through the file.
///
/// A tail read starts at a byte offset. Its first line is the tail of a line this read did not
/// see the start of. Dropping exactly that much makes every line after it a whole line. Every
/// `txn` line is then a real block header, rather than something that happens to read as one.
/// What remains of the block the seek landed inside carries no `txn` header, so [`parse`]
/// discards it for having no block open.
///
/// Trim by line, not by block. Trimming by block drops the fragment *plus* the first whole
/// transaction after it.
///
/// The caller includes the byte before its window. A seek that landed exactly on a line
/// boundary therefore presents an empty first line here, and loses nothing.
fn after_first_line(text: &str) -> &str {
    match text.find('\n') {
        Some(at) => text.get(at.saturating_add(1)..).unwrap_or_default(),
        // One line and no newline: all of it is the fragment.
        None => "",
    }
}

/// Parses every complete block in `text`, oldest first.
///
/// Lines before the first `txn` belong to a block whose header `text` does not carry. They are
/// dropped. A caller reading from part-way through a file trims the partial first *line* before
/// calling this. `read_last` does that for its own tail read.
#[must_use]
pub fn parse(text: &str) -> Vec<Entry> {
    let mut entries = Vec::new();
    let mut current: Option<Entry> = None;
    let mut version_understood = false;

    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("txn ") {
            // A `txn` line always starts a block, even if the previous one had no `end`. A
            // block cut short by a full disk must not swallow the one written after it.
            entries.extend(current.take().filter(|_| version_understood));
            match self::parse_header(rest) {
                Some((id, started)) => {
                    version_understood = true;
                    current = Some(Entry {
                        id,
                        started,
                        finished: None,
                        root: PathBuf::new(),
                        dbpath: PathBuf::new(),
                        command: None,
                        undoes: None,
                        set_before: None,
                        actions: Vec::new(),
                        former: Vec::new(),
                        marked: Vec::new(),
                        destroyed: None,
                        pacnew: Vec::new(),
                        pacnew_replaced: None,
                        pacsave: Vec::new(),
                        hooks: Vec::new(),
                        outcome: Outcome::Interrupted,
                    });
                }
                // A version this build does not understand, or a header it cannot read. The
                // block's own lines are then meaningless to it, so they are skipped until the
                // next `txn`.
                None => version_understood = false,
            }
            continue;
        }

        let Some(entry) = current.as_mut() else { continue };
        if !version_understood {
            continue;
        }
        self::apply(entry, line);
    }

    entries.extend(current.filter(|_| version_understood));
    entries
}

/// Reads `<version> <id> <timestamp>`.
fn parse_header(rest: &str) -> Option<(String, i64)> {
    let mut fields = rest.split_whitespace();
    let version: u32 = fields.next()?.parse().ok()?;
    if version != VERSION {
        return None;
    }
    let id = fields.next()?.to_owned();
    let started = time_fmt::parse(fields.next()?)?;
    Some((id, started))
}

/// Applies one line of a block to the entry it belongs to.
///
/// An unknown keyword is ignored, matching `journal::parse`. A history file written by a
/// future build carries lines this one has no field for. The transaction it describes is still
/// worth reporting.
fn apply(entry: &mut Entry, line: &str) {
    let (keyword, value) = line.split_once(' ').unwrap_or((line, ""));
    match keyword {
        "root" => entry.root = PathBuf::from(value),
        "dbpath" => entry.dbpath = PathBuf::from(value),
        "command" => entry.command = Some(value.to_owned()),
        "undoes" => entry.undoes = Some(value.to_owned()),
        "set-before" => entry.set_before = value.parse().ok(),
        "former" => entry.former.extend(Former::parse_store_line(line)),
        "marked" => entry.marked.extend(Marked::parse_store_line(line)),
        "destroyed" => {
            let destroyed = entry.destroyed.get_or_insert_default();
            if !value.is_empty() {
                destroyed.push(PathBuf::from(value));
            }
        }
        "pacnew" => entry.pacnew.push(PathBuf::from(value)),
        "pacnew-replaced" => {
            let replaced = entry.pacnew_replaced.get_or_insert_default();
            if !value.is_empty() {
                replaced.push(PathBuf::from(value));
            }
        }
        "pacsave" => entry.pacsave.push(PathBuf::from(value)),
        "hook" => entry.hooks.push(value.to_owned()),
        "end" => self::apply_end(entry, value),
        _ => {
            if let Some(action) = Action::parse_store_line(line) {
                entry.actions.push(action);
            }
        }
    }
}

/// Applies an `end <outcome> <timestamp> [reason]` line.
fn apply_end(entry: &mut Entry, value: &str) {
    let mut fields = value.splitn(3, ' ');
    let outcome = fields.next().unwrap_or_default();
    entry.finished = fields.next().and_then(time_fmt::parse);
    entry.outcome = match outcome {
        "completed" => Outcome::Completed,
        "cancelled" => Outcome::Cancelled,
        "failed" => {
            Outcome::Failed { reason: fields.next().unwrap_or("the transaction failed").to_owned() }
        }
        _ => Outcome::Interrupted,
    };
}

/// Flattens `text` to one line, so no value can forge a block line.
fn one_line(text: &str) -> String {
    text.replace(['\n', '\r'], " ")
}

#[cfg(test)]
#[expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failing assertion in a test should abort it loudly"
)]
mod tests {
    use super::*;

    fn sample() -> Entry {
        Entry {
            id: "1757000000-42".to_owned(),
            started: 1_757_000_000,
            finished: Some(1_757_000_007),
            root: PathBuf::from("/"),
            dbpath: PathBuf::from("/var/lib/pacman"),
            command: Some("piko install foo".to_owned()),
            undoes: Some("1756999999-41".to_owned()),
            set_before: Some(super::super::set_checksum(["bar-2.0-1", "baz-1.2-1"])),
            actions: vec![
                Action::Installed { name: "foo".to_owned(), version: "1.0.0-1".to_owned() },
                Action::Upgraded {
                    name: "bar".to_owned(),
                    from: "2.0-1".to_owned(),
                    to: "3.0-1".to_owned(),
                },
                Action::Removed { name: "baz".to_owned(), version: "1.2-1".to_owned() },
            ],
            former: vec![
                Former {
                    entry: piko_db::EntryName::parse("bar-2.0-1").unwrap(),
                    architecture: "x86_64".parse().unwrap(),
                    reason: alpm_types::PackageInstallReason::Depend,
                },
                Former {
                    entry: piko_db::EntryName::parse("baz-1.2-1").unwrap(),
                    architecture: "any".parse().unwrap(),
                    reason: alpm_types::PackageInstallReason::Explicit,
                },
            ],
            marked: vec![Marked {
                name: "qux".to_owned(),
                reason: alpm_types::PackageInstallReason::Explicit,
            }],
            destroyed: Some(vec![PathBuf::from("etc/foo.conf")]),
            pacnew: vec![PathBuf::from("/etc/foo.conf.pacnew")],
            pacnew_replaced: Some(vec![PathBuf::from("/etc/foo.conf.pacnew")]),
            pacsave: vec![PathBuf::from("/etc/baz.conf.pacsave")],
            hooks: vec!["30-foo.hook".to_owned()],
            outcome: Outcome::Completed,
        }
    }

    #[test]
    fn an_entry_round_trips() {
        let entry = sample();
        let text = render(&entry, LocalZone::UTC);
        assert_eq!(parse(&text), vec![entry]);
    }

    #[test]
    fn a_failed_entry_keeps_its_reason() {
        let entry = Entry {
            outcome: Outcome::Failed { reason: "the hook 30-foo.hook refused it".to_owned() },
            ..sample()
        };
        let text = render(&entry, LocalZone::UTC);
        assert_eq!(parse(&text), vec![entry]);
    }

    /// A cancellation must not read back as an interruption. The two mean different things:
    /// the user asked for one, and the other is what a record with no ending looks like.
    #[test]
    fn a_cancelled_entry_round_trips() {
        let entry = Entry { outcome: Outcome::Cancelled, ..sample() };
        let text = render(&entry, LocalZone::UTC);
        assert!(text.contains("end cancelled "), "{text}");
        assert_eq!(parse(&text), vec![entry]);
    }

    /// A `command` holding a newline must not be able to forge an `end` line. Otherwise a
    /// failed transaction could be made to read as a completed one.
    #[test]
    fn a_value_cannot_forge_a_block_line() {
        let entry = Entry {
            command: Some("piko install foo\nend completed 1970-01-01T00:00:00+0000".to_owned()),
            outcome: Outcome::Failed { reason: "it failed".to_owned() },
            ..sample()
        };
        let parsed = parse(&render(&entry, LocalZone::UTC));
        assert!(matches!(parsed.first().map(|e| e.outcome.clone()), Some(Outcome::Failed { .. })));
    }

    #[test]
    fn appending_keeps_every_block() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join(HISTORY_FILE);
        for index in 0..3_i64 {
            let entry = Entry { started: 1_757_000_000 + index, ..sample() };
            append(&path, &entry, LocalZone::UTC).unwrap();
        }
        assert_eq!(read_last(&path, 10, DEFAULT_TAIL_BYTES).unwrap().len(), 3);
    }

    #[test]
    fn reading_a_missing_file_is_an_empty_history() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        assert!(
            read_last(&dir.path().join(HISTORY_FILE), 10, DEFAULT_TAIL_BYTES).unwrap().is_empty()
        );
    }

    /// The newest transactions are the ones worth showing, so a limit must drop the oldest.
    #[test]
    fn a_limit_keeps_the_newest() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join(HISTORY_FILE);
        for index in 0..5_i64 {
            let entry =
                Entry { id: format!("id-{index}"), started: 1_757_000_000 + index, ..sample() };
            append(&path, &entry, LocalZone::UTC).unwrap();
        }
        let entries = read_last(&path, 2, DEFAULT_TAIL_BYTES).unwrap();
        assert_eq!(
            entries.iter().map(|e| e.id.clone()).collect::<Vec<_>>(),
            vec!["id-3".to_owned(), "id-4".to_owned()]
        );
    }

    /// Writes four blocks of equal width and returns the file and one block's size.
    ///
    /// Equal width is what lets a test name a byte offset and know which block it falls in.
    /// Each block differs only in an id of the same length and a timestamp of the same length.
    fn four_blocks() -> (tempfile::TempDir, PathBuf, u64) {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join(HISTORY_FILE);
        for index in 0..4_i64 {
            let started = 1_757_000_000_i64.saturating_add(index);
            let entry = Entry { id: format!("id-{index}"), started, ..sample() };
            append(&path, &entry, LocalZone::UTC).unwrap();
        }
        let whole = std::fs::metadata(&path).unwrap().len();
        assert_eq!(whole % 4, 0, "the four blocks are not of equal width");
        (dir, path, whole / 4)
    }

    fn ids(entries: &[Entry]) -> Vec<String> {
        entries.iter().map(|entry| entry.id.clone()).collect()
    }

    /// A tail read lands wherever the byte count puts it. The block it lands inside is
    /// incomplete, and reporting half a transaction is worse than reporting one fewer.
    ///
    /// *One* fewer. Every whole block inside the window still comes back. A trim by block also
    /// drops the first complete transaction after the fragment. That transaction then goes
    /// silently missing from `piko history`, once the file outgrows the window.
    #[test]
    fn a_partial_leading_block_is_dropped_and_no_whole_block_with_it() {
        let (_dir, path, block) = four_blocks();
        // Seven bytes into `id-1`'s tail: two whole blocks, and part of a third.
        let entries = read_last(&path, 10, block * 2 + 7).unwrap();

        assert_eq!(ids(&entries), vec!["id-2".to_owned(), "id-3".to_owned()]);
        for entry in &entries {
            assert_eq!(entry.root, PathBuf::from("/"), "a partial block reached the reader");
        }
    }

    /// A window starting exactly on a block boundary has no fragment to drop. It must keep
    /// every block it covers.
    #[test]
    fn a_window_landing_on_a_boundary_loses_nothing() {
        let (_dir, path, block) = four_blocks();
        let entries = read_last(&path, 10, block * 2).unwrap();

        assert_eq!(ids(&entries), vec!["id-2".to_owned(), "id-3".to_owned()]);
    }

    /// A power cut mid-append leaves a block with no `end`. The next transaction appends after
    /// it, and both must be readable.
    #[test]
    fn a_truncated_block_does_not_swallow_the_next_one() {
        let text = format!(
            "txn 1 first 1970-01-01T00:00:00+0000\nroot /\ninstalled foo 1.0.0-1\n{}",
            render(&sample(), LocalZone::UTC)
        );
        let entries = parse(&text);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries.first().map(|e| e.outcome.clone()), Some(Outcome::Interrupted));
        assert_eq!(entries.get(1).map(|e| e.outcome.clone()), Some(Outcome::Completed));
    }

    /// A full disk cuts a write anywhere, and so inside a line too. The next block starts on a line of
    /// its own, and keeps its actions and its id.
    #[test]
    fn a_block_cut_inside_a_line_does_not_take_the_next_one() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join(HISTORY_FILE);
        let cut = Entry { id: "cut".to_owned(), ..sample() };
        let block = render(&cut, LocalZone::UTC);
        let inside = block.find("installed foo").unwrap() + "installed f".len();
        std::fs::write(&path, block.get(..inside).unwrap()).unwrap();

        append(&path, &sample(), LocalZone::UTC).unwrap();
        append(&path, &sample(), LocalZone::UTC).unwrap();

        let entries = read_last(&path, 10, DEFAULT_TAIL_BYTES).unwrap();
        assert_eq!(ids(&entries), ["cut", "1757000000-42", "1757000000-42"]);
        assert_eq!(entries.first().unwrap().outcome, Outcome::Interrupted);
        assert!(entries.first().unwrap().actions.is_empty());
        assert_eq!(entries.get(1), Some(&sample()));
        assert!(!std::fs::read_to_string(&path).unwrap().contains("\n\n"));
    }

    /// A block from a future build is skipped whole. Its lines must not be attributed to the
    /// block before it, which would report actions that transaction never took.
    #[test]
    fn a_block_of_an_unknown_version_is_skipped_whole() {
        let text = format!(
            "{}txn 99 future 1970-01-01T00:00:00+0000\ninstalled ghost 9.9-9\nend completed \
             1970-01-01T00:00:00+0000\n",
            render(&sample(), LocalZone::UTC)
        );
        let entries = parse(&text);
        assert_eq!(entries.len(), 1);
        let names: Vec<&str> =
            entries.first().expect("one entry").actions.iter().map(Action::name).collect();
        assert!(!names.contains(&"ghost"), "{names:?}");
    }

    #[test]
    fn an_unknown_keyword_is_ignored() {
        let text = "txn 1 x 1970-01-01T00:00:00+0000\nroot /\nsomething new\nend completed \
                    1970-01-01T00:00:00+0000\n";
        assert_eq!(parse(text).len(), 1);
    }

    /// A block of an older build says nothing about destroyed files. One of this build says so
    /// when there is none, and an undo then has nothing to warn about.
    #[test]
    fn no_destroyed_file_differs_from_an_unknown_answer() {
        for destroyed in [None, Some(Vec::new())] {
            let entry = Entry { destroyed, ..sample() };
            let read = parse(&render(&entry, LocalZone::default()));
            assert_eq!(read.first().unwrap().destroyed, entry.destroyed);
        }
    }

    /// The same difference, for a `.pacnew` that took the place of another.
    #[test]
    fn no_replaced_pacnew_differs_from_an_unknown_answer() {
        for pacnew_replaced in [None, Some(Vec::new())] {
            let entry = Entry { pacnew_replaced, ..sample() };
            let read = parse(&render(&entry, LocalZone::default()));
            assert_eq!(read.first().unwrap().pacnew_replaced, entry.pacnew_replaced);
        }
    }
}
