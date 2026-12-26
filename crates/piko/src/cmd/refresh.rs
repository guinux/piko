//! The `refresh` subcommand: download repository databases, verifying before installing.

use std::sync::OnceLock;
use std::{path::Path, process::ExitCode};

use piko_db::config::PacmanConfig;
use piko_net::{Cancel, DatabaseKind, FreshnessPolicy, Outcome};
use piko_txn::session::{self, RefreshFailure, RefreshObserver, RefreshReport, RefreshRequest};

use crate::{cmd::freshness, output::report};

/// How `refresh` fetches, and how it judges what it fetches.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Bypass the conditional request, so a `304` can never come back.
    pub force: bool,
    /// Add each selected repository's `<repo>.files` archive beside its `<repo>.db`.
    pub files: bool,
    /// Whether an older database is accepted, and how old one may be before a warning.
    pub freshness: FreshnessPolicy,
}

/// Downloads each configured repository's database into `<dbpath>/sync`, through
/// [`piko_txn::session::refresh`].
///
/// Refreshes named repositories only when `only` is non-empty, every configured one
/// otherwise. See [`Options`] for the rest. pacman fetches `.files` archives through a
/// separate `-Fy` operation.
///
/// What `piko_net` learned about each database's age is printed after the rows, one line per
/// note (see [`freshness::render_note`]). None of it changes the exit code: every note leaves
/// the system on the best database a server had.
///
/// The library takes `db.lck` for the whole refresh and releases it before it returns, so
/// `update` can take it again for its transaction. A held lock fails the command at once. A
/// lock file that cannot be removed is a warning, and leaves the exit code as it was, as in
/// libalpm.
///
/// A repository that fails does not stop the others. The exit code still reports that
/// something failed, so a script cannot mistake a partial refresh for a complete one. Nothing
/// is printed from a worker: the results are reported here afterwards, in configuration order,
/// so what the user reads does not depend on which mirror was quick.
///
/// `cancel` is already installed by the caller rather than by this function. `update` runs a
/// refresh immediately before a transaction that installs its own handler. Sharing one
/// registration is required, since a second one would answer every signal twice. See
/// `crate::signal`.
pub fn refresh(
    config: &PacmanConfig,
    dbpath: &Path,
    only: &[String],
    options: Options,
    cancel: &Cancel,
    zone: piko_txn::history::LocalZone,
    recording: &piko_txn::history::Recording,
) -> ExitCode {
    let Options { force, files, freshness } = options;
    // One list holds every repository's row, because several refreshes are in flight at once.
    let rows = Rows::new();
    let request = RefreshRequest { only, files, force, freshness, recording: Some(recording) };
    let refreshed = match session::refresh(config, dbpath, request, cancel, &rows) {
        Ok(refreshed) => refreshed,
        Err(failure) => {
            report_failure(&failure);
            return ExitCode::FAILURE;
        }
    };
    if render(&refreshed, &rows, dbpath, !only.is_empty(), zone) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

pub fn report_failure(failure: &RefreshFailure) {
    match failure {
        RefreshFailure::Targets(piko_net::Error::KeyringUnusable { source }) => {
            report(source);
            crate::i18n::print_note!("refresh-keyring-needed");
        }
        RefreshFailure::Lock(error) => report(error),
        RefreshFailure::Targets(error) => report(error),
        // A failure this frontend does not know yet.
        other => {
            crate::i18n::print_error!("cli-unknown-failure", failure = format!("{other:?}"));
        }
    }
}

/// Finishes the rows of a refresh into `dbpath`, then prints its notes and its failures. Returns
/// whether it was complete.
///
/// `named` says that the command line named the repositories. Only then is a repository whose
/// `Usage` leaves it out worth a note.
pub fn render(
    refreshed: &RefreshReport,
    rows: &Rows,
    dbpath: &Path,
    named: bool,
    zone: piko_txn::history::LocalZone,
) -> bool {
    for problem in &refreshed.problems {
        crate::output::warn(crate::i18n::localized(problem));
    }
    let steps = &rows.steps;
    let drawn = rows.rows.get().map_or(&[][..], Vec::as_slice);

    let mut failed = false;
    let mut notes = Vec::new();
    let mut remedies = Vec::new();
    for (index, database) in refreshed.databases.iter().enumerate() {
        let (name, kind) = (database.repository.as_str(), database.kind);
        let file = database.file_name();
        let row = drawn.get(index).map(|(row, _)| row.clone());
        match &database.result {
            Ok(refreshed) => {
                if let Some(row) = row {
                    match refreshed.outcome {
                        Outcome::Updated => row.finish(),
                        Outcome::UpToDate => row.finish_plain(crate::i18n::tr!(
                            "refresh-up-to-date",
                            repository = label(name, kind)
                        )),
                        Outcome::Kept => row.finish_plain(crate::i18n::tr!(
                            "refresh-kept",
                            repository = label(name, kind)
                        )),
                        // An outcome this frontend does not know yet: show the target, no detail.
                        _ => row.finish_plain(label(name, kind)),
                    }
                }
                notes.extend(
                    refreshed.notes.iter().map(|note| freshness::render_note(&file, note, zone)),
                );
                // After the notes, which name each server that was passed over and why. This
                // line is their conclusion.
                notes.extend(freshness::render_kept(&file, refreshed, zone));
            }
            Err(error) => {
                if let Some(row) = row {
                    row.finish();
                }
                steps.suspend(|| report(error));
                // Several databases can lack the same key: each remedy is printed once.
                for remedy in error.remedies() {
                    if !remedies.contains(&remedy) {
                        remedies.push(remedy);
                    }
                }
                failed = true;
            }
        }
    }
    // After every row, rather than beside its own. A note names its file, and printing it in
    // the middle of the rows would split the list the user reads for what was refreshed.
    for line in &notes {
        steps.suspend(|| eprintln!("{line}"));
    }
    for remedy in &remedies {
        steps.suspend(|| eprintln!("{}", crate::i18n::render(remedy)));
    }

    // Through `suspend`, as every other line this function prints. The finished rows still
    // belong to the `MultiProgress`. A bare `eprintln!` writes into the region it draws.
    for wanted in &refreshed.unknown {
        steps.suspend(|| {
            crate::i18n::print_error!("refresh-unknown-repository", repository = wanted.to_string())
        });
        failed = true;
    }
    // Only a repository the command line named. A full refresh skips one silently, as
    // `pacman -Sy` does.
    if named {
        for skipped in &refreshed.unsynced {
            steps.suspend(|| {
                crate::i18n::print_note!("refresh-not-synced", repository = skipped.to_string());
            });
        }
    }
    if let Some(error) = &refreshed.lock_not_removed {
        crate::output::warn(crate::cmd::lock_warning(
            &dbpath.join(piko_db_write::LOCK_FILE),
            error,
        ));
    }

    !failed
}

/// A download sink, as `crate::progress::database_download_sink` builds one.
type Sink = Box<dyn Fn(piko_net::Event) + Send + Sync>;

/// The rows of a refresh: one per archive, drawn once the library has selected them.
pub struct Rows {
    steps: crate::progress::StepList,
    rows: OnceLock<Vec<(crate::progress::Row, Sink)>>,
    hidden: bool,
}

impl Rows {
    /// Rows drawn on stderr.
    pub fn new() -> Self {
        Self { steps: crate::progress::StepList::new(), rows: OnceLock::new(), hidden: false }
    }

    /// No row at all, for `--quiet`.
    pub fn hidden() -> Self {
        Self { hidden: true, ..Self::new() }
    }
}

impl std::fmt::Debug for Rows {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rows").field("hidden", &self.hidden).finish_non_exhaustive()
    }
}

impl RefreshObserver for Rows {
    fn selected(&self, databases: &[(&str, DatabaseKind)]) {
        if self.hidden {
            return;
        }
        let rows = databases
            .iter()
            .map(|(name, kind)| {
                let text = crate::i18n::tr!("refresh-row", repository = label(name, *kind));
                let row = self.steps.download(&text, 0);
                let sink: Sink = Box::new(crate::progress::database_download_sink(row.clone()));
                (row, sink)
            })
            .collect();
        let _ = self.rows.set(rows);
    }

    fn event(&self, index: usize, event: piko_net::Event) {
        if let Some((_, sink)) = self.rows.get().and_then(|rows| rows.get(index)) {
            sink(event);
        }
    }
}

/// The name the output shows for one refresh target.
///
/// A `.db` shows its repository name, as pacman prints it. A `.files` shows its file name. Two
/// rows for one repository then differ by more than the order they were printed in.
fn label(name: &str, kind: DatabaseKind) -> String {
    match kind {
        DatabaseKind::Db => name.to_owned(),
        DatabaseKind::Files => kind.file_name(name),
    }
}
