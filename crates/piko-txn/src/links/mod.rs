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
//! # What refuses the transaction
//!
//! A [`Problem`] for which [`Problem::breaks`] is true refuses it, unless
//! [`crate::Transaction::allow_broken_links`] or an undo lets it go on. Two conditions must hold:
//!
//! - A repository holds the package. The user of another one has to build it again, and needs the new
//!   library for that.
//! - The declared dependencies of the package lead to the package that holds the library. Without
//!   that, the package works on a system that has no such library: a plugin needs it, for example.
//!
//! A package that keeps a library of its own under the same name does not break either: a script can
//! add the directory of that library with `LD_LIBRARY_PATH`, which no file shows.
//!
//! Each other one is a warning.

mod elf;
mod index;
mod requirements;
mod search;

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::str::FromStr as _;

use alpm_types::{RelationOrSoname, Soname};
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
use requirements::Requirements;
use search::{After, Shipped};

/// A library that a transaction leaves a package without.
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
        /// See [`Problem::breaks`].
        breaks: bool,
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
        /// See [`Problem::breaks`].
        breaks: bool,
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

impl Problem {
    /// Whether the package stops working: a repository holds it, and its dependencies lead to the
    /// package that holds the library.
    ///
    /// `false` when the transaction does not know the repositories, as for a removal.
    #[must_use]
    pub const fn breaks(&self) -> bool {
        match self {
            Self::Removed { breaks, .. } | Self::OtherVersion { breaks, .. } => *breaks,
            Self::NotChecked { .. } => false,
        }
    }

    /// The package that the problem is about.
    #[must_use]
    pub fn package(&self) -> &str {
        match self {
            Self::Removed { package, .. }
            | Self::OtherVersion { package, .. }
            | Self::NotChecked { package, .. } => package,
        }
    }
}

/// The number of packages that `problems` name.
pub(crate) fn packages(problems: &[Problem]) -> usize {
    problems.iter().map(Problem::package).collect::<BTreeSet<_>>().len()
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
    /// Each link that can lead to a library or to a directory of libraries, with the path it leads
    /// to, relative to the root.
    links: BTreeMap<String, String>,
    /// Each other file that has the name of a library.
    others: BTreeSet<String>,
    /// Each ELF file that passes a bound of the reader.
    unread: Vec<String>,
    /// The text of each configuration file of `ldconfig`, by path.
    configuration: BTreeMap<String, String>,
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
                if self::is_library(path) || self::can_be_code(path) {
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
            None if search::is_configuration(path) => {
                if let Some(text) = search::read_configuration(contents)? {
                    self.configuration.insert(path.to_owned(), text);
                }
            }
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
    /// Its `depend` entries.
    pub(crate) depends: &'a [RelationOrSoname],
    /// Its `provides` entries.
    pub(crate) provides: &'a [RelationOrSoname],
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
    /// Whether `NoUpgrade` keeps the file at a path as it is.
    pub(crate) keeps: &'a dyn Fn(&Path) -> bool,
    /// The installed and incoming packages that no repository holds. `None` when the repositories
    /// are not known.
    pub(crate) foreign: Option<&'a BTreeSet<String>>,
    pub(crate) threads: usize,
    pub(crate) cancelled: &'a (dyn Fn() -> bool + Sync),
}

impl Input<'_> {
    /// Whether the transaction writes the `path` of an incoming package.
    ///
    /// `NoUpgrade` turns the file that would replace one on disk into a `.pacnew`.
    fn writes(&self, path: &str) -> bool {
        let path = Path::new(path);
        !(self.skips)(path) && !((self.keeps)(path) && self.root.exists_through_links(path))
    }

    /// Whether the transaction deletes the `path` of an entry that it replaces or removes, and
    /// writes nothing there.
    fn deletes(&self, path: &str) -> bool {
        let shipped = || self.incoming.iter().any(|package| package.ships.contains(path));
        !(self.keeps)(Path::new(path)) && ((self.skips)(Path::new(path)) || !shipped())
    }
}

/// Libraries, by name and kind.
type Libraries = BTreeSet<(String, Abi)>;

/// The libraries that disappear, by name and kind.
type Lost<'a> = HashMap<(String, Abi), Vanished<'a>>;

/// Where a library that disappears was.
#[derive(Default)]
struct Vanished<'a> {
    /// The directories it disappears from.
    directories: BTreeSet<String>,
    /// The packages that held it.
    owners: HashSet<&'a str>,
}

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
pub(crate) fn check<'a>(
    input: &Input<'a>,
    scanning: &mut dyn FnMut(),
) -> std::result::Result<(Vec<Problem>, Update), Cancelled> {
    let mut update = Update::default();
    let deleted: HashSet<&str> = input
        .outgoing
        .iter()
        .flat_map(|(_, files)| files.iter().filter_map(|path| path.to_str()))
        .filter(|path| !path.ends_with('/') && self::is_library(path) && input.deletes(path))
        .collect();
    let configuration = input
        .incoming
        .iter()
        .flat_map(|package| &package.collected.configuration)
        .filter(|(path, _)| input.writes(path))
        .map(|(_, text)| text.as_str());
    let mut after = After::new(input.root, self::shipped(input), &deleted, configuration);

    let lost = self::lost(input, &mut after, &deleted);
    let mut removed: BTreeMap<&str, Libraries> = BTreeMap::new();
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

    let judge = Judge::new(input, &after);
    let mut names = None;
    for package in &input.incoming {
        let name = package.entry.name_str();
        update.incoming.push((package.entry.clone(), package.collected.needs()));
        // By the library needed: the version that the system has, and its kind.
        let mut other: BTreeMap<&str, (String, Abi)> = BTreeMap::new();
        for (path, elf) in &package.collected.files {
            if !input.writes(path) {
                continue;
            }
            let missing = self::missing(&after, &lost, path, elf);
            let directories = after.directories_of(path, elf);
            for needed in &elf.needed {
                if missing.contains(&(needed.clone(), elf.abi))
                    || other.contains_key(needed.as_str())
                {
                    continue;
                }
                if directories.iter().any(|directory| after.holds(directory, needed, elf.abi)) {
                    continue;
                }
                let names = names.get_or_insert_with(|| after.system_names());
                // A package can hold it in a directory that the program that loads the file adds to
                // the search, in a way that the file does not show.
                if let Some(installed) = self::other_version(&after, names, needed, elf.abi)
                    && !self::was_missing(input.root, path, needed)
                    && judge.holders(needed, elf.abi).is_empty()
                {
                    other.insert(needed, (installed, elf.abi));
                }
            }
            if !missing.is_empty() {
                removed.entry(name).or_default().extend(missing);
            }
        }
        problems.extend(other.into_iter().map(|(needed, (installed, abi))| {
            Problem::OtherVersion {
                package: name.to_owned(),
                needed: needed.to_owned(),
                breaks: judge.breaks_with(name, &installed, abi),
                installed,
            }
        }));
        problems.extend(
            package
                .collected
                .unread
                .iter()
                .map(|path| Problem::NotChecked { package: name.to_owned(), path: path.clone() }),
        );
    }

    let removed = removed.into_iter().map(|(package, missing)| Problem::Removed {
        package: package.to_owned(),
        breaks: judge.breaks_without(package, &missing, &lost),
        libraries: missing
            .into_iter()
            .map(|(name, _)| name)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect(),
        foreign: judge.is_foreign(package),
    });
    Ok((removed.chain(problems).collect(), update))
}

/// What decides whether a problem refuses the transaction.
///
/// Most transactions have no problem, so each part is made for the first one that asks.
struct Judge<'a, 'b> {
    input: &'b Input<'a>,
    after: &'b After<'b>,
    holders: OnceCell<Holders<'a>>,
    requirements: OnceCell<Requirements<'a>>,
}

impl<'a, 'b> Judge<'a, 'b> {
    fn new(input: &'b Input<'a>, after: &'b After<'b>) -> Self {
        Self { input, after, holders: OnceCell::new(), requirements: OnceCell::new() }
    }

    fn is_foreign(&self, package: &str) -> bool {
        self.input.foreign.is_some_and(|foreign| foreign.contains(package))
    }

    /// Whether `package` stops working without `missing`: it leads to a package that held one of
    /// them, and has no copy of its own.
    fn breaks_without(&self, package: &'a str, missing: &Libraries, lost: &Lost<'a>) -> bool {
        missing.iter().any(|key @ (name, abi)| {
            lost.get(key).is_some_and(|from| self.leads_to(package, &from.owners))
                && !self.holders(name, *abi).contains(package)
        })
    }

    /// Whether `package` stops working with the library `installed`: it leads to a package that
    /// holds it.
    fn breaks_with(&self, package: &'a str, installed: &str, abi: Abi) -> bool {
        self.is_in_repository(package) && self.leads_to(package, &self.holders(installed, abi))
    }

    fn is_in_repository(&self, package: &str) -> bool {
        self.input.foreign.is_some() && !self.is_foreign(package)
    }

    fn leads_to(&self, package: &'a str, owners: &HashSet<&str>) -> bool {
        self.is_in_repository(package)
            && self
                .requirements
                .get_or_init(|| Requirements::new(self.input))
                .lead_to(package, owners)
    }

    /// The packages that hold the library `name` of the kind `abi` after the transaction, in any
    /// directory.
    fn holders(&self, name: &str, abi: Abi) -> HashSet<&'a str> {
        self.holders.get_or_init(|| Holders::new(self.input)).of(self.after, name, abi)
    }
}

/// The paths of each library that a package holds after the transaction, with the package, by the
/// name of the library.
struct Holders<'a>(HashMap<String, Vec<(&'a str, String)>>);

impl<'a> Holders<'a> {
    /// Reads the file list of every package that stays, once.
    fn new(input: &Input<'a>) -> Self {
        let mut held: HashMap<String, Vec<(&'a str, String)>> = HashMap::new();
        let mut add = |package: &'a str, path: String| {
            held.entry(search::name(&path).to_owned()).or_default().push((package, path));
        };
        for package in &input.incoming {
            let Collected { files, links, .. } = package.collected;
            for path in files.keys().chain(links.keys()) {
                if self::is_library(path) && input.writes(path) {
                    add(package.entry.name_str(), path.clone());
                }
            }
        }
        let leaving: HashSet<&str> = input.outgoing.iter().map(|(name, _)| *name).collect();
        for package in input.local.iter().filter(|each| !leaving.contains(each.name().as_ref())) {
            for path in self::listed_paths(package, &self::is_library).unwrap_or_default() {
                add(package.name().as_ref(), path);
            }
        }
        Self(held)
    }

    fn of(&self, after: &After<'_>, name: &str, abi: Abi) -> HashSet<&'a str> {
        let held = self.0.get(name).into_iter().flatten();
        held.filter(|(_, path)| after.holds(&after.real(search::parent(path)), name, abi))
            .map(|(package, _)| *package)
            .collect()
    }
}

/// What each path will hold that an incoming package writes, for the paths a program can load.
fn shipped<'a>(input: &Input<'a>) -> HashMap<&'a str, Shipped<'a>> {
    let mut shipped = HashMap::new();
    for Incoming { collected, .. } in &input.incoming {
        let files = collected.files.iter().map(|(path, elf)| (path, Shipped::Dynamic(elf)));
        let links = collected.links.iter().map(|(path, target)| (path, Shipped::Link(target)));
        let others = collected.others.iter().map(|path| (path, Shipped::Other));
        for (path, what) in files.chain(links).chain(others) {
            if input.writes(path) {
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
fn lost<'a>(input: &Input<'a>, after: &mut After<'_>, deleted: &HashSet<&str>) -> Lost<'a> {
    let root = input.root;
    let mut candidates: Vec<(&str, String, Abi)> = Vec::new();
    for path in deleted {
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
            candidates.push((path, name, elf.abi));
        }
    }
    // Once every deleted file is known, because a link can lead to one of them.
    let mut lost = Lost::new();
    for (path, name, abi) in candidates {
        let directory = search::parent(path);
        if !after.holds(&after.real(directory), &name, abi) {
            let vanished = lost.entry((name, abi)).or_default();
            vanished.directories.insert(after.former(directory));
            let holds = |files: &[PathBuf]| files.iter().any(|file| file == Path::new(path));
            vanished.owners.extend(
                input.outgoing.iter().filter(|(_, files)| holds(files)).map(|(owner, _)| *owner),
            );
        }
    }
    lost
}

/// The libraries of `lost` that the file at `path` found before the transaction and does not find
/// after it.
fn missing(after: &After<'_>, lost: &Lost<'_>, path: &str, elf: &Elf) -> Libraries {
    let mut missing = Libraries::new();
    if lost.is_empty() {
        return missing;
    }
    let mut searched = None;
    for needed in &elf.needed {
        let key = (needed.clone(), elf.abi);
        let Some(from) = lost.get(&key) else { continue };
        let (before, now) = searched.get_or_insert_with(|| {
            (after.former_directories_of(path, elf), after.directories_of(path, elf))
        });
        if before.iter().any(|directory| from.directories.contains(directory))
            && !now.iter().any(|directory| after.holds(directory, needed, elf.abi))
        {
            missing.insert(key);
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
/// `index` says which packages to read, and gets a section for each package it did not know. A
/// package with a file that could not be read gets none: the file can need a library that the section
/// would not name.
fn installed_users<'a>(
    input: &Input<'a>,
    lost: &Lost<'_>,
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
        |package| go_on().map(|()| self::listed_paths(package, &self::can_be_code)),
        || {},
    )
    .map_err(|(_, cancelled)| cancelled)?;

    // File by file, not package by package: one large package, such as an office suite, would keep
    // one thread busy while the others wait.
    let files: Vec<(usize, &str)> = listed
        .iter()
        .enumerate()
        .flat_map(|(package, paths)| {
            paths.iter().flatten().map(move |path| (package, path.as_str()))
        })
        .collect();
    let read = parallel::map_ordered(
        &files,
        input.threads,
        |(_, path)| {
            go_on()?;
            let file = input.root.open_file(Path::new(path), LastLink::Refuse);
            Ok(match file.and_then(|file| elf::read_file(&file)) {
                Ok(Outcome::Dynamic(elf)) => Installed::Dynamic(elf),
                // A file that passes a bound of the reader was reported when it was installed.
                Ok(Outcome::NotDynamic | Outcome::TooLarge) => Installed::NeedsNothing,
                Err(error) if self::is_no_file(&error) => Installed::NeedsNothing,
                Err(_) => Installed::Unreadable,
            })
        },
        || {},
    )
    .map_err(|(_, cancelled)| cancelled)?;

    // `None` for a package that the index must not describe.
    let mut needs: Vec<Option<Needs>> =
        listed.iter().map(|paths| paths.as_ref().map(|_| Needs::new())).collect();
    let mut users = Vec::new();
    for ((position, path), read) in files.into_iter().zip(read) {
        let (Some(needs), Some(package)) = (needs.get_mut(position), to_read.get(position)) else {
            continue;
        };
        match read {
            Installed::Dynamic(elf) => {
                if let Some(needs) = needs {
                    needs.extend(self::needs_of(&elf));
                }
                if self::needs_of(&elf).any(|need| is_lost(&need)) {
                    let package = package.name().as_ref();
                    users.push(User { package, path: path.to_owned(), elf });
                }
            }
            Installed::NeedsNothing => {}
            // `NoExtract` explains a file that is not there.
            Installed::Unreadable if (input.skips)(Path::new(path)) => {}
            Installed::Unreadable => *needs = None,
        }
    }
    for (package, needs) in to_read.into_iter().zip(needs) {
        if let Some(needs) = needs {
            index.insert(package.entry(), package.path(), needs);
        }
    }
    Ok(users)
}

/// What the read of an installed file gave.
enum Installed {
    Dynamic(Elf),
    /// The file needs no library.
    NeedsNothing,
    /// The file is absent, or the system could not read it.
    Unreadable,
}

/// Whether [`RootDir::open_file`] refused a path that holds a link, a directory or a device. The
/// file that a link leads to is listed under its own path.
fn is_no_file(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::InvalidInput
        || error.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error())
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

/// The files of `package` that `wanted` accepts. `None` when its file list cannot be read.
fn listed_paths(package: &LocalPackage, wanted: &dyn Fn(&str) -> bool) -> Option<Vec<String>> {
    let mut paths = Vec::new();
    // The text is enough here, and the parse of every list takes 0.7 s for 1245 packages.
    let is_header = |line: &str| line.starts_with('%') && line.ends_with('%');
    let parsed = package.files_may_list(|line| {
        if !is_header(line) && wanted(line) {
            paths.push(line.to_owned());
        }
        false
    });
    if parsed {
        let files = package.file_list().ok()?;
        return Some(files.filter(|path| wanted(path)).map(str::to_owned).collect());
    }
    Some(paths)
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

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests;
