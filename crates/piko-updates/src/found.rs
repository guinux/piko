//! The available updates: the installed packages compared with the newest database of each
//! repository.

use std::path::{Path, PathBuf};

use piko_db::config::PacmanConfig;
use piko_db::local::LocalDatabase;
use piko_db::resolve::IgnoreList;
use piko_dbus::updates::UpdateEntry;
use piko_txn::session::{UpdateCheck, open_repositories};

/// The local database lives in this subdirectory of the database path.
pub(crate) const LOCAL_DIR: &str = "local";

/// What the program publishes of one comparison.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Found {
    /// The updates a system upgrade would make, in name order.
    pub(crate) updates: Vec<UpdateEntry>,
    /// When the repositories were last checked, in seconds since the Unix epoch, or 0.
    pub(crate) checked_at: i64,
}

impl Found {
    /// Compares the packages installed now with the databases on the disk. It downloads
    /// nothing.
    ///
    /// Each repository takes part with the copy of `check` when it is newer than the system's
    /// database, and with the system's otherwise. A repository neither of them opens is left
    /// out, and the program logs why.
    ///
    /// # Errors
    ///
    /// The reason, in English for the log, when `pacman.conf` or the local database cannot be
    /// read.
    pub(crate) fn read(conf: &Path, check: &UpdateCheck) -> Result<Self, String> {
        let config = PacmanConfig::open(conf).map_err(|error| error.to_string())?;
        let dbpath = &config.options.db_path;
        let local =
            LocalDatabase::open(dbpath.join(LOCAL_DIR)).map_err(|error| error.to_string())?;
        let mut databases = Vec::new();
        for opening in open_repositories(&config, dbpath) {
            let newer = check.newer(&config, dbpath, &opening);
            match (newer, opening.database) {
                (Some(database), _) | (None, Ok(database)) => databases.push(database),
                (None, Err(error)) => eprintln!("piko-updates: {}: {error}", opening.name),
            }
        }
        let ignores = IgnoreList::new(&config.options.ignore_pkg, &config.options.ignore_group);
        let updates = local
            .check_updates_ignoring(&databases, &ignores)
            .map_err(|error| error.to_string())?
            .available
            .iter()
            .map(|update| {
                let (old, new) = (update.installed(), update.available());
                (old.name().to_string(), old.version().to_string(), new.version().to_string())
            })
            .collect();
        Ok(Self { updates, checked_at: check.last().map_or(0, |last| last.at) })
    }

    /// The text form a worker process writes: the date of the last check, then one
    /// `name installed available` line per update. No name and no version holds a space.
    pub(crate) fn encode(&self) -> String {
        let mut text = format!("{}\n", self.checked_at);
        for (name, old, new) in &self.updates {
            text.push_str(&format!("{name} {old} {new}\n"));
        }
        text
    }

    /// Reads what [`Found::encode`] wrote. `None` when a line has another form.
    pub(crate) fn decode(text: &str) -> Option<Self> {
        let mut lines = text.lines();
        let checked_at = lines.next()?.parse().ok()?;
        let updates = lines
            .map(|line| {
                let mut words = line.split(' ').map(str::to_owned);
                let update = (words.next()?, words.next()?, words.next()?);
                words.next().is_none().then_some(update)
            })
            .collect::<Option<_>>()?;
        Some(Self { updates, checked_at })
    }

    /// How many updates are available.
    pub(crate) fn count(&self) -> u32 {
        u32::try_from(self.updates.len()).unwrap_or(u32::MAX)
    }
}

/// The directory of the local database that `conf` names.
///
/// # Errors
///
/// The reason, in English, when `conf` cannot be read.
pub(crate) fn local_dir(conf: &Path) -> Result<PathBuf, String> {
    PacmanConfig::open(conf)
        .map(|config| config.options.db_path.join(LOCAL_DIR))
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_result_comes_back_as_the_worker_wrote_it() {
        let update = |name: &str| (name.to_owned(), "1:1.0-1".to_owned(), "1:2.0-1".to_owned());
        let found = Found { updates: vec![update("gcc-libs"), update("vim")], checked_at: 42 };
        assert_eq!(Found::decode(&found.encode()), Some(found));
        assert_eq!(Found::decode("0\n"), Some(Found::default()));
        assert_eq!(Found::decode(""), None);
        assert_eq!(Found::decode("42\nvim 1.0-1\n"), None);
        assert_eq!(Found::decode("42\nvim 1.0-1 2.0-1 more\n"), None);
    }
}
