//! Where the dynamic linker looks for a library, and what it finds there after the transaction.
//!
//! `ld.so` searches the directories a file names (`DT_RPATH`, `DT_RUNPATH`), then the ones of
//! `/etc/ld.so.conf`, then its default ones. The order decides which copy it loads, not whether it
//! finds one, so the order plays no part here.
//!
//! A transaction can change where `ld.so` looks: a package ships a file of `ld.so.conf.d`, or a link
//! to a directory with a version in its name. So a directory has a real path before the transaction
//! ([`After::former`]) and one after it ([`After::real`]).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Component, Path, PathBuf};

use super::elf::{self, Abi, Elf};
use crate::conflict::Overwrite;
use crate::rootfs::{LastLink, RootDir};

/// The directories `ld.so` searches with no configuration. The second and the fourth are links to
/// the first on Arch Linux.
const DEFAULT: [&str; 4] = ["usr/lib", "usr/lib64", "lib", "lib64"];

/// The configuration of `ldconfig`, relative to the root.
const CONFIGURATION: &str = "etc/ld.so.conf";

/// The directory of the other configuration files, which `ld.so.conf` includes.
const CONFIGURATIONS: &str = "etc/ld.so.conf.d/";

/// The most bytes read from one configuration file, and the most files read.
const MAX_CONFIGURATION: u64 = 1024 * 1024;
const MAX_CONFIGURATIONS: usize = 1000;

/// The most names read in one directory. `usr/lib` holds about 8000.
const MAX_NAMES: usize = 1_000_000;

/// The longest chain of links followed in the incoming packages. The kernel follows 40.
const MAX_LINKS: usize = 40;

/// What an incoming package puts at a path.
#[derive(Clone, Copy, Debug)]
pub(super) enum Shipped<'a> {
    /// A dynamic ELF file.
    Dynamic(&'a Elf),
    /// A link to this path, relative to the root.
    Link(&'a str),
    /// Another file, such as the text file that stands for `libc.so` at link time.
    Other,
}

/// The files of the root as the transaction leaves them.
pub(super) struct After<'a> {
    root: &'a RootDir,
    /// The root with every link followed, to compare a resolved directory with.
    canonical: PathBuf,
    /// What the incoming packages write.
    shipped: HashMap<&'a str, Shipped<'a>>,
    /// The libraries the transaction deletes, by path.
    deleted: &'a HashSet<&'a str>,
    /// The files at those paths, by device and inode. A link that no package owns can lead to one.
    deleted_files: HashSet<(u64, u64)>,
    /// The files that `ldconfig` will make a link to, by the path of the link.
    linked: HashSet<(String, Abi)>,
    /// The directories every program searches after the transaction.
    system: Vec<String>,
    /// The directories every program searched before it.
    former_system: Vec<String>,
    directories: RefCell<HashMap<String, String>>,
    former: RefCell<HashMap<String, String>>,
    found: RefCell<HashMap<(String, Abi), bool>>,
}

impl<'a> After<'a> {
    /// `configuration` is the text of each configuration file that the incoming packages write.
    pub(super) fn new<'b>(
        root: &'a RootDir,
        shipped: HashMap<&'a str, Shipped<'a>>,
        deleted: &'a HashSet<&'a str>,
        configuration: impl Iterator<Item = &'b str>,
    ) -> Self {
        let canonical =
            std::fs::canonicalize(root.path()).unwrap_or_else(|_| root.path().to_path_buf());
        let mut after = Self {
            root,
            canonical,
            shipped,
            deleted,
            deleted_files: HashSet::new(),
            linked: HashSet::new(),
            system: Vec::new(),
            former_system: Vec::new(),
            directories: RefCell::default(),
            former: RefCell::default(),
            found: RefCell::default(),
        };
        let default = || DEFAULT.into_iter().map(str::to_owned);
        let installed = after.configured();
        after.former_system =
            self::distinct(default().chain(installed.clone()).map(|each| after.former(&each)));
        // An installed file that the transaction replaces still counts: `ldconfig` can read it, when
        // the user changed it and the new one is a `.pacnew`.
        let incoming = configuration.flat_map(|text| self::parse(text).directories);
        after.system = self::distinct(
            default().chain(installed).chain(incoming).map(|each| after.real(&each)),
        );
        after.linked = after.links_to_make();
        after
    }

    /// The links that `ldconfig` will make to the incoming libraries, one for each `DT_SONAME`.
    ///
    /// It reads the directories that every program searches, and the files with the name of a
    /// library.
    fn links_to_make(&self) -> HashSet<(String, Abi)> {
        let mut links = HashSet::new();
        for (path, shipped) in &self.shipped {
            let Shipped::Dynamic(Elf { abi, soname: Some(soname), .. }) = shipped else { continue };
            let file = self::name(path);
            if file.starts_with("lib") && file.contains(".so") && file != soname {
                let directory = self.real(self::parent(path));
                if self.system.contains(&directory) {
                    links.insert((self::join(&directory, soname), *abi));
                }
            }
        }
        links
    }

    /// Records that the transaction deletes `file`.
    pub(super) fn deletes(&mut self, file: &std::fs::File) {
        if let Ok(metadata) = file.metadata() {
            self.deleted_files.insert((metadata.dev(), metadata.ino()));
        }
    }

    /// The directories of the installed `ld.so.conf`, relative to the root.
    ///
    /// A file that cannot be read adds nothing, as in `ldconfig`.
    fn configured(&self) -> Vec<String> {
        let mut directories = Vec::new();
        let mut seen = HashSet::new();
        let mut waiting = vec![PathBuf::from(CONFIGURATION)];
        while let Some(path) = waiting.pop() {
            if seen.len() >= MAX_CONFIGURATIONS || !seen.insert(path.clone()) {
                continue;
            }
            let Ok(mut file) = self.root.open_file(&path, LastLink::Follow) else { continue };
            let Ok(Some(text)) = self::read_configuration(&mut file) else { continue };
            let Configuration { directories: named, includes } = self::parse(&text);
            directories.extend(named);
            for pattern in includes {
                waiting.extend(self.included(&path, &pattern));
            }
        }
        directories
    }

    /// The files an `include` line of the file at `from` names, relative to the root.
    fn included(&self, from: &Path, pattern: &str) -> Vec<PathBuf> {
        let pattern = match pattern.strip_prefix('/') {
            Some(absolute) => PathBuf::from(absolute),
            None => from.parent().unwrap_or(Path::new("")).join(pattern),
        };
        let root = Overwrite::exact_pattern(&self.canonical.to_string_lossy());
        let pattern = format!("{}/{}", root.trim_end_matches('/'), pattern.to_string_lossy());
        piko_db::glob::expand(&pattern)
            .into_iter()
            .filter_map(|path| path.strip_prefix(&self.canonical).map(Path::to_path_buf).ok())
            .collect()
    }

    /// `directory`, relative to the root, with the links on disk followed.
    ///
    /// Packages list the real directory, `usr/lib`, where a file can name `/lib64`. A directory that
    /// is not there yet, or that leads out of the root, keeps its spelling without its `..`.
    pub(super) fn former(&self, directory: &str) -> String {
        if let Some(known) = self.former.borrow().get(directory) {
            return known.clone();
        }
        let resolved = std::fs::canonicalize(self.canonical.join(directory))
            .ok()
            .and_then(|path| Some(path.strip_prefix(&self.canonical).ok()?.to_str()?.to_owned()));
        let real = resolved.unwrap_or_else(|| self::plain(Path::new(directory)));
        self.former.borrow_mut().insert(directory.to_owned(), real.clone());
        real
    }

    /// [`Self::former`], with the links that the incoming packages write in place of those on disk.
    pub(super) fn real(&self, directory: &str) -> String {
        if let Some(known) = self.directories.borrow().get(directory) {
            return known.clone();
        }
        let mut real = String::new();
        let mut links = 0_usize;
        let mut waiting: Vec<&str> = directory.split('/').rev().collect();
        while let Some(part) = waiting.pop() {
            match part {
                "" | "." => {}
                ".." => real = self::parent(&real).to_owned(),
                part => {
                    let path = self::join(&real, part);
                    match self.shipped.get(path.as_str()) {
                        // The target is relative to the root.
                        Some(Shipped::Link(target)) if links < MAX_LINKS => {
                            links = links.saturating_add(1);
                            real.clear();
                            waiting.extend(target.split('/').rev());
                        }
                        _ => real = self.former(&path),
                    }
                }
            }
        }
        self.directories.borrow_mut().insert(directory.to_owned(), real.clone());
        real
    }

    /// The directories where `ld.so` looks for what the file at `path` needs.
    pub(super) fn directories_of(&self, path: &str, elf: &Elf) -> Vec<String> {
        self::searched(path, elf, &self.system, &|directory| self.real(directory))
    }

    /// The directories where `ld.so` looked before the transaction.
    pub(super) fn former_directories_of(&self, path: &str, elf: &Elf) -> Vec<String> {
        self::searched(path, elf, &self.former_system, &|directory| self.former(directory))
    }

    /// Whether `directory` holds a library `name` of the kind `abi`.
    ///
    /// A file whose kind cannot be read counts as one: this decides what to warn about, and a doubt
    /// is not a broken program.
    pub(super) fn holds(&self, directory: &str, name: &str, abi: Abi) -> bool {
        let key = (self::join(directory, name), abi);
        if let Some(known) = self.found.borrow().get(&key) {
            return *known;
        }
        let holds = self.linked.contains(&key) || self.lookup(&key.0, abi);
        self.found.borrow_mut().insert(key, holds);
        holds
    }

    fn lookup(&self, path: &str, abi: Abi) -> bool {
        let mut path = path.to_owned();
        for _ in 0..MAX_LINKS {
            match self.shipped.get(path.as_str()) {
                Some(Shipped::Dynamic(elf)) => return elf.abi == abi,
                Some(Shipped::Other) => return true,
                Some(Shipped::Link(target)) => {
                    path = self::join(&self.real(self::parent(target)), self::name(target));
                }
                None => {
                    if self.deleted.contains(path.as_str()) {
                        return false;
                    }
                    let Ok(file) = self.root.open_file(Path::new(&path), LastLink::Follow) else {
                        return false;
                    };
                    let deleted = file.metadata().is_ok_and(|metadata| {
                        self.deleted_files.contains(&(metadata.dev(), metadata.ino()))
                    });
                    return !deleted && elf::abi_of(&file).is_none_or(|found| found == abi);
                }
            }
        }
        false
    }

    /// Every name in the directories that each program searches, on disk or incoming, with the
    /// directory it is in.
    ///
    /// [`Self::holds`] says whether one is still there after the transaction.
    pub(super) fn system_names(&self) -> BTreeMap<String, BTreeSet<&str>> {
        let mut names: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
        for directory in &self.system {
            let listing = self
                .root
                .resolve_parent(&Path::new(directory).join("name"))
                .ok()
                .and_then(|resolved| resolved.list_directory(MAX_NAMES).ok());
            for name in listing.into_iter().flatten().filter_map(|name| name.into_string().ok()) {
                names.entry(name).or_default().insert(directory);
            }
        }
        for path in self.shipped.keys() {
            if let Some(directory) = self.system.iter().find(|system| *system == self::parent(path))
            {
                names.entry(self::name(path).to_owned()).or_default().insert(directory);
            }
        }
        names
    }
}

/// The directories that `elf`, the file at `path`, adds to the search, then those of `system`.
fn searched(
    path: &str,
    elf: &Elf,
    system: &[String],
    real: &dyn Fn(&str) -> String,
) -> Vec<String> {
    let origin = || real(self::parent(path));
    let library = if elf.abi.wide { "lib" } else { "lib32" };
    let own = elf.search.iter().filter_map(|entry| {
        let mut entry = entry.clone();
        for (token, value) in [("ORIGIN", None), ("LIB", Some(library))] {
            for spelled in [format!("${{{token}}}"), format!("${token}")] {
                if entry.contains(&spelled) {
                    let value = value.map_or_else(|| format!("/{}", origin()), str::to_owned);
                    entry = entry.replace(&spelled, &value);
                }
            }
        }
        // A relative entry depends on the directory a program is started from, and `$PLATFORM` on
        // the processor.
        let absolute = entry.strip_prefix('/').filter(|entry| !entry.contains('$'))?;
        Some(real(absolute.trim_start_matches('/')))
    });
    own.chain(system.iter().cloned()).collect()
}

/// Whether `ldconfig` reads the file at `path`, of an incoming package.
///
/// The `ld.so.conf` of Arch Linux includes `ld.so.conf.d/*.conf`.
pub(super) fn is_configuration(path: &str) -> bool {
    path == CONFIGURATION || (path.starts_with(CONFIGURATIONS) && path.ends_with(".conf"))
}

/// The text of a configuration file. `None` when it is not UTF-8.
pub(super) fn read_configuration(contents: &mut dyn Read) -> std::io::Result<Option<String>> {
    let mut bytes = Vec::new();
    contents.take(MAX_CONFIGURATION).read_to_end(&mut bytes)?;
    Ok(String::from_utf8(bytes).ok())
}

/// What a configuration file of `ldconfig` says.
#[derive(Default)]
struct Configuration {
    /// Directories, relative to the root.
    directories: Vec<String>,
    /// The patterns of its `include` lines.
    includes: Vec<String>,
}

fn parse(text: &str) -> Configuration {
    let mut configuration = Configuration::default();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if let Some(patterns) =
            line.strip_prefix("include").filter(|rest| rest.starts_with([' ', '\t']))
        {
            configuration.includes.extend(patterns.split_whitespace().map(str::to_owned));
        } else if let Some(directory) = line.strip_prefix('/') {
            // `ldconfig` accepts `=<library type>` after a directory.
            let directory = directory.split('=').next().unwrap_or_default();
            configuration.directories.push(directory.trim_end().to_owned());
        }
    }
    configuration
}

/// `directories` in order, each one once.
fn distinct(directories: impl Iterator<Item = String>) -> Vec<String> {
    let mut distinct = Vec::new();
    for directory in directories {
        if !distinct.contains(&directory) {
            distinct.push(directory);
        }
    }
    distinct
}

/// The directory of `path`, or an empty text for a path of one component.
pub(super) fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

/// The last component of `path`.
pub(super) fn name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

/// `name` in `directory`, both relative to the root.
pub(super) fn join(directory: &str, name: &str) -> String {
    if directory.is_empty() { name.to_owned() } else { format!("{directory}/{name}") }
}

/// `path` relative to the root, with its `.` and `..` taken out by their spelling alone.
pub(super) fn plain(path: &Path) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.extend(part.to_str()),
            Component::ParentDir => {
                parts.pop();
            }
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
        }
    }
    parts.join("/")
}
