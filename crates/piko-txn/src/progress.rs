//! Progress events for a transaction's verification and committing steps. An optional,
//! caller-supplied callback reports them.

use std::path::PathBuf;

use piko_db::EntryName;

use crate::{
    exec,
    history::Former,
    hook,
    install::Extraction,
    scriptlet,
    transaction::{RemovalProblem, Step},
};

/// One thing happening while [`crate::transaction::Transaction::commit_with_progress`] applies a
/// plan.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub enum Event<'a> {
    /// Step `index` of `total` (both 0-based/absolute, `index < total`) is starting.
    StepStarted {
        /// 0-based position in the plan.
        index: usize,
        /// The plan's total step count. It is known entirely up front, unlike a download's
        /// byte total, because the plan already has the whole list.
        total: usize,
        /// What the step will do.
        step: &'a Step,
        /// For a [`Step::Install`], the entry it will replace, if any. This is `None` for a
        /// fresh install and always `None` for a [`Step::Remove`]. `Transaction::verify`
        /// already worked this out for every candidate. So a caller can tell an update from a
        /// fresh install before the step runs. It need not wait for
        /// [`StepOutcome::Installed`]'s `replaced`.
        replaces: Option<&'a EntryName>,
    },
    /// The files of the last `steps` install steps started are being written to disk.
    ///
    /// Consecutive install steps are extracted one after the other, and their files are
    /// flushed together, with one `syncfs`. Each step's [`Event::StepFinished`] follows once
    /// the flush is done, in the order the steps started. So several steps can be started and
    /// not yet finished: those of one group.
    ///
    /// A group ends before a step that runs `pre_install` or `pre_upgrade`, before a removal, and
    /// at the end of the plan. A `post_install` or `post_upgrade` runs after this event, just
    /// before the [`Event::StepFinished`] of its step. [`Event::ScriptletStarted`] names its
    /// package.
    ///
    /// The flush waits for the disk, so it can take seconds after a large group.
    FlushStarted {
        /// How many install steps the flush covers.
        steps: usize,
    },
    /// A started step completed without error. Its journal entry is durably recorded.
    ///
    /// Steps finish in the order they started. An install step finishes after the
    /// [`Event::FlushStarted`] of its group.
    ///
    /// A step that fails surfaces through `commit_with_progress`'s `Result` instead. This
    /// event is never emitted for a step that did not finish. It is also never the only record
    /// that a step did finish. See [`crate::Report`].
    StepFinished {
        /// The step that just finished — the same value the matching [`Event::StepStarted`]
        /// carried.
        step: &'a Step,
        /// What actually happened.
        outcome: StepOutcome<'a>,
    },
    /// A `PreTransaction` or `PostTransaction` hook phase found at least one triggered hook
    /// and is about to run it.
    ///
    /// This never fires when nothing triggered. [`Event::StepStarted`]/[`Event::StepFinished`]'s
    /// `total` is likewise never zero, since a plan with no steps is `Report::default()` before
    /// `commit_with_progress` is even called. The same "do not report an empty phase" rule
    /// applies here.
    HooksStarted {
        /// How many hooks triggered for this phase.
        total: usize,
    },
    /// One hook of the phase [`Event::HooksStarted`] is about to run.
    ///
    /// This fires before the hook's command starts, from the same `Hook` data that
    /// [`Event::HookFinished`]'s `run` later carries in finished form. A caller does not need
    /// to wait for the hook to exit to show its name or description.
    HookStarted {
        /// 0-based position among this phase's triggered hooks.
        index: usize,
        /// The same total [`Event::HooksStarted`] carried.
        total: usize,
        /// The hook's file name.
        name: &'a str,
        /// Its `Description`, if it had one.
        description: Option<&'a str>,
    },
    /// One line of the running hook's merged stdout/stderr, as it was produced.
    ///
    /// This fires zero or more times between the matching [`Event::HookStarted`] and
    /// [`Event::HookFinished`], never after. [`hook::Run::outcome`]'s own copy of the same
    /// text is already complete by then.
    HookOutputLine {
        /// 0-based position among this phase's triggered hooks.
        index: usize,
        /// The same total [`Event::HooksStarted`] carried.
        total: usize,
        /// The line, without its trailing newline.
        line: &'a str,
    },
    /// One hook of the phase [`Event::HooksStarted`] finished running.
    HookFinished {
        /// 0-based position among this phase's triggered hooks.
        index: usize,
        /// The same total [`Event::HooksStarted`] carried.
        total: usize,
        /// What it did.
        run: &'a hook::Run,
    },
    /// A package's `.INSTALL` scriptlet function is about to run.
    ///
    /// This fires only when the scriptlet actually declares `kind`'s function — see
    /// [`scriptlet::declares`]. A package that defines two of the six functions fires this
    /// event (and the matching [`Event::ScriptletFinished`]) exactly twice, not six times.
    ScriptletStarted {
        /// The package whose scriptlet this is.
        package: &'a str,
        /// Which of the six functions.
        kind: scriptlet::Kind,
    },
    /// One line of the running scriptlet's merged stdout/stderr, as it was produced.
    ///
    /// This fires zero or more times between the matching [`Event::ScriptletStarted`] and
    /// [`Event::ScriptletFinished`].
    ScriptletOutputLine {
        /// The package whose scriptlet this is.
        package: &'a str,
        /// Which of the six functions.
        kind: scriptlet::Kind,
        /// The line, without its trailing newline.
        line: &'a str,
    },
    /// The scriptlet function most recently started ([`Event::ScriptletStarted`]) finished
    /// running.
    ScriptletFinished {
        /// The package whose scriptlet this is.
        package: &'a str,
        /// Which of the six functions.
        kind: scriptlet::Kind,
        /// What it did.
        outcome: &'a exec::Outcome,
    },
}

/// What one finished step did.
///
/// It carries only what [`Event::StepFinished`]'s `step` does not already say.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub enum StepOutcome<'a> {
    /// A [`Step::Install`] finished.
    Installed {
        /// The entry it was recorded under.
        entry: &'a EntryName,
        /// The entry it replaced, if a version of this package was already installed. This is
        /// `alpm-hooks(5)`'s "upgrade" sense ("was already there"), not a version-direction
        /// comparison.
        replaced: Option<&'a EntryName>,
        /// The architecture and install reason of the entry it replaced. `None` for a fresh
        /// install, and when the `desc` of that entry could not be read.
        former: Option<&'a Former>,
        /// What extraction did.
        extraction: &'a Extraction,
        /// `.pacnew` files this step left on disk, if any. See [`Extraction::pacnews`].
        pacnews: &'a [PathBuf],
        /// `.pacsave` files this step created, if any (from the fake removal of a replaced
        /// version's modified backup files).
        pacsaves: &'a [PathBuf],
        /// Files of the replaced version that are still on disk, if any.
        left: &'a [RemovalProblem],
    },
    /// A [`Step::Remove`] finished.
    Removed {
        /// The architecture and install reason of the package. `None` when its `desc` could not
        /// be read.
        former: Option<&'a Former>,
        /// `.pacsave` files this step created, if any.
        pacsaves: &'a [PathBuf],
        /// Files of the removed package that are still on disk, if any.
        left: &'a [RemovalProblem],
    },
}

/// One thing happening while [`crate::transaction::Transaction::verify_with_progress`] locates,
/// verifies, and reads every package a plan needs.
///
/// It is `#[non_exhaustive]`, so that a new variant does not break a caller's match.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub enum VerifyEvent {
    /// One install candidate has been located (downloaded if it was not already cached) and
    /// had its signature checked. Its archive can have been read already, when it arrived before
    /// the others (see [`PackageSource::prefetch_with`](crate::PackageSource::prefetch_with)).
    ///
    /// These events start once the downloads are over, so they never mix with a download's.
    ///
    /// This fires only for [`Step::Install`], for the same reason as
    /// [`PackageVerified`](Self::PackageVerified). It exists because signature checking hashes
    /// the whole package file. For a large package that can be the slowest single step in
    /// `verify_with_progress`. Without it, nothing is reported between the last download finishing
    /// and the first [`PackageVerified`](Self::PackageVerified), which also waits on the
    /// archive read.
    SignatureChecked {
        /// How many install candidates have had their signature checked so far, this one
        /// included (1-based, `index <= total`).
        index: usize,
        /// The plan's total install-candidate count, known up front from the plan itself.
        total: usize,
    },
    /// One install candidate is ready. It has been located, downloaded if it was not already
    /// cached, signature-checked, and had its archive opened and parsed.
    ///
    /// This fires only for [`Step::Install`]. A [`Step::Remove`] neither downloads nor
    /// verifies anything, so it does not count toward `total`.
    PackageVerified {
        /// How many install candidates have been verified so far, this one included (1-based,
        /// `index <= total`). Unlike [`Event::StepStarted`]'s `index`, there is no matching
        /// "started" event to pair a 0-based position with.
        index: usize,
        /// The plan's total install-candidate count, known up front from the plan itself.
        total: usize,
    },
    /// Every candidate has been verified. The single whole-plan file-conflict check is about
    /// to run.
    ///
    /// This is not itself countable: `conflict::check` walks the filesystem once for the whole
    /// plan, not once per package. So, unlike [`PackageVerified`](VerifyEvent::PackageVerified),
    /// this is a start marker with no matching "finished" event. The caller learns it ended
    /// when `verify_with_progress` returns.
    ConflictCheckStarted,
    /// The file-conflict check has passed. The disk-space estimate is about to run.
    ///
    /// Fires only when `CheckSpace` is configured and the transaction installs something. Like
    /// [`ConflictCheckStarted`](VerifyEvent::ConflictCheckStarted), this is a start marker with
    /// no matching "finished" event. The estimate stats one filesystem per mount point the
    /// transaction touches. That is a handful of syscalls, not a countable per-package walk.
    DiskSpaceCheckStarted,
    /// The transaction deletes a library, so the installed files are about to be read, to find the
    /// packages that need it. See [`crate::links`].
    ///
    /// Fires only for such a transaction, before
    /// [`DiskSpaceCheckStarted`](VerifyEvent::DiskSpaceCheckStarted). Like it, this is a start
    /// marker with no matching "finished" event.
    LinkCheckStarted,
}
