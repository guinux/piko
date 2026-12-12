//! Watching the local database: a transaction of any tool changes the available updates.
//!
//! The date of one directory is read every few seconds. `inotify` would say it at once, but the
//! kernel gives each user a bounded number of `inotify` instances, which the other programs of a
//! session can use up. The icon would then stay after the upgrade.

use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::time::{Duration, SystemTime};

use crate::program::Event;

/// Sends [`Event::LocalChanged`] once the local database at `dir` has changed, and has then
/// stayed the same for `interval`.
///
/// An install, a removal and an upgrade each add or remove an entry of `dir`, which changes its
/// date, whichever tool runs them. A transaction does it once per package, so the event waits
/// for the last one. The date is first read before this returns: a change after that is seen.
///
/// # Errors
///
/// When the thread cannot be started.
pub(crate) fn local_database(
    dir: PathBuf,
    interval: Duration,
    events: Sender<Event>,
) -> std::io::Result<()> {
    let mut changes = Changes::new(date(&dir));
    std::thread::Builder::new().name("piko-local".to_owned()).spawn(move || {
        loop {
            std::thread::sleep(interval);
            if changes.settled(date(&dir)) && events.send(Event::LocalChanged).is_err() {
                return;
            }
        }
    })?;
    Ok(())
}

/// The date of the directory at `dir`, or `None` when it cannot be read.
fn date(dir: &PathBuf) -> Option<SystemTime> {
    std::fs::metadata(dir).and_then(|metadata| metadata.modified()).ok()
}

/// The dates read one after the other.
#[derive(Debug)]
struct Changes {
    last: Option<SystemTime>,
    /// The date changed, and no event said so yet.
    pending: bool,
}

impl Changes {
    /// Starts at the date `last`.
    const fn new(last: Option<SystemTime>) -> Self {
        Self { last, pending: false }
    }

    /// Takes in the next date. `true` when an earlier one was a change and this one is not.
    fn settled(&mut self, date: Option<SystemTime>) -> bool {
        let changed = date != self.last;
        self.last = date;
        let settled = self.pending && !changed;
        self.pending = changed;
        settled
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_transaction_is_told_once_after_its_last_package() {
        let at = |seconds| SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(seconds));
        let mut changes = Changes::new(at(1));
        let dates = [at(1), at(2), at(3), at(3), at(3), None, at(4), at(4)];
        let told = dates.map(|date| changes.settled(date));
        assert_eq!(told, [false, false, false, true, false, false, false, true]);
    }
}
