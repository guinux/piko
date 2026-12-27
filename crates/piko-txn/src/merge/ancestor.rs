//! The version of a package that a file of the user descends from.
//!
//! A three-way merge needs the file as the package shipped it when the user started to edit it.
//! The two files of a pair do not say which version that is, and neither does the installed version.
//! The transactions do:
//!
//! - **A `.pacnew`** appears when an upgrade ships a change of a file that the user changed too. The
//!   user's file descends from the version that this upgrade replaced. A later upgrade that does not
//!   change the file leaves the `.pacnew` as it is. One that changes the file writes a new
//!   `.pacnew` over it, and the user's file still descends from the version before the first one.
//! - **A `.pacsave`** holds what the user had when a transaction replaced or removed the package. It
//!   descends from the version that left.
//!
//! # No guess
//!
//! A base that is newer than the true one loses changes: what the package changed before that base
//! then looks like a change of the user, and the merge undoes it with no conflict. So [`ancestor`]
//! answers `None` when the records leave a doubt:
//!
//! - The records do not lead to the installed version, so a transaction is missing from them.
//! - Two transactions wrote the `.pacnew`, and the later record does not say whether the first
//!   `.pacnew` was still there. The log of pacman never says it.
//!
//! A `.pacnew` that the records name once is the first one: the log starts with the system.
//!
//! The log of a system can hold a transaction into another root, when both have the same `LogFile`.
//! Each database has its own history store, so a transaction of piko that is in the log alone was
//! not one of this database. It is skipped, and the versions around it must still follow each other.

use std::path::{Path, PathBuf};

use alpm_types::FullVersion;

use super::{Pending, PendingKind, base::normalise};
use crate::history::{Action, CALLER, Record};

/// The version of [`Pending::package`] that the user's file of `pending` descends from.
///
/// `records` is the whole history, oldest first, as [`crate::history::read`] returns it for a
/// default [`crate::history::Query`]. `root` is where the package is installed: the log names a file
/// by its absolute path.
pub(super) fn ancestor(pending: &Pending, root: &Path, records: &[Record]) -> Option<FullVersion> {
    let real_root = std::fs::canonicalize(root).ok();
    let names = |paths: &[PathBuf]| {
        paths.iter().any(|path| {
            let relative = [Some(root), real_root.as_deref()]
                .into_iter()
                .flatten()
                .find_map(|root| path.strip_prefix(root).ok());
            self::normalise(relative.unwrap_or(path)) == self::normalise(&pending.pacfile)
        })
    };

    let mut version = Some(pending.installed_version.to_string());
    // The answer, unless an older record names the file too.
    let mut found: Option<String> = None;
    let elsewhere = |record: &&Record| record.tool == CALLER && !record.detailed;
    for record in records.iter().rev().filter(|record| !elsewhere(record)) {
        let of_package = |action: &&Action| action.name() == pending.package.as_ref();
        for action in record.actions.iter().rev().filter(of_package) {
            let (before, after) = self::versions(action);
            if after != version.as_deref() {
                return None;
            }
            version = before.map(str::to_owned);
        }

        let (left, over_another) = match pending.kind {
            PendingKind::Pacnew => {
                (names(&record.pacnew), record.pacnew_replaced.as_deref().map(names))
            }
            // An earlier `.pacsave` is renamed first, never written over.
            PendingKind::Pacsave => (names(&record.pacsave), Some(false)),
            PendingKind::NumberedPacsave(_) => return None,
        };
        if !left {
            continue;
        }
        if found.is_some() {
            return None;
        }
        // No version was installed before: the file was there, and no package had shipped it.
        let before = version.clone()?;
        match over_another {
            Some(false) => return before.parse().ok(),
            Some(true) => {}
            None => found = Some(before),
        }
    }
    found?.parse().ok()
}

/// The version `action` found installed, and the one it left installed.
fn versions(action: &Action) -> (Option<&str>, Option<&str>) {
    let version = Some(action.version());
    match action {
        Action::Installed { .. } => (None, version),
        Action::Upgraded { .. } | Action::Downgraded { .. } => (action.previous(), version),
        Action::Reinstalled { .. } => (version, version),
        Action::Removed { .. } => (version, None),
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;
    use crate::history::{LocalZone, pacman_log, store};
    use crate::merge::Verdict;

    fn pending(kind: PendingKind, installed: &str) -> Pending {
        Pending {
            pacfile: PathBuf::from(format!("etc/foo.conf{}", kind.suffix())),
            target: PathBuf::from("etc/foo.conf"),
            kind,
            package: "foo".parse().unwrap(),
            installed_version: installed.parse().unwrap(),
            verdict: Verdict::Differs,
        }
    }

    /// The records of the store that holds one block for each of `blocks`, given by its lines.
    fn stored(blocks: &[&str]) -> Vec<Record> {
        let text: String = (1000_i64..)
            .zip(blocks)
            .map(|(index, lines)| {
                let at = crate::history::render_timestamp(index, LocalZone::UTC);
                format!("txn 1 {index}-1 {at}\nroot /\ndbpath /db\n{lines}\nend completed {at}\n")
            })
            .collect();
        store::parse(&text).into_iter().map(Record::from).collect()
    }

    fn found(kind: PendingKind, installed: &str, records: &[Record]) -> Option<String> {
        ancestor(&pending(kind, installed), Path::new("/"), records)
            .map(|version| version.to_string())
    }

    const PACNEW: &str = "pacnew etc/foo.conf.pacnew";
    const NEW: &str = "pacnew etc/foo.conf.pacnew\npacnew-replaced";
    const OVER: &str = "pacnew etc/foo.conf.pacnew\npacnew-replaced etc/foo.conf.pacnew";

    /// The user's file does not change with an upgrade that leaves the `.pacnew` alone, so the
    /// version before the installed one is not where it comes from.
    #[test]
    fn a_pacnew_is_dated_by_the_upgrade_that_wrote_it() {
        for wrote in [PACNEW, NEW] {
            let records = stored(&[
                "installed foo 1.0-1",
                &format!("upgraded foo 1.0-1 3.0-1\n{wrote}"),
                "upgraded foo 3.0-1 4.0-1\npacnew-replaced",
                "installed bar 1.0-1\npacnew-replaced",
            ]);
            assert_eq!(found(PendingKind::Pacnew, "4.0-1", &records).as_deref(), Some("1.0-1"));
        }
    }

    /// A `.pacnew` written over an earlier one leads back to the first. One written after the user
    /// merged the earlier one does not.
    #[test]
    fn a_pacnew_written_over_another_leads_back_to_the_first() {
        let first = format!("upgraded foo 1.0-1 2.0-1\n{NEW}");
        for (wrote, expected) in [(OVER, "1.0-1"), (NEW, "2.0-1")] {
            let records = stored(&[&first, &format!("upgraded foo 2.0-1 3.0-1\n{wrote}")]);
            assert_eq!(found(PendingKind::Pacnew, "3.0-1", &records).as_deref(), Some(expected));
        }
        // The first one is in no record.
        let records = stored(&[&format!("upgraded foo 2.0-1 3.0-1\n{OVER}")]);
        assert_eq!(found(PendingKind::Pacnew, "3.0-1", &records), None);
    }

    /// The log of pacman does not say whether the user merged the first `.pacnew`.
    #[test]
    fn two_pacnews_with_no_word_on_the_first_leave_a_doubt() {
        let records = stored(&[
            &format!("upgraded foo 1.0-1 2.0-1\n{PACNEW}"),
            &format!("upgraded foo 2.0-1 3.0-1\n{PACNEW}"),
        ]);
        assert_eq!(found(PendingKind::Pacnew, "3.0-1", &records), None);
    }

    /// A downgrade writes a `.pacnew` too, and the user's file then descends from the newer version.
    #[test]
    fn a_pacnew_of_a_downgrade_descends_from_the_newer_version() {
        let records = stored(&[&format!("downgraded foo 3.0-1 2.0-1\n{NEW}")]);
        assert_eq!(found(PendingKind::Pacnew, "2.0-1", &records).as_deref(), Some("3.0-1"));
    }

    /// A transaction that is in no record can have written the `.pacnew`.
    #[test]
    fn records_that_do_not_lead_to_the_installed_version_say_nothing() {
        let wrote = format!("upgraded foo 1.0-1 2.0-1\n{NEW}");
        assert_eq!(found(PendingKind::Pacnew, "3.0-1", &stored(&[&wrote])), None);
        let gap = stored(&[&wrote, "upgraded foo 2.5-1 3.0-1\npacnew-replaced"]);
        assert_eq!(found(PendingKind::Pacnew, "3.0-1", &gap), None);
        assert_eq!(found(PendingKind::Pacnew, "2.0-1", &[]), None);
    }

    /// A file that no package had shipped descends from none.
    #[test]
    fn a_pacnew_of_a_first_install_has_no_ancestor() {
        let records = stored(&[&format!("installed foo 1.0-1\n{NEW}")]);
        assert_eq!(found(PendingKind::Pacnew, "1.0-1", &records), None);
    }

    /// A `.pacsave` holds what the user had under the version that left.
    #[test]
    fn a_pacsave_is_dated_by_the_removal_that_wrote_it() {
        let records = stored(&[
            "removed foo 1.0-1\npacsave etc/foo.conf.pacsave",
            "installed foo 1.0-1",
            "removed foo 1.0-1\npacsave etc/foo.conf.pacsave",
            "installed foo 4.0-1",
            "upgraded foo 4.0-1 5.0-1",
        ]);
        assert_eq!(found(PendingKind::Pacsave, "5.0-1", &records).as_deref(), Some("1.0-1"));
        assert_eq!(found(PendingKind::NumberedPacsave(1), "5.0-1", &records), None);
    }

    /// The records of the transactions `log` holds, with no store.
    fn logged(log: &str) -> Vec<Record> {
        let lines: Vec<_> = log.lines().filter_map(pacman_log::Line::parse).collect();
        let query = crate::history::Query::default();
        crate::history::merge(pacman_log::sessions(&lines), Vec::new(), &query)
    }

    /// piko installed the package into another root, and both roots have one `LogFile`. pacman runs
    /// on this system alone here, so its transactions are never skipped.
    #[test]
    fn a_transaction_of_piko_into_another_root_is_skipped() {
        let session = |tool: &str, step: &str| {
            format!(
                "[2026-09-03T16:19:48+0200] [{tool}] transaction started\n\
                 [2026-09-03T16:19:49+0200] [{tool}] {step}\n\
                 [2026-09-03T16:19:50+0200] [{tool}] transaction completed\n"
            )
        };
        let upgrade = session(
            "ALPM",
            "warning: /etc/foo.conf installed as /etc/foo.conf.pacnew\n\
             [2026-09-03T16:19:49+0200] [ALPM] upgraded foo (1.0-1 -> 2.0-1)",
        );
        let elsewhere = |tool| upgrade.clone() + &session(tool, "installed foo (2.0-1)");

        let records = logged(&elsewhere(CALLER));
        assert_eq!(records.len(), 2);
        assert_eq!(found(PendingKind::Pacnew, "2.0-1", &records).as_deref(), Some("1.0-1"));
        assert_eq!(found(PendingKind::Pacnew, "2.0-1", &logged(&elsewhere("ALPM"))), None);
    }

    /// A transaction of pacman is in the log alone, which names a file with its root.
    #[test]
    fn a_transaction_of_pacman_dates_a_pacnew() {
        let log = "[2026-09-03T16:19:48+0200] [ALPM] transaction started\n\
            [2026-09-03T16:19:49+0200] [ALPM] warning: /mnt/etc/foo.conf installed as /mnt/etc/foo.conf.pacnew\n\
            [2026-09-03T16:19:49+0200] [ALPM] upgraded foo (1.0-1 -> 2.0-1)\n\
            [2026-09-03T16:19:50+0200] [ALPM] transaction completed\n";
        let pending = pending(PendingKind::Pacnew, "2.0-1");
        let dated = ancestor(&pending, Path::new("/mnt"), &logged(log));
        assert_eq!(dated.unwrap().to_string(), "1.0-1");
    }
}
