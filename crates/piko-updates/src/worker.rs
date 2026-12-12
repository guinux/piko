//! The two pieces of work that read or download whole databases, each in a process of its own.
//!
//! A parsed repository database takes tens of megabytes, and the allocator keeps most of them
//! once the database is dropped: measured here, 86 MB stay after three comparisons with
//! `core`, `extra` and `multilib`. The program stays for hours while its icon shows. So it runs
//! this binary again for each piece of work, and keeps only the names and the versions.

use std::path::Path;
use std::process::{Command, Stdio};

use piko_db::config::PacmanConfig;
use piko_net::Cancel;
use piko_txn::session::UpdateCheck;

use crate::found::Found;

/// The argument that downloads the databases. The exit status says whether every repository
/// was checked.
pub(crate) const DOWNLOAD: &str = "--worker-download";
/// The argument that compares the installed packages with the databases, and writes the
/// [`Found::encode`] form of the result.
pub(crate) const COMPARE: &str = "--worker-compare";

/// Where the work runs.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Worker {
    /// In a new process of this binary.
    Process,
    /// In the program itself: a test binary cannot start itself as the worker.
    #[cfg(test)]
    Here,
}

impl Worker {
    /// Downloads the databases a server has newer, and says whether every one was checked. The
    /// log says why one was not.
    pub(crate) fn download(self, conf: &Path, check: &UpdateCheck) -> bool {
        match self {
            Self::Process => match command(DOWNLOAD, conf, check).status() {
                Ok(status) => status.success(),
                Err(error) => {
                    eprintln!("piko-updates: the check cannot be started: {error}");
                    false
                }
            },
            #[cfg(test)]
            Self::Here => download(conf, check),
        }
    }

    /// Compares the installed packages with the databases on the disk.
    ///
    /// # Errors
    ///
    /// The reason, in English for the log.
    pub(crate) fn compare(self, conf: &Path, check: &UpdateCheck) -> Result<Found, String> {
        match self {
            Self::Process => {
                let output = command(COMPARE, conf, check)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::inherit())
                    .output()
                    .map_err(|error| format!("the comparison cannot be started: {error}"))?;
                if !output.status.success() {
                    return Err(format!("the comparison failed: {}", output.status));
                }
                std::str::from_utf8(&output.stdout)
                    .ok()
                    .and_then(Found::decode)
                    .ok_or_else(|| "the comparison sent an answer that cannot be read".to_owned())
            }
            #[cfg(test)]
            Self::Here => Found::read(conf, check),
        }
    }
}

/// This binary as the worker `argument`, over the databases `conf` names and the copies of
/// `check`. `/proc/self/exe` is the binary that runs, also after an upgrade of piko replaced its
/// file.
fn command(argument: &str, conf: &Path, check: &UpdateCheck) -> Command {
    let mut command = Command::new("/proc/self/exe");
    command.arg(argument).arg(conf).arg(check.dir()).stdin(Stdio::null());
    command
}

/// Downloads each database of `conf` that a server has newer than its copy.
pub(crate) fn download(conf: &Path, check: &UpdateCheck) -> bool {
    let config = match PacmanConfig::open(conf) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("piko-updates: {error}");
            return false;
        }
    };
    let report = match check.refresh(&config, &Cancel::new()) {
        Ok(report) => report,
        Err(error) => {
            eprintln!("piko-updates: {error}");
            return false;
        }
    };
    for database in &report.databases {
        if let Err(error) = &database.result {
            eprintln!("piko-updates: {}: {error}", database.file_name());
        }
    }
    report.complete()
}
