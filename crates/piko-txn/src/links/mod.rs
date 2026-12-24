//! The link check: which packages a transaction leaves without a library they need.
//!
//! A package declares few of the libraries its programs load, so a plan that satisfies every
//! dependency can still break a program. This module compares the libraries before and after the
//! transaction, and reports what the transaction breaks. It says nothing of a library that was
//! already missing: a package can hold a plugin for a program that is not installed.
//!
//! # The two rules
//!
//! - **A removed library.** The transaction deletes a library, by an upgrade or a removal, and a
//!   file that stays needs it. No directory that the file searches holds another copy.
//! - **Another version.** An incoming file needs `libfoo.so.5`, no directory it searches will hold
//!   it, and `libfoo.so.4` is there. That is a package installed on a system that is not up to date.
//!   With no version at all, nothing is said, because the library can be an optional dependency.
//!
//! # What it costs
//!
//! The links of the incoming packages come from the walk that lists their files. The installed
//! files are read only when a library disappears without a successor. Over 78 transactions of a real
//! system, 20 did that. The index then says which packages to read. The first time, it is empty, and
//! every program is read.
//!
//! # What it does not see
//!
//! A symbol missing from a library that keeps its name, a library opened with `dlopen`, and a file
//! that no package owns.
//!
//! # It never stops a transaction
//!
//! Each finding is a [`Problem`], which a frontend shows as a warning.

mod elf;
mod index;
mod search;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::str::FromStr as _;

use alpm_types::Soname;
use piko_db::EntryName;
use piko_db::local::{LocalDatabase, LocalPackage};

use crate::conflict::filelist::FileList;
use crate::error::MAX_SHOWN;
use crate::extract::archive::{Link, LinkKind, Member};
use crate::parallel;
use crate::rootfs::{LastLink, RootDir};

#[doc(hidden)]
pub use elf::{Abi, Elf, Outcome, read_file, read_stream};
use index::Index;
pub(crate) use index::{Needs, Update};
use search::{After, Shipped};

#[cfg(test)]
pub(crate) use elf::tests::Spec;

/// A library that a transaction leaves a package without. The transaction goes on.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum Problem {
    /// The transaction deletes libraries that a package needs, and nothing replaces them.
    #[error(
        "{} needs {}, which this transaction removes{}",
        piko_db::printable(package),
        self::listed(libraries),
        if *foreign { "; no repository holds this package, so rebuild it after the transaction" } else { "" }
    )]
    Removed {
        /// The package that needs them.
        package: String,
        /// The libraries, sorted.
        libraries: Vec<String>,
        /// Whether the package is in no repository, so that only its user can build it again.
        /// `false` when the transaction does not know the repositories, as for a removal.
        foreign: bool,
    },
    /// An incoming package needs a version of a library that the system will not have.
    #[error(
        "{} needs {}, but this system has {}",
        piko_db::printable(package),
        piko_db::printable(needed),
        piko_db::printable(installed)
    )]
    OtherVersion {
        /// The incoming package.
        package: String,
        /// The library it needs.
        needed: String,
        /// The version of it that the system will have.
        installed: String,
    },
    /// A file is too unusual to be read, so nothing is known of the libraries it needs.
    #[error(
        "the libraries that {} of {} needs are not checked",
        piko_db::printable(path),
        piko_db::printable(package)
    )]
    NotChecked {
        /// The package that holds it.
        package: String,
        /// The file, relative to the root.
        path: String,
    },
}

/// The first [`MAX_SHOWN`] of `names`, and how many others there are.
fn listed(names: &[String]) -> String {
    let (shown, more) = self::cut(names);
    if more == 0 { shown } else { format!("{shown} and {more} more") }
}

/// The first [`MAX_SHOWN`] of `names` as one text, and the number of the others.
pub(crate) fn cut(names: &[String]) -> (String, usize) {
    let shown: Vec<String> =
        names.iter().take(MAX_SHOWN).map(|name| piko_db::printable(name).to_string()).collect();
    (shown.join(", "), names.len().saturating_sub(MAX_SHOWN))
}

/// What the files of one incoming package say about libraries, gathered as its archive is read.
#[derive(Clone, Debug, Default)]
pub(crate) struct Collected {
    /// Each dynamic ELF file, by path.
    files: BTreeMap<String, Elf>,
    /// Each link that has the name of a library, with the path it leads to, relative to the root.
    links: BTreeMap<String, String>,
    /// Each other file that has the name of a library.
    others: BTreeSet<String>,
    /// Each ELF file that passes a bound of the reader.
    unread: Vec<String>,
}

impl Collected {
    /// Reads one payload member, before anything else reads its `contents`.
    ///
    /// # Errors
    ///
    /// What `contents` returned.
    pub(crate) fn add(&mut self, member: &Member, contents: &mut dyn Read) -> std::io::Result<()> {
        let Some(path) = member.path.to_str() else { return Ok(()) };
        match &member.link {
            Some(Link { kind, target, .. }) => {
                if self::is_library(path) {
                    let target = match kind {
                        LinkKind::Symbolic if target.is_relative() => {
                            Path::new(search::parent(path)).join(target)
                        }
                        LinkKind::Symbolic | LinkKind::Hard => target.clone(),
                    };
                    self.links.insert(path.to_owned(), search::plain(&target));
                }
            }
            None if path.ends_with('/') => {}
            None => match elf::read_stream(contents)? {
                Outcome::Dynamic(elf) => {
                    self.files.insert(path.to_owned(), elf);
                }
                other => {
                    if self::is_library(path) {
                        self.others.insert(path.to_owned());
                    }
                    if other == Outcome::TooLarge {
                        self.unread.push(path.to_owned());
                    }
                }
            },
        }
        Ok(())
    }

    /// Every library that a file of the package needs.
    fn needs(&self) -> Needs {
        self.files.values().flat_map(self::needs_of).collect()
    }
}

/// The libraries that `elf` needs, as the index holds them.
fn needs_of(elf: &Elf) -> impl Iterator<Item = (Abi, String)> {
    elf.needed.iter().map(|name| (elf.abi, name.clone()))
}

/// Whether `path` has the name of a library: `libfoo.so`, `libfoo.so.1`.
fn is_library(path: &str) -> bool {
    search::name(path).contains(".so")
}

/// One incoming package.
pub(crate) struct Incoming<'a> {
    pub(crate) entry: &'a EntryName,
    pub(crate) collected: &'a Collected,
    /// Every path it lists, whatever `NoExtract` says.
    pub(crate) ships: &'a FileList,
}

/// What [`check`] compares.
pub(crate) struct Input<'a> {
    pub(crate) root: &'a RootDir,
    /// The directory of the index.
    pub(crate) dbpath: &'a Path,
    pub(crate) local: &'a LocalDatabase,
    pub(crate) incoming: Vec<Incoming<'a>>,
    /// The file list of each entry that the transaction replaces or removes, by package name.
    pub(crate) outgoing: Vec<(&'a str, &'a [PathBuf])>,
    /// Whether `NoExtract` keeps a path from being written.
    pub(crate) skips: &'a dyn Fn(&Path) -> bool,
    /// The installed packages that no repository holds.
    pub(crate) foreign: &'a BTreeSet<String>,
    pub(crate) threads: usize,
    pub(crate) cancelled: &'a (dyn Fn() -> bool + Sync),
}

/// The libraries that disappear, by name and kind, with the directories they disappear from.
type Lost = HashMap<(String, Abi), BTreeSet<String>>;

/// The user stopped the check.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Cancelled;

/// Compares the libraries before and after the transaction.
///
/// `scanning` is called before the installed files are read, which is the only long part. The
/// [`Update`] is for the end of the transaction: this function writes nothing.
///
/// # Errors
///
/// [`Cancelled`] when [`Input::cancelled`] answers `true`.
pub(crate) fn check(
    input: &Input<'_>,
    scanning: &mut dyn FnMut(),
) -> std::result::Result<(Vec<Problem>, Update), Cancelled> {
    let mut update = Update::default();
    let shipped = self::shipped(input);
    let deleted: HashSet<&str> = input
        .outgoing
        .iter()
        .flat_map(|(_, files)| files.iter().filter_map(|path| path.to_str()))
        .filter(|path| !path.ends_with('/') && self::is_library(path))
        .filter(|path| {
            !input.incoming.iter().any(|package| package.ships.contains(path))
                || (input.skips)(Path::new(path))
        })
        .collect();
    let mut after = After::new(input.root, shipped, &deleted);

    let lost = self::lost(input.root, &mut after, &deleted);
    let mut removed: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    let mut problems = Vec::new();

    if !lost.is_empty() {
        scanning();
        let index = update.index.insert(Index::load(input.dbpath));
        for user in self::installed_users(input, &lost, index)? {
            let missing = self::missing(&after, &lost, &user.path, &user.elf);
            if !missing.is_empty() {
                removed.entry(user.package).or_default().extend(missing);
            }
        }
    }

    let mut names = None;
    for package in &input.incoming {
        let name = package.entry.name_str();
        update.incoming.push((package.entry.clone(), package.collected.needs()));
        let mut other: BTreeMap<&str, String> = BTreeMap::new();
        for (path, elf) in &package.collected.files {
            if (input.skips)(Path::new(path)) {
                continue;
            }
            let missing = self::missing(&after, &lost, path, elf);
            let directories = after.directories_of(path, elf);
            for needed in &elf.needed {
                if missing.contains(needed) || other.contains_key(needed.as_str()) {
                    continue;
                }
                if directories.iter().any(|directory| after.holds(directory, needed, elf.abi)) {
                    continue;
                }
                let names = names.get_or_insert_with(|| after.system_names());
                if let Some(installed) = self::other_version(&after, names, needed, elf.abi)
                    && !self::was_missing(input.root, path, needed)
                    && !self::is_elsewhere(input, needed)
                {
                    other.insert(needed, installed);
                }
            }
            if !missing.is_empty() {
                removed.entry(name).or_default().extend(missing);
            }
        }
        problems.extend(other.into_iter().map(|(needed, installed)| Problem::OtherVersion {
            package: name.to_owned(),
            needed: needed.to_owned(),
            installed,
        }));
        problems.extend(
            package
                .collected
                .unread
                .iter()
                .map(|path| Problem::NotChecked { package: name.to_owned(), path: path.clone() }),
        );
    }

    let removed = removed.into_iter().map(|(package, libraries)| Problem::Removed {
        package: package.to_owned(),
        libraries: libraries.into_iter().collect(),
        foreign: input.foreign.contains(package),
    });
    Ok((removed.chain(problems).collect(), update))
}

/// What each path will hold that an incoming package writes, for the paths a program can load.
fn shipped<'a>(input: &Input<'a>) -> HashMap<&'a str, Shipped<'a>> {
    let mut shipped = HashMap::new();
    for Incoming { collected, .. } in &input.incoming {
        let files = collected.files.iter().map(|(path, elf)| (path, Shipped::Dynamic(elf)));
        let links = collected.links.iter().map(|(path, target)| (path, Shipped::Link(target)));
        let others = collected.others.iter().map(|path| (path, Shipped::Other));
        for (path, what) in files.chain(links).chain(others) {
            if !(input.skips)(Path::new(path)) {
                shipped.insert(path.as_str(), what);
            }
        }
    }
    shipped
}

/// The libraries among the `deleted` files that leave no copy under the same name in the same
/// directory.
///
/// A program asks for the `DT_SONAME` of a library, not for the name of its file. So the update of
/// `libfoo.so.4.1` to `libfoo.so.4.2` loses nothing, as long as `libfoo.so.4` is there.
fn lost(root: &RootDir, after: &mut After<'_>, deleted: &HashSet<&str>) -> Lost {
    let mut candidates: Vec<(String, String, Abi)> = Vec::new();
    for path in deleted.iter().filter(|path| self::is_library(path)) {
        let file = match root.open_file(Path::new(path), LastLink::Refuse) {
            Ok(file) => {
                after.deletes(&file);
                file
            }
            Err(_) => match root.open_file(Path::new(path), LastLink::Follow) {
                Ok(file) => file,
                Err(_) => continue,
            },
        };
        if let Ok(Outcome::Dynamic(elf)) = elf::read_file(&file) {
            let name = elf.soname.unwrap_or_else(|| search::name(path).to_owned());
            candidates.push((after.real(search::parent(path)), name, elf.abi));
        }
    }
    // Once every deleted file is known, because a link can lead to one of them.
    let mut lost = Lost::new();
    for (directory, name, abi) in candidates {
        if !after.holds(&directory, &name, abi) {
            lost.entry((name, abi)).or_default().insert(directory);
        }
    }
    lost
}

/// The libraries of `lost` that the file at `path` found before the transaction and does not find
/// after it.
fn missing(after: &After<'_>, lost: &Lost, path: &str, elf: &Elf) -> BTreeSet<String> {
    if lost.is_empty() {
        return BTreeSet::new();
    }
    let mut directories = None;
    let mut missing = BTreeSet::new();
    for needed in &elf.needed {
        let Some(from) = lost.get(&(needed.clone(), elf.abi)) else { continue };
        let directories = directories.get_or_insert_with(|| after.directories_of(path, elf));
        if directories.iter().any(|directory| from.contains(directory))
            && !directories.iter().any(|directory| after.holds(directory, needed, elf.abi))
        {
            missing.insert(needed.clone());
        }
    }
    missing
}

/// An installed file that needs a library of [`Lost`].
struct User<'a> {
    package: &'a str,
    path: String,
    elf: Elf,
}

/// The files of the packages that stay which need a library of `lost`.
///
/// `index` says which packages to read, and gets a section for each package it did not know.
fn installed_users<'a>(
    input: &Input<'a>,
    lost: &Lost,
    index: &mut Index,
) -> std::result::Result<Vec<User<'a>>, Cancelled> {
    let is_lost = |(abi, name): &(Abi, String)| lost.contains_key(&(name.clone(), *abi));
    let leaving: HashSet<&str> = input.outgoing.iter().map(|(name, _)| *name).collect();
    let to_read: Vec<&LocalPackage> = input
        .local
        .iter()
        .filter(|package| !leaving.contains(package.name().as_ref()))
        .filter(|package| index.needs_of(package).is_none_or(|needs| needs.iter().any(is_lost)))
        .collect();
    let go_on = || if (input.cancelled)() { Err(Cancelled) } else { Ok(()) };
    let listed = parallel::map_ordered(
        &to_read,
        input.threads,
        |package| go_on().map(|()| self::candidates(package)),
        || {},
    )
    .map_err(|(_, cancelled)| cancelled)?;

    // File by file, not package by package: one large package, such as an office suite, would keep
    // one thread busy while the others wait.
    let files: Vec<(usize, &str)> = listed
        .iter()
        .enumerate()
        .flat_map(|(package, paths)| paths.iter().map(move |path| (package, path.as_str())))
        .collect();
    let read = parallel::map_ordered(
        &files,
        input.threads,
        |(_, path)| {
            go_on()?;
            let file = input.root.open_file(Path::new(path), LastLink::Refuse);
            // A file that passes a bound of the reader was reported when it was installed.
            Ok(match file.and_then(|file| elf::read_file(&file)) {
                Ok(Outcome::Dynamic(elf)) => Some(elf),
                _ => None,
            })
        },
        || {},
    )
    .map_err(|(_, cancelled)| cancelled)?;

    let mut needs = vec![Needs::new(); to_read.len()];
    let mut users = Vec::new();
    for ((position, path), elf) in files.into_iter().zip(read) {
        let (Some(elf), Some(package)) = (elf, to_read.get(position)) else { continue };
        if let Some(needs) = needs.get_mut(position) {
            needs.extend(self::needs_of(&elf));
        }
        if self::needs_of(&elf).any(|need| is_lost(&need)) {
            users.push(User { package: package.name().as_ref(), path: path.to_owned(), elf });
        }
    }
    for (package, needs) in to_read.into_iter().zip(needs) {
        index.insert(package.entry(), package.path(), needs);
    }
    Ok(users)
}

/// The directories whose files are never opened: they hold data, headers, configuration, or code
/// that `ld.so` does not load. `usr/share` is for files that do not depend on the architecture.
const DATA_DIRECTORIES: [&str; 9] = [
    "usr/share/",
    "usr/include/",
    "usr/src/",
    "usr/lib/modules/",
    "usr/lib/firmware/",
    "etc/",
    "var/",
    "boot/",
    "srv/",
];

/// The extensions whose files are never opened.
///
/// A list of what to leave out, not of what to open: a program can have any name, such as
/// `mkfs.ext4`, and a file missing from this list costs one read.
const DATA_EXTENSIONS: [&str; 56] = [
    "a", "bmp", "c", "cc", "cmake", "conf", "cpp", "css", "csv", "dat", "desktop", "el", "elc",
    "gif", "gir", "go", "gz", "h", "hi", "hpp", "html", "jar", "jpg", "js", "json", "la", "lua",
    "md", "mo", "o", "pak", "pc", "pl", "pm", "png", "pod", "py", "pyc", "pyi", "qm", "qml", "rb",
    "rlib", "rs", "service", "sh", "svg", "tcl", "toml", "ts", "ttf", "txt", "typelib", "ui",
    "xml", "zst",
];

/// The files of `package` that can be programs or libraries.
///
/// A file list that cannot be read has none, as in the conflict check.
fn candidates(package: &LocalPackage) -> Vec<String> {
    let mut paths = Vec::new();
    // The text is enough here, and the parse of every list takes 0.7 s for 1245 packages. A line
    // that is not a path names no file.
    let parsed = package.files_may_list(|line| {
        if self::can_be_code(line) {
            paths.push(line.to_owned());
        }
        false
    });
    if parsed {
        paths.clear();
        if let Ok(files) = package.file_list() {
            paths.extend(files.filter(|path| self::can_be_code(path)).map(str::to_owned));
        }
    }
    paths
}

/// Whether the file at `path` can be a program or a library, by its path alone.
fn can_be_code(path: &str) -> bool {
    if path.is_empty()
        || path.ends_with('/')
        || path.contains('\t')
        || DATA_DIRECTORIES.iter().any(|directory| path.starts_with(directory))
    {
        return false;
    }
    let extension = search::name(path).rsplit_once('.').map(|(_, extension)| extension);
    extension.is_none_or(|extension| DATA_EXTENSIONS.binary_search(&extension).is_err())
}

/// Another version of the library `needed` that every program finds after the transaction.
fn other_version(
    after: &After<'_>,
    names: &BTreeMap<String, BTreeSet<&str>>,
    needed: &str,
    abi: Abi,
) -> Option<String> {
    let wanted = Soname::from_str(needed).ok()?;
    wanted.version.as_ref()?;
    let stem = format!("{}.", wanted.name);
    names
        .range(stem.clone()..)
        .take_while(|(name, _)| name.starts_with(&stem))
        .filter(|(name, _)| name.as_str() != needed)
        .filter(|(name, _)| Soname::from_str(name).is_ok_and(|found| found.name == wanted.name))
        .filter(|(name, directories)| {
            directories.iter().any(|directory| after.holds(directory, name, abi))
        })
        // `libfoo.so.4` rather than the file `libfoo.so.4.1.2` it leads to.
        .min_by_key(|(name, _)| name.len())
        .map(|(name, _)| name.clone())
}

/// Whether the file at `path`, before the transaction, already needs `needed`. Nothing deletes the
/// library, or it would be in [`Lost`], so the file does without it already.
fn was_missing(root: &RootDir, path: &str, needed: &str) -> bool {
    let read =
        root.open_file(Path::new(path), LastLink::Refuse).and_then(|file| elf::read_file(&file));
    matches!(read, Ok(Outcome::Dynamic(elf)) if elf.needed.iter().any(|name| name == needed))
}

/// Whether some package holds a file `needed` in any directory. The program that loads the file can
/// add this directory to the search, in a way that the file does not show.
fn is_elsewhere(input: &Input<'_>, needed: &str) -> bool {
    let matches = |path: &str| search::name(path) == needed;
    input.incoming.iter().any(|package| {
        let Collected { files, links, .. } = package.collected;
        files.keys().chain(links.keys()).any(|path| matches(path))
    }) || input.local.iter().any(|package| {
        package.files_may_list(matches)
            && package.file_list().is_ok_and(|mut files| files.any(matches))
    })
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests;
