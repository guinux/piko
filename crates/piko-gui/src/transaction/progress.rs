//! How far a transaction is, from its `Progress` signals: which stage runs, which are done, and
//! the numbers of the stage that runs.

use std::collections::BTreeSet;

use crate::transaction::client::Progress;

/// A stage of a committed transaction, in the order the service runs them.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum Stage {
    /// The packages are downloaded.
    Download,
    /// The packages are checked: signatures, checksums and contents.
    Verify,
    /// The files are checked against each other and against the system.
    Conflicts,
    /// The disk space is checked.
    DiskSpace,
    /// The steps are applied, and their files written to the disk.
    Commit,
    /// The hooks run.
    Hooks,
}

impl Stage {
    /// Every stage, in order.
    pub(crate) const ALL: [Self; 6] =
        [Self::Download, Self::Verify, Self::Conflicts, Self::DiskSpace, Self::Commit, Self::Hooks];

    /// The stage of a `Progress` phase, or `None` for a phase this version does not know.
    pub(crate) fn of(phase: &str) -> Option<Self> {
        match phase {
            piko_dbus::phase::DOWNLOAD => Some(Self::Download),
            piko_dbus::phase::VERIFY => Some(Self::Verify),
            // Rare and short, so it is a part of the check of the files.
            piko_dbus::phase::CONFLICTS | piko_dbus::phase::LINKS => Some(Self::Conflicts),
            piko_dbus::phase::DISK_SPACE => Some(Self::DiskSpace),
            piko_dbus::phase::COMMIT | piko_dbus::phase::SYNC => Some(Self::Commit),
            piko_dbus::phase::HOOKS => Some(Self::Hooks),
            _ => None,
        }
    }
}

/// Where a stage is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum State {
    Pending,
    Running,
    Done,
    /// A later stage started, and this one never did: the transaction does not need it.
    Skipped,
}

/// The numbers of a transaction, as its `Progress` signals give them.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Tracker {
    current: Option<Stage>,
    started: Vec<Stage>,
    over: bool,
    /// The bytes downloaded, and the bytes to download.
    pub(crate) bytes: (u64, u64),
    /// The files whose download started. A signature has the name of its file, and a file asked of
    /// a second server starts again: each counts once.
    pub(crate) files: BTreeSet<String>,
    /// The packages checked, and the packages to check.
    pub(crate) verified: (u64, u64),
    /// The step that runs, counted from 1, and the number of steps.
    pub(crate) step: (u64, u64),
    /// The package of the step that runs.
    pub(crate) subject: String,
    /// The packages whose files are written to the disk, or 0 while a step runs.
    pub(crate) syncing: u64,
    /// The number of hooks, in every phase that started.
    pub(crate) hooks: u64,
}

impl Tracker {
    /// A tracker for a transaction that downloads `download` bytes.
    pub(crate) fn new(download: u64) -> Self {
        Self { bytes: (0, download), ..Self::default() }
    }

    pub(crate) const fn current(&self) -> Option<Stage> {
        self.current
    }

    pub(crate) fn apply(&mut self, progress: &Progress) {
        let Some(stage) = Stage::of(&progress.phase) else { return };
        if self.current != Some(stage) {
            self.current = Some(stage);
            if !self.started.contains(&stage) {
                self.started.push(stage);
            }
        }
        match stage {
            Stage::Download if progress.subject.is_empty() => {
                self.bytes = (progress.done, progress.total);
            }
            Stage::Download => {
                self.files.insert(progress.subject.clone());
            }
            Stage::Verify => self.verified = (progress.done, progress.total),
            Stage::Commit if progress.phase == piko_dbus::phase::SYNC => {
                self.syncing = progress.total;
            }
            Stage::Commit => {
                self.syncing = 0;
                self.step = (progress.done.saturating_add(1), progress.total);
                self.subject.clone_from(&progress.subject);
            }
            // Each phase of hooks starts with an empty subject and its count.
            Stage::Hooks if progress.subject.is_empty() => {
                self.hooks = self.hooks.saturating_add(progress.total);
            }
            Stage::Hooks => {}
            Stage::Conflicts | Stage::DiskSpace => {}
        }
    }

    /// Ends the transaction: no stage runs any more.
    pub(crate) fn finish(&mut self) {
        self.over = true;
        self.current = None;
    }

    pub(crate) fn state(&self, stage: Stage) -> State {
        let started = self.started.contains(&stage);
        if self.current == Some(stage) {
            State::Running
        } else if started {
            State::Done
        } else if self.over || self.current.is_some_and(|current| current > stage) {
            State::Skipped
        } else {
            State::Pending
        }
    }

    /// The share of the stage that runs, in percent, when the stage counts anything.
    pub(crate) fn percent(&self) -> Option<u64> {
        let (done, total) = match self.current? {
            Stage::Download => self.bytes,
            Stage::Verify => self.verified,
            Stage::Commit => self.step,
            Stage::Conflicts | Stage::DiskSpace | Stage::Hooks => return None,
        };
        done.saturating_mul(100).checked_div(total).map(|percent| percent.min(100))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn progress(phase: &str, subject: &str, done: u64, total: u64) -> Progress {
        Progress { phase: phase.to_owned(), subject: subject.to_owned(), done, total }
    }

    #[test]
    fn a_stage_is_done_once_a_later_one_starts() {
        let mut tracker = Tracker::new(100);
        tracker.apply(&progress(piko_dbus::phase::DOWNLOAD, "", 50, 100));
        assert_eq!(tracker.state(Stage::Download), State::Running);
        assert_eq!(tracker.percent(), Some(50));
        tracker.apply(&progress(piko_dbus::phase::COMMIT, "gimp", 3, 6));
        assert_eq!(tracker.state(Stage::Download), State::Done);
        assert_eq!(tracker.state(Stage::Verify), State::Skipped);
        assert_eq!(tracker.state(Stage::Hooks), State::Pending);
        assert_eq!((tracker.step, tracker.subject.as_str()), ((4, 6), "gimp"));
        tracker.finish();
        assert_eq!(tracker.state(Stage::Commit), State::Done);
        assert_eq!(tracker.state(Stage::Hooks), State::Skipped);
    }

    /// The flush belongs to the commit: it keeps the step, and the next step ends it.
    #[test]
    fn a_flush_shows_in_the_commit_until_the_next_step() {
        let mut tracker = Tracker::new(0);
        tracker.apply(&progress(piko_dbus::phase::COMMIT, "gimp", 1, 3));
        tracker.apply(&progress(piko_dbus::phase::SYNC, "", 0, 2));
        assert_eq!(tracker.state(Stage::Commit), State::Running);
        assert_eq!((tracker.syncing, tracker.step, tracker.subject.as_str()), (2, (2, 3), "gimp"));
        tracker.apply(&progress(piko_dbus::phase::COMMIT, "git", 2, 3));
        assert_eq!((tracker.syncing, tracker.step), (0, (3, 3)));
    }

    #[test]
    fn a_download_counts_each_file_once() {
        let mut tracker = Tracker::new(0);
        tracker.apply(&progress(piko_dbus::phase::DOWNLOAD, "a.pkg.tar.zst", 0, 10));
        tracker.apply(&progress(piko_dbus::phase::DOWNLOAD, "b.pkg.tar.zst", 0, 0));
        tracker.apply(&progress(piko_dbus::phase::DOWNLOAD, "a.pkg.tar.zst", 1, 1));
        // Its signature, under the same name.
        tracker.apply(&progress(piko_dbus::phase::DOWNLOAD, "a.pkg.tar.zst", 0, 310));
        assert_eq!(tracker.files.len(), 2);
        // Nothing to divide by.
        assert_eq!(tracker.percent(), None);
    }
}
