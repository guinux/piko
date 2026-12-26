//! `<dbpath>/piko-sync`: when piko last checked each repository database, and what it found.
//!
//! libalpm keeps no such record. The modification time of a database is the server's
//! `Last-Modified`, which piko stamps on the file as libalpm does, and a database a refresh
//! found up to date is not written at all. So nothing on disk says when a database was last
//! checked, or that the last check failed. This file says it, for the refreshes piko runs.
//! pacman's and pamac's refreshes do not write it: `pacman.log` dates those (see
//! [`super::pacman_log::last_refresh`]).
//!
//! # Format
//!
//! One `key = value` line per database file, read by `piko_db::meta::kv`: the file name, then
//! the time of the refresh that checked it and what that check found.
//!
//! ```text
//! core.db = 2026-12-10T07:09:58+0100 up-to-date
//! extra.db = 2026-12-10T07:09:58+0100 updated
//! multilib.db = 2026-12-10T07:09:58+0100 failed
//! ```
//!
//! A refresh replaces the lines of the databases it checked, and keeps the others: a refresh of
//! one repository says nothing about the rest. The file is replaced whole, through
//! `piko_db_write::AtomicFile`, while the refresh holds `db.lck`.

use std::{
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
};

use super::{LocalZone, time_fmt};

/// The record's file name, inside the database path.
const SYNC_FILE: &str = "piko-sync";

/// The most of the record [`read`] takes in. A line runs to about 50 bytes, so this holds
/// thousands of databases.
const MAX_BYTES: u64 = 256 * 1024;

/// What one check of a database found.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Checked {
    /// A newer database was downloaded, and replaced the one in place.
    Updated,
    /// The database in place is the newest a server has.
    UpToDate,
    /// The servers offered only older databases, and the one in place was kept.
    Kept,
    /// The database could not be refreshed. The one in place, if any, was kept.
    Failed,
}

impl Checked {
    /// The word the record writes.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Updated => "updated",
            Self::UpToDate => "up-to-date",
            Self::Kept => "kept",
            Self::Failed => "failed",
        }
    }

    /// The result a word of the record names.
    #[must_use]
    pub fn parse(word: &str) -> Option<Self> {
        [Self::Updated, Self::UpToDate, Self::Kept, Self::Failed]
            .into_iter()
            .find(|checked| checked.as_str() == word)
    }
}

/// The last check of one database file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Check {
    /// The database file: `core.db`, `core.files`.
    pub file: String,
    /// When the refresh that checked it started, in epoch seconds.
    pub at: i64,
    /// What the check found.
    pub result: Checked,
}

/// The record inside `dbpath`.
#[must_use]
pub fn path(dbpath: &Path) -> PathBuf {
    dbpath.join(SYNC_FILE)
}

/// Reads the record of `dbpath`, in the order of its lines.
///
/// A line that cannot be read is skipped, one that is not UTF-8 included: a record written by a
/// later build may hold a result this one does not know, and the next [`record`] writes the file
/// again without a damaged line. A missing record is empty: piko has not refreshed this database
/// path yet.
///
/// # Errors
///
/// [`std::io::Error`] if the record exists but cannot be read.
pub fn read(dbpath: &Path) -> std::io::Result<Vec<Check>> {
    let file = match super::open_for_reading(&self::path(dbpath)) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES).read_to_end(&mut bytes)?;
    let lines: Vec<&str> = bytes
        .split(|byte| *byte == b'\n')
        .filter_map(|line| std::str::from_utf8(line).ok())
        .collect();
    Ok(self::parse(&lines.join("\n")))
}

/// The checks `text` records, in the order of its lines.
fn parse(text: &str) -> Vec<Check> {
    piko_db::meta::kv::Pairs::new(text)
        .filter_map(|pair| {
            let (stamp, word) = pair.value.split_once(' ')?;
            Some(Check {
                file: pair.key.to_owned(),
                at: time_fmt::parse(stamp)?,
                result: Checked::parse(word.trim())?,
            })
        })
        .collect()
}

/// Records `checks` in the record of `dbpath`: each replaces the line of its file, and the
/// lines of the other files stay.
///
/// The caller holds `db.lck`, as a refresh does, so no other piko writes the record at the same
/// time.
///
/// # Errors
///
/// [`std::io::Error`] if the record cannot be read or replaced.
pub fn record(dbpath: &Path, checks: &[Check], zone: LocalZone) -> std::io::Result<()> {
    let mut merged = self::read(dbpath)?;
    for check in checks {
        match merged.iter_mut().find(|kept| kept.file == check.file) {
            Some(kept) => kept.clone_from(check),
            None => merged.push(check.clone()),
        }
    }
    let text: String = merged
        .iter()
        // A file name is one word of the configuration. A line break or ` = ` inside it would
        // forge another line, so such a name is not recorded.
        .filter(|check| !check.file.contains(['\n', '\r', '=']))
        .map(|check| {
            format!(
                "{} = {} {}\n",
                check.file,
                time_fmt::render(check.at, zone),
                check.result.as_str()
            )
        })
        .collect();
    let mut file =
        piko_db_write::AtomicFile::create(&self::path(dbpath)).map_err(std::io::Error::other)?;
    file.write_all(text.as_bytes())?;
    file.commit().map_err(std::io::Error::other)
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;

    fn check(file: &str, at: i64, result: Checked) -> Check {
        Check { file: file.to_owned(), at, result }
    }

    #[test]
    fn a_refresh_replaces_the_lines_of_its_databases_and_keeps_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let zone = LocalZone::UTC;
        assert_eq!(read(dir.path()).unwrap(), []);

        let first = [
            check("core.db", 1_000, Checked::UpToDate),
            check("extra.db", 1_000, Checked::Updated),
        ];
        record(dir.path(), &first, zone).unwrap();
        record(dir.path(), &[check("extra.db", 2_000, Checked::Failed)], zone).unwrap();

        assert_eq!(
            read(dir.path()).unwrap(),
            [check("core.db", 1_000, Checked::UpToDate), check("extra.db", 2_000, Checked::Failed)]
        );
    }

    /// The error of a record that cannot be written keeps its causes.
    #[test]
    fn a_record_that_cannot_be_written_says_why() {
        let dir = tempfile::tempdir().unwrap();
        let checks = [check("core.db", 1_000, Checked::UpToDate)];
        let error = record(&dir.path().join("absent"), &checks, LocalZone::UTC).unwrap_err();
        let said = piko_db::with_causes(&error);
        assert!(said.contains("No such file or directory"), "{said}");
    }

    /// A damaged line does not stop the record: the next refresh writes the file without it.
    #[test]
    fn a_line_that_is_not_utf8_goes_with_the_next_refresh() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            path(dir.path()),
            b"core.db = 1970-01-01T00:16:40+0000 up-to-date\n\xff\xfe = damaged\n",
        )
        .unwrap();

        let extra = check("extra.db", 2_000, Checked::Updated);
        record(dir.path(), std::slice::from_ref(&extra), LocalZone::UTC).unwrap();

        assert_eq!(read(dir.path()).unwrap(), [check("core.db", 1_000, Checked::UpToDate), extra]);
        assert!(String::from_utf8(std::fs::read(path(dir.path())).unwrap()).is_ok());
    }

    #[test]
    fn a_line_this_build_cannot_read_is_skipped() {
        let text = "core.db = 1970-01-01T00:16:40+0000 up-to-date\n\
                    extra.db = 1970-01-01T00:16:40+0000 rolled-back\n\
                    garbage\n";
        assert_eq!(parse(text), [check("core.db", 1_000, Checked::UpToDate)]);
    }
}
