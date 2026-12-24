//! `<dbpath>/piko-links`: which libraries the files of each installed package need.
//!
//! The link check asks this index which packages need a library that disappears, and then reads the
//! files of these packages only. For 1338 packages whose files are not in the page cache, an update
//! of `poppler` takes 1.7 s to check without the index, and 0.15 s with it. To write the index adds
//! about 15 ms to a commit.
//!
//! # A filter, not a source
//!
//! What the check reports always comes from the files themselves. So a wrong line of the index costs
//! a missed warning at worst, and never a false one.
//!
//! # Format
//!
//! Text: a line with the version of the format, then a section for each package. The head of a
//! section is the entry of the package and the change time of its `files`. Each other line holds one
//! kind of code, `<32 or 64>:<e_machine>`, and the libraries that this code needs.
//!
//! ```text
//! piko-links 1
//! [poppler-glib-26.12.0-1 1766570398.123456789]
//! 64:62 libc.so.6 libpoppler.so.168
//! ```
//!
//! # How it stays true
//!
//! Every package manager writes `files` when it installs a package, a reinstall included. So a
//! section counts only while the change time is the same, and pacman needs to know nothing of this
//! file. The check reads the files of a package with no valid section, and adds one. A file changed
//! by hand keeps the libraries it needed before.
//!
//! The index is written at the end of a transaction that completed, under `db.lck`. It can be
//! deleted at any time. A failure to read or write it is not reported, because the next check only
//! takes longer.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read as _, Write as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

use piko_db::EntryName;
use piko_db::local::LocalPackage;

use super::elf::Abi;

/// The name of the index, inside the database path.
const INDEX_FILE: &str = "piko-links";

/// The first line.
const HEADER: &str = "piko-links 1";

/// The largest index read or written. The one of 1338 packages takes 195 KiB.
const MAX_BYTES: usize = 16 * 1024 * 1024;

/// The libraries that the files of one package need, by kind of code.
pub(crate) type Needs = BTreeSet<(Abi, String)>;

/// The change time of the `files` of an entry, in seconds and nanoseconds.
///
/// The modification time would not do: a tool that restores a file can set it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Stamp(i64, i64);

impl Stamp {
    /// The stamp of the entry at `directory`. `None` when it is not there.
    fn of(directory: &Path) -> Option<Self> {
        let metadata = std::fs::symlink_metadata(directory.join("files")).ok()?;
        Some(Self(metadata.ctime(), metadata.ctime_nsec()))
    }

    fn parse(text: &str) -> Option<Self> {
        let (seconds, nanoseconds) = text.split_once('.')?;
        Some(Self(seconds.parse().ok()?, nanoseconds.parse().ok()?))
    }
}

/// The section of one package.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Section {
    stamp: Stamp,
    needs: Needs,
}

/// The index, by entry.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Index(BTreeMap<String, Section>);

impl Index {
    /// Reads the index of `dbpath`. A missing or a damaged one is empty.
    pub(crate) fn load(dbpath: &Path) -> Self {
        let Ok(file) = crate::history::open_for_reading(&dbpath.join(INDEX_FILE)) else {
            return Self::default();
        };
        let mut text = String::new();
        let limit = u64::try_from(MAX_BYTES).unwrap_or(u64::MAX).saturating_add(1);
        if file.take(limit).read_to_string(&mut text).is_err() || text.len() > MAX_BYTES {
            return Self::default();
        }
        Self::parse(&text).unwrap_or_default()
    }

    /// `None` when any line is damaged: the lines around it can be damaged too.
    fn parse(text: &str) -> Option<Self> {
        // Each line ends with a line break, so a text cut inside a name is found.
        let mut lines = text.strip_suffix('\n')?.split('\n');
        if lines.next()? != HEADER {
            return None;
        }
        let mut sections: BTreeMap<String, Section> = BTreeMap::new();
        let mut current: Option<(String, Section)> = None;
        for line in lines {
            if let Some(head) = line.strip_prefix('[') {
                let (entry, stamp) = head.strip_suffix(']')?.split_once(' ')?;
                // The entry becomes a part of a path.
                let entry = EntryName::parse(entry).ok()?.as_str().to_owned();
                let next = Section { stamp: Stamp::parse(stamp)?, needs: Needs::new() };
                sections.extend(current.replace((entry, next)));
            } else {
                let (_, section) = current.as_mut()?;
                let mut words = line.split(' ');
                let (class, machine) = words.next()?.split_once(':')?;
                let wide = match class {
                    "32" => false,
                    "64" => true,
                    _ => return None,
                };
                let abi = Abi { wide, machine: machine.parse().ok()? };
                section.needs.extend(words.map(|name| (abi, name.to_owned())));
            }
        }
        sections.extend(current);
        Some(Self(sections))
    }

    fn render(&self) -> String {
        let mut text = format!("{HEADER}\n");
        for (entry, Section { stamp: Stamp(seconds, nanoseconds), needs }) in &self.0 {
            text.push_str(&format!("[{entry} {seconds}.{nanoseconds}]\n"));
            let mut kind = None;
            for (abi, name) in needs {
                if kind != Some(abi) {
                    if kind.is_some() {
                        text.push('\n');
                    }
                    let class = if abi.wide { 64 } else { 32 };
                    text.push_str(&format!("{class}:{}", abi.machine));
                    kind = Some(abi);
                }
                text.push(' ');
                text.push_str(name);
            }
            if kind.is_some() {
                text.push('\n');
            }
        }
        text
    }

    /// The libraries that `package` needs. `None` when the index does not know, or no longer.
    pub(super) fn needs_of(&self, package: &LocalPackage) -> Option<&Needs> {
        let section = self.0.get(package.entry().as_str())?;
        (Stamp::of(package.path())? == section.stamp).then_some(&section.needs)
    }

    /// Records that the entry at `directory` needs `needs`.
    ///
    /// A name that would break the format, which only a hostile package has, is not recorded, and
    /// neither is the rest of its package. So the check always reads the files of that package.
    pub(super) fn insert(&mut self, entry: &EntryName, directory: &Path, needs: Needs) {
        let breaks =
            |name: &str| name.chars().any(|each| each.is_whitespace() || each.is_control());
        self.0.remove(entry.as_str());
        if let Some(stamp) = Stamp::of(directory)
            && !needs.iter().any(|(_, name)| breaks(name))
        {
            self.0.insert(entry.as_str().to_owned(), Section { stamp, needs });
        }
    }
}

/// What the check learned, for the index that the end of the transaction writes.
#[derive(Clone, Debug, Default)]
pub(crate) struct Update {
    /// The index with the packages that the check read. `None` when it needed no index.
    pub(super) index: Option<Index>,
    /// The packages that the transaction installs.
    pub(super) incoming: Vec<(EntryName, Needs)>,
}

impl Update {
    /// Replaces the index of `dbpath`, once the transaction is complete.
    ///
    /// A section whose package is gone, or was installed again by another tool, is dropped.
    pub(crate) fn write(self, dbpath: &Path) {
        let local = dbpath.join("local");
        let mut index = self.index.unwrap_or_else(|| Index::load(dbpath));
        index.0.retain(|entry, section| Stamp::of(&local.join(entry)) == Some(section.stamp));
        for (entry, needs) in self.incoming {
            index.insert(&entry, &local.join(entry.as_str()), needs);
        }
        let text = index.render();
        if text.len() > MAX_BYTES {
            return;
        }
        // See the module documentation: a failure costs time, and nothing else.
        if let Ok(mut file) = piko_db_write::AtomicFile::create(&dbpath.join(INDEX_FILE))
            && file.write_all(text.as_bytes()).is_ok()
        {
            let _ = file.commit();
        }
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;

    const WIDE: Abi = Abi { wide: true, machine: 62 };
    const NARROW: Abi = Abi { wide: false, machine: 3 };

    fn needs(names: &[(Abi, &str)]) -> Needs {
        names.iter().map(|(abi, name)| (*abi, (*name).to_owned())).collect()
    }

    fn entry(name: &str) -> EntryName {
        EntryName::parse(name).unwrap()
    }

    /// A database path with these entries.
    fn dbpath(entries: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for entry in entries {
            let entry = dir.path().join("local").join(entry);
            std::fs::create_dir_all(&entry).unwrap();
            std::fs::write(entry.join("files"), "").unwrap();
        }
        dir
    }

    fn entries(dbpath: &Path) -> Vec<String> {
        Index::load(dbpath).0.into_keys().collect()
    }

    fn installed(names: &[(&str, Needs)]) -> Update {
        let incoming = names.iter().map(|(name, needs)| (entry(name), needs.clone())).collect();
        Update { index: None, incoming }
    }

    #[test]
    fn an_index_reads_back_as_written() {
        let db = dbpath(&["bar-1-1", "foo-1:2-1"]);
        let mixed = needs(&[(NARROW, "libc.so.6"), (WIDE, "libbar.so.1"), (WIDE, "libc.so.6")]);
        installed(&[("bar-1-1", Needs::new()), ("foo-1:2-1", mixed.clone())]).write(db.path());

        let index = Index::load(db.path());
        assert_eq!(index.0.get("foo-1:2-1").unwrap().needs, mixed);
        // A package with no program is known to need nothing.
        assert_eq!(index.0.get("bar-1-1").unwrap().needs, Needs::new());
        assert_eq!(Index::parse(&index.render()), Some(index));
    }

    /// Another tool removed one entry and wrote another again. Neither section stays.
    #[test]
    fn a_section_whose_entry_changed_is_dropped() {
        let db = dbpath(&["foo-1-1", "bar-1-1", "baz-1-1"]);
        let all = ["foo-1-1", "bar-1-1", "baz-1-1"].map(|name| (name, Needs::new()));
        installed(&all).write(db.path());
        assert_eq!(entries(db.path()), ["bar-1-1", "baz-1-1", "foo-1-1"]);

        std::fs::remove_dir_all(db.path().join("local/foo-1-1")).unwrap();
        let files = db.path().join("local/bar-1-1/files");
        let before = Stamp::of(files.parent().unwrap());
        // The clock of the change time moves by steps.
        while Stamp::of(files.parent().unwrap()) == before {
            std::fs::write(&files, "").unwrap();
        }
        installed(&[]).write(db.path());
        assert_eq!(entries(db.path()), ["baz-1-1"]);
    }

    /// A name with a line break would forge the section of another package.
    #[test]
    fn a_name_that_would_break_the_format_is_not_recorded() {
        let db = dbpath(&["evil-1-1", "foo-1-1"]);
        for name in ["liba.so\n[foo-1-1 0.0]", "liba.so libb.so", "\u{85}"] {
            let evil = needs(&[(WIDE, name)]);
            installed(&[("evil-1-1", evil), ("foo-1-1", Needs::new())]).write(db.path());
            assert_eq!(entries(db.path()), ["foo-1-1"], "{name:?}");
        }
    }

    /// Cut or changed anywhere, the index is empty or holds whole names only.
    #[test]
    fn a_damaged_index_is_empty() {
        let whole = format!("{HEADER}\n[foo-1-1 5.7]\n64:62 liba.so.1 libb.so.2\n");
        assert_eq!(Index::parse(&whole).unwrap().0.len(), 1);
        for end in 0..whole.len() {
            let cut = whole.get(..end).unwrap();
            let read = Index::parse(cut).unwrap_or_default();
            assert!(read.0.values().all(|section| section.needs.is_empty()), "{cut:?}");
        }
        for damaged in [
            "piko-links 2\n",
            "piko-links 1\n64:62 liba.so\n",
            "piko-links 1\n[../foo-1-1 5.7]\n",
            "piko-links 1\n[foo-1-1 5]\n",
            "piko-links 1\n[foo-1-1 5.7]\n16:62 liba.so\n",
            "piko-links 1\n[foo-1-1 5.7]\n\n",
        ] {
            assert_eq!(Index::parse(damaged), None, "{damaged:?}");
        }
    }
}
