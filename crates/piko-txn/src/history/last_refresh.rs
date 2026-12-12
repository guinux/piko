//! When the repository databases were last refreshed, by which tool, and what that refresh
//! could not check.
//!
//! Two records answer, and neither is enough. Every tool writes a `synchronizing package lists`
//! line to the `LogFile`, which dates a refresh but says nothing of its result. piko's own
//! record ([`super::sync`]) holds the result for each database, but only for the refreshes piko
//! runs. The rule that joins them is here, so two frontends cannot date one refresh two ways.

use std::path::Path;

use super::{
    pacman_log::{self, Line},
    sync::{self, Check, Checked},
};

/// The tool name of a refresh that only piko's own record dates.
const PIKO: &str = "piko";

/// The last refresh of the repository databases.
///
/// Its names come from files on disk as they are: a frontend escapes them before it prints
/// them.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct LastRefresh {
    /// When it started, in epoch seconds.
    pub at: i64,
    /// The tool that ran it, in lowercase: `pacman`, `pamac`, `piko`.
    pub tool: String,
    /// The repositories whose package database it could not check, when piko ran it, each once.
    /// Updates from them can be missing. A `.files` archive that failed names no repository: it
    /// holds no version, so it hides no update.
    pub failed: Vec<String>,
}

/// The last refresh that the log at `log_file` and the record inside `dbpath` date.
///
/// `None` when neither dates one. A record that cannot be read counts as one that dates
/// nothing: it only informs, so it fails nothing the user asked for.
#[must_use]
pub fn last_refresh(log_file: &Path, dbpath: &Path) -> Option<LastRefresh> {
    let line = pacman_log::last_refresh(log_file).ok().flatten();
    let checks = sync::read(dbpath).unwrap_or_default();
    self::join(line.as_ref(), &checks)
}

/// The last refresh that the record inside `dbpath` dates, whatever the log says.
///
/// For a directory no log covers, such as the one of [`crate::session::UpdateCheck`].
#[must_use]
pub fn last_recorded_refresh(dbpath: &Path) -> Option<LastRefresh> {
    self::join(None, &sync::read(dbpath).unwrap_or_default())
}

/// Joins the last refresh line of the log and piko's record of each database it checked.
///
/// The later of the two dates the refresh. piko writes both at one time, so a refresh piko ran
/// is the same instant in both. The databases that could not be checked are named only when no
/// other tool refreshed after piko: a later refresh by pacman or pamac may have checked them.
fn join(line: Option<&Line>, checks: &[Check]) -> Option<LastRefresh> {
    let logged = line.and_then(|line| Some((line.timestamp?, line.caller.to_lowercase())));
    let recorded = checks.iter().map(|check| check.at).max();
    let (at, tool) = match (logged, recorded) {
        (Some((logged, _)), Some(recorded)) if recorded > logged => (recorded, PIKO.to_owned()),
        (Some(logged), _) => logged,
        (None, Some(recorded)) => (recorded, PIKO.to_owned()),
        (None, None) => return None,
    };
    let mut failed: Vec<String> = Vec::new();
    for check in checks.iter().filter(|check| check.at == at && check.result == Checked::Failed) {
        // The record names a file, `core.db`; the user knows the repository.
        if let Some(repository) = check.file.strip_suffix(".db")
            && !failed.iter().any(|known| known == repository)
        {
            failed.push(repository.to_owned());
        }
    }
    Some(LastRefresh { at, tool, failed })
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;
    use crate::history::{LocalZone, parse_timestamp};

    const PIKO_AT: &str = "2026-12-10T07:09:58+0100";
    const PAMAC_AT: &str = "2026-12-10T09:00:00+0100";

    fn at(text: &str) -> i64 {
        parse_timestamp(text).unwrap()
    }

    fn checks() -> [Check; 5] {
        let check =
            |file: &str, when: &str, result| Check { file: file.to_owned(), at: at(when), result };
        [
            check("core.db", PIKO_AT, Checked::UpToDate),
            check("core.files", PIKO_AT, Checked::Failed),
            check("extra.db", PIKO_AT, Checked::Failed),
            check("extra.files", PIKO_AT, Checked::Failed),
            check("multilib.db", "2026-12-01T10:00:00+0100", Checked::Failed),
        ]
    }

    #[test]
    fn the_later_record_dates_the_last_refresh_and_names_what_piko_could_not_check() {
        let line = |text: &str| Line::parse(text).unwrap();
        let by_piko = LastRefresh {
            at: at(PIKO_AT),
            tool: "piko".to_owned(),
            // Not `core`, whose `.files` archive alone failed, and not `multilib`, which failed
            // in an earlier refresh.
            failed: vec!["extra".to_owned()],
        };

        // piko's refresh is the last one: the log line and the record name the same instant.
        let logged = line(&format!("[{PIKO_AT}] [PIKO] synchronizing package lists"));
        assert_eq!(join(Some(&logged), &checks()), Some(by_piko.clone()));

        // pamac refreshed after it: pamac dates the refresh, and may have checked extra.db.
        let pamac = line(&format!("[{PAMAC_AT}] [PAMAC] synchronizing package lists"));
        assert_eq!(
            join(Some(&pamac), &checks()),
            Some(LastRefresh { at: at(PAMAC_AT), tool: "pamac".to_owned(), failed: Vec::new() })
        );

        // No line in the log: the record dates piko's refresh.
        assert_eq!(join(None, &checks()), Some(by_piko));
        assert_eq!(join(None, &[]), None);
    }

    /// Both files are read, and one that is missing leaves the other to answer.
    #[test]
    fn a_missing_log_leaves_the_record_to_date_the_refresh() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("pacman.log");
        assert_eq!(last_refresh(&log, dir.path()), None);

        sync::record(dir.path(), &checks(), LocalZone::UTC).unwrap();
        assert_eq!(last_refresh(&log, dir.path()).unwrap().tool, "piko");

        std::fs::write(&log, format!("[{PAMAC_AT}] [PAMAC] synchronizing package lists\n"))
            .unwrap();
        assert_eq!(last_refresh(&log, dir.path()).unwrap().tool, "pamac");
    }
}
