//! Where the dynamic linker looks for a library, and what it finds there after the transaction.
//!
//! `ld.so` searches the directories a file names (`DT_RPATH`, `DT_RUNPATH`), then the ones of
//! `/etc/ld.so.conf`, then its default ones. The order decides which copy it loads, not whether it
//! finds one, so the order plays no part here.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read as _;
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
    /// The directories every program searches.
    system: Vec<String>,
    directories: RefCell<HashMap<String, String>>,
    found: RefCell<HashMap<(String, Abi), bool>>,
}

impl<'a> After<'a> {
    pub(super) fn new(
        root: &'a RootDir,
        shipped: HashMap<&'a str, Shipped<'a>>,
        deleted: &'a HashSet<&'a str>,
    ) -> Self {
        let canonical =
            std::fs::canonicalize(root.path()).unwrap_or_else(|_| root.path().to_path_buf());
        let mut after = Self {
            root,
            canonical,
            shipped,
            deleted,
            deleted_files: HashSet::new(),
            system: Vec::new(),
            directories: RefCell::default(),
            found: RefCell::default(),
        };
        let configured = after.configured();
        let mut system = Vec::new();
        for directory in DEFAULT.into_iter().map(str::to_owned).chain(configured) {
            let directory = after.real(&directory);
            if !system.contains(&directory) {
                system.push(directory);
            }
        }
        after.system = system;
        after
    }

    /// Records that the transaction deletes `file`.
    pub(super) fn deletes(&mut self, file: &std::fs::File) {
        if let Ok(metadata) = file.metadata() {
            self.deleted_files.insert((metadata.dev(), metadata.ino()));
        }
    }

    /// The directories of `ld.so.conf`, relative to the root.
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
            let mut text = String::new();
            let Ok(file) = self.root.open_file(&path, LastLink::Follow) else { continue };
            if file.take(MAX_CONFIGURATION).read_to_string(&mut text).is_err() {
                continue;
            }
            for line in text.lines() {
                let line = line.split('#').next().unwrap_or_default().trim();
                if let Some(patterns) =
                    line.strip_prefix("include").filter(|rest| rest.starts_with([' ', '\t']))
                {
                    for pattern in patterns.split_whitespace() {
                        waiting.extend(self.included(&path, pattern));
                    }
                } else if let Some(directory) = line.strip_prefix('/') {
                    // `ldconfig` accepts `=<library type>` after a directory.
                    let directory = directory.split('=').next().unwrap_or_default();
                    directories.push(directory.trim_end().to_owned());
                }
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

    /// `directory`, relative to the root, with its links followed.
    ///
    /// Packages list the real directory, `usr/lib`, where a file can name `/lib64`. A directory that
    /// is not there yet, or that leads out of the root, keeps its spelling without its `..`.
    pub(super) fn real(&self, directory: &str) -> String {
        if let Some(known) = self.directories.borrow().get(directory) {
            return known.clone();
        }
        let resolved = std::fs::canonicalize(self.canonical.join(directory))
            .ok()
            .and_then(|path| Some(path.strip_prefix(&self.canonical).ok()?.to_str()?.to_owned()));
        let real = resolved.unwrap_or_else(|| self::plain(Path::new(directory)));
        self.directories.borrow_mut().insert(directory.to_owned(), real.clone());
        real
    }

    /// The directories where `ld.so` looks for what the file at `path` needs.
    pub(super) fn directories_of(&self, path: &str, elf: &Elf) -> Vec<String> {
        let origin = || self.real(self::parent(path));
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
            // A relative entry depends on the directory a program is started from, and `$PLATFORM`
            // on the processor.
            let absolute = entry.strip_prefix('/').filter(|entry| !entry.contains('$'))?;
            Some(self.real(absolute.trim_start_matches('/')))
        });
        own.chain(self.system.iter().cloned()).collect()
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
        let holds = self.lookup(&key.0, abi);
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
