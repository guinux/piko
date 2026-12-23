//! What a commit has done so far, and how each step changes it.
//!
//! [`Transaction<Staged>`](super::Transaction)'s `apply` takes the steps in order. This module
//! keeps the account of them: the journal, the report, and the group of installs that wait for
//! one flush. What a step does to the system is in [`super::step`].

use std::ops::Range;

use super::{
    Prepared, Report, Step,
    step::{InstallStep, RemoveStep, extract_step, publish_step, remove_step},
};
use crate::{
    error::{Error, Result},
    hook,
    install::{Extraction, Filesystems},
    journal::Journal,
    progress::{Event, StepOutcome},
};

pub(super) struct Commit<'a> {
    pub(super) journal: Journal,
    pub(super) report: &'a mut Report,
    pub(super) progress: &'a mut (dyn FnMut(Event<'_>) + 'a),
    /// How many steps the transaction has.
    total: usize,
    /// How many of them are recorded.
    completed: usize,
    /// The install steps extracted and not yet recorded.
    ///
    /// Consecutive installs are flushed together: one `syncfs` after the last of them,
    /// then each is recorded in order. A `syncfs` after each package makes the extraction
    /// wait for the disk instead of overlapping it: 31.0 s against 17.9 s of commit for a
    /// 100-package upgrade on btrfs. [`group_end`] says where a group ends. It is recorded there,
    /// before the next step starts and before the flag below is read again: a flag raised while
    /// the group is recorded stops the step that follows. A stop ends a group too.
    ///
    /// A `post_*` function does not end it. It runs when its own step is recorded, after the
    /// whole group is extracted. So it sees the files of the steps after it, where libalpm
    /// runs it before they start. It still sees every step before it recorded, and its
    /// dependencies come before it in the plan.
    group: Vec<Pending<'a>>,
    /// The last step of the group that runs, or of the last one that ran.
    last: usize,
    /// The filesystems the steps of the group wrote into.
    written: Filesystems,
}

impl<'a> Commit<'a> {
    /// A commit of `total` steps that has applied none.
    pub(super) fn new(
        journal: Journal,
        total: usize,
        report: &'a mut Report,
        progress: &'a mut (dyn FnMut(Event<'_>) + 'a),
    ) -> Self {
        let written = Filesystems::default();
        Self { journal, report, progress, total, completed: 0, group: Vec::new(), last: 0, written }
    }

    /// Ends a commit that `error` stopped before its first step, and removes its journal.
    ///
    /// Nothing was applied, so a journal left behind would make a refused transaction look like an
    /// interrupted one. When it cannot be removed, `error` is kept beside that second failure.
    pub(super) fn refused(mut self, error: Error) -> Error {
        // Read only if the journal cannot be removed: it then says that no step started.
        let _ = self.journal.stopped(0);
        match self.journal.finish() {
            Ok(()) => error,
            Err(journal) => {
                Error::JournalNotRemoved { error: Box::new(error), journal: Box::new(journal) }
            }
        }
    }

    /// Ends a commit that the user stops before step `index`, and returns why it ended.
    pub(super) fn stop(mut self, index: usize) -> Error {
        // Before the flush, which can be long: a second Ctrl+C during it must not leave the
        // steps that never started named as cut. A journal that refuses the line only makes
        // recovery assume the worst, so the stop goes on.
        let _ = self.journal.stopped(index);
        if let Err(error) = self.publish_group() {
            return error;
        }
        let error = Error::Cancelled { completed: self.completed, total: self.total };
        if self.completed == 0 { self.refused(error) } else { error }
    }

    /// Whether the next install starts a group.
    pub(super) const fn group_is_over(&self) -> bool {
        self.group.is_empty()
    }

    /// Starts the group of installs from step `first` to step `last`.
    ///
    /// The journal names it before its first step starts, so that recovery knows which steps a
    /// crash can leave with files and no entry. The group before it is flushed already, so this
    /// `fsync` has little to write.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if the journal cannot be written.
    pub(super) fn start_group(&mut self, first: usize, last: usize) -> Result<()> {
        self.last = last;
        if last > first { self.journal.group(first..=last) } else { Ok(()) }
    }

    /// Extracts the package of step `index`, and records its group when it is the last one of it.
    ///
    /// # Errors
    ///
    /// Why the package could not be extracted, or its group recorded.
    pub(super) fn install(
        &mut self,
        index: usize,
        step: &'a Step,
        install: InstallStep<'a>,
    ) -> Result<()> {
        let replaces = install.package.replaces.as_ref().map(|old| &old.entry);
        (self.progress)(Event::StepStarted { index, total: self.total, step, replaces });
        let pacnews = self.report.pacnews.len();
        let pacsaves = self.report.pacsaves.len();
        let left = self.report.removal_problems.len();
        let (extraction, wrote) = match extract_step(&install, self.report, self.progress) {
            Ok(extracted) => extracted,
            Err(error) => {
                // As for a stop: only this step is cut, and none after it started.
                let _ = self.journal.stopped(index.saturating_add(1));
                // The steps already extracted are complete. Recording them keeps the journal's
                // account exact: only this step is cut. A failure here comes second, so it never
                // hides what stopped the transaction.
                return Err(match self.publish_group() {
                    Ok(()) => error,
                    Err(record) => {
                        Error::NotRecorded { error: Box::new(error), record: Box::new(record) }
                    }
                });
            }
        };
        self.written.absorb(wrote);
        self.group.push(Pending {
            index,
            step,
            install,
            extraction,
            pacnews: pacnews..self.report.pacnews.len(),
            pacsaves: pacsaves..self.report.pacsaves.len(),
            left: left..self.report.removal_problems.len(),
        });
        if index == self.last { self.publish_group() } else { Ok(()) }
    }

    /// Removes the package of step `index`, and records it.
    ///
    /// # Errors
    ///
    /// Why the entry could not be removed, or the step recorded.
    pub(super) fn remove(
        &mut self,
        index: usize,
        step: &'a Step,
        removal: &RemoveStep<'_>,
    ) -> Result<()> {
        (self.progress)(Event::StepStarted { index, total: self.total, step, replaces: None });
        let left = self.report.removal_problems.len();
        let (touched, pacsaves) = remove_step(removal, self.report, self.progress)?;
        self.journal.completed(index)?;
        self.completed = self.completed.saturating_add(1);
        (self.progress)(Event::StepFinished {
            step,
            outcome: StepOutcome::Removed {
                former: removal.doomed.installed.former.as_ref(),
                pacsaves: &pacsaves,
                left: self.report.removal_problems.get(left..).unwrap_or_default(),
            },
        });
        self.report.removed.push((removal.entry.as_str().to_owned(), touched));
        self.report.pacsaves.extend(pacsaves);
        Ok(())
    }

    /// Flushes the files of every step in the group, then records each step in order.
    ///
    /// One `syncfs` for each filesystem they wrote into covers the whole group. Each step's
    /// database entry, `post_install` and journal line then follow, as one step alone has them. So
    /// a `post_*` function sees the steps before it recorded, and runs before the one after it is.
    /// Nothing says a step is installed before its files are on disk.
    fn publish_group(&mut self) -> Result<()> {
        if self.group.is_empty() {
            return Ok(());
        }
        (self.progress)(Event::FlushStarted { steps: self.group.len() });
        std::mem::take(&mut self.written).sync()?;
        for pending in self.group.drain(..) {
            publish_step(&pending.install, &pending.extraction, self.report, self.progress)?;
            self.journal.completed(pending.index)?;
            self.completed = self.completed.saturating_add(1);
            let (package, report) = (pending.install.package, &mut *self.report);
            (self.progress)(Event::StepFinished {
                step: pending.step,
                outcome: StepOutcome::Installed {
                    entry: &package.entry,
                    replaced: package.replaces.as_ref().map(|old| &old.entry),
                    former: package.replaces.as_ref().and_then(|old| old.former.as_ref()),
                    extraction: &pending.extraction,
                    pacnews: report.pacnews.get(pending.pacnews).unwrap_or_default(),
                    pacsaves: report.pacsaves.get(pending.pacsaves).unwrap_or_default(),
                    left: report.removal_problems.get(pending.left).unwrap_or_default(),
                },
            });
            report.installed.push((
                package.path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                pending.extraction,
            ));
        }
        Ok(())
    }
}

/// The last step of the group that starts at step `first`.
///
/// A group is `first` and the install steps that follow it. It ends before a removal and before a
/// step that calls a `pre_*` function, because each sees every step before it recorded. It ends
/// after a package that the system needs to start ([`crate::restart::needed_to_start`]), so that
/// its files do not wait in memory for the packages that follow. A stop or a failure can end a
/// group earlier, never later.
///
/// `package` is the position in `packages`, and in `added`, of the package `first` installs.
pub(super) fn group_end(
    steps: &[Step],
    packages: &[Prepared],
    added: &[hook::trigger::Added],
    first: usize,
    package: usize,
    scriptlets: bool,
) -> usize {
    let mut last = first;
    // A removal has no package, and ends the group. So the lists stay aligned until then.
    let installs =
        steps.iter().enumerate().skip(first).zip(packages.iter().zip(added).skip(package));
    for ((index, step), (package, added)) in installs {
        if !matches!(step, Step::Install { .. })
            || (index > first && scriptlets && package.calls_scriptlet_before())
        {
            break;
        }
        last = index;
        if crate::restart::needed_to_start(added) {
            break;
        }
    }
    last
}

/// An install step whose files are extracted, and not yet flushed or recorded.
struct Pending<'a> {
    index: usize,
    step: &'a Step,
    install: InstallStep<'a>,
    extraction: Extraction,
    /// The `.pacnew` files this step wrote, in [`Report::pacnews`].
    pacnews: Range<usize>,
    /// The `.pacsave` files this step's fake removal wrote, in [`Report::pacsaves`].
    pacsaves: Range<usize>,
    /// The files this step could not remove, in [`Report::removal_problems`].
    left: Range<usize>,
}
