//! Watching the databases of the system: a transaction of any tool changes the available updates,
//! and so does a refresh of the system's repository databases.
//!
//! The dates of two directories are read every few seconds. `inotify` would say it at once, but the
//! kernel gives each user a bounded number of `inotify` instances, which the other programs of a
//! session can use up. The icon would then stay after the upgrade.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::{Duration, SystemTime};

use crate::found::LOCAL_DIR;
use crate::program::Event;

/// The subdirectory of the database path that holds the system's repository databases.
const SYNC_DIR: &str = "sync";

/// The file a transaction holds in the database path while it runs, as libalpm names it.
const LOCK_FILE: &str = "db.lck";

/// The dates of the local database and of the directory of the repository databases.
type Dates = [Option<SystemTime>; 2];

/// Sends [`Event::DatabasesChanged`] once the databases below `dbpath` have changed, and have then
/// stayed the same for `interval` with no transaction under way.
///
/// An install, a removal and an upgrade each add or remove an entry of the local database, and a
/// refresh replaces a file of the repository databases. Each changes the date of its directory,
/// whichever tool runs it. A transaction does it once per package, and `pacman -Syu` refreshes
/// before it downloads, so the event waits until the lock is gone: a comparison in the middle
/// would count updates that the transaction is about to make. The dates are first read before
/// this returns: a change after that is seen.
///
/// # Errors
///
/// When the thread cannot be started.
pub(crate) fn databases(
    dbpath: PathBuf,
    interval: Duration,
    events: Sender<Event>,
) -> std::io::Result<()> {
    let mut changes = Changes::new(dates(&dbpath));
    std::thread::Builder::new().name("piko-databases".to_owned()).spawn(move || {
        loop {
            std::thread::sleep(interval);
            // A lock left by a transaction that crashed stops every later one too, so the user
            // removes it, and the event then comes.
            let locked = std::fs::symlink_metadata(dbpath.join(LOCK_FILE)).is_ok();
            if changes.settled(dates(&dbpath), locked)
                && events.send(Event::DatabasesChanged).is_err()
            {
                return;
            }
        }
    })?;
    Ok(())
}

fn dates(dbpath: &Path) -> Dates {
    [date(&dbpath.join(LOCAL_DIR)), date(&dbpath.join(SYNC_DIR))]
}

fn date(dir: &Path) -> Option<SystemTime> {
    std::fs::metadata(dir).and_then(|metadata| metadata.modified()).ok()
}

/// The dates read one after the other.
#[derive(Debug)]
struct Changes {
    last: Dates,
    /// The dates changed, and no event said so yet.
    pending: bool,
}

impl Changes {
    const fn new(last: Dates) -> Self {
        Self { last, pending: false }
    }

    /// Takes in the next dates, and whether a transaction holds the lock. `true` when an earlier
    /// read was a change, this one is not, and no transaction runs.
    fn settled(&mut self, dates: Dates, locked: bool) -> bool {
        let changed = dates != self.last;
        self.last = dates;
        let settled = self.pending && !changed && !locked;
        self.pending = changed || (self.pending && locked);
        settled
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: u64) -> Option<SystemTime> {
        SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(seconds))
    }

    #[test]
    fn a_transaction_is_told_once_after_its_last_package() {
        let mut changes = Changes::new([at(1), at(1)]);
        let local = [at(1), at(2), at(3), at(3), at(3), None, at(4), at(4)];
        let told = local.map(|date| changes.settled([date, at(1)], false));
        assert_eq!(told, [false, false, false, true, false, false, false, true]);
    }

    #[test]
    fn the_lock_is_the_file_piko_and_libalpm_take() {
        assert_eq!(LOCK_FILE, piko_db_write::LOCK_FILE);
    }

    #[test]
    fn a_refresh_is_told_once_the_lock_is_gone() {
        let mut changes = Changes::new([at(1), at(1)]);
        let reads = [
            ([at(1), at(2)], true),
            ([at(1), at(2)], true),
            ([at(3), at(2)], true),
            ([at(3), at(2)], true),
            ([at(3), at(2)], false),
            ([at(3), at(2)], false),
            ([at(3), at(4)], false),
            ([at(3), at(4)], false),
        ];
        let told = reads.map(|(dates, locked)| changes.settled(dates, locked));
        assert_eq!(told, [false, false, false, false, true, false, false, true]);
    }
}
