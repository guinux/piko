//! The link check against this machine: its ELF reader against `readelf`, and its rules on the
//! packages that are installed.
//!
//! ```text
//! cargo test -p piko-txn --test links_real_system -- --ignored --nocapture
//! ```
//!
//! Nothing is written outside a temporary directory: the transaction stops at `verify`.

#![expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]

use std::{collections::BTreeMap, path::Path, process::Command};

use alpm_types::{PackageFileName, PackageInstallReason};
use piko_db_write::DbLock;
use piko_txn::{
    CacheDirSource, PackageSource as _, Step, Transaction, Verification,
    links::{Outcome, read_file, read_stream},
};

const CACHE: &str = "/var/cache/pacman/pkg";
const DBPATH: &str = "/var/lib/pacman";

/// What `readelf -d` says of a file: its needs, its soname, its search paths.
#[derive(Debug, Default, Eq, PartialEq)]
struct Said {
    needed: Vec<String>,
    soname: Option<String>,
    search: Vec<String>,
}

/// Runs `readelf` once over `files`, and returns what it says of each one with a dynamic section.
fn readelf(files: &[String]) -> BTreeMap<String, Said> {
    let output =
        Command::new("readelf").env("LC_ALL", "C").args(["-d", "-W", "--"]).args(files).output();
    let text = String::from_utf8_lossy(&output.unwrap().stdout).into_owned();
    let mut said = BTreeMap::new();
    let mut file = String::new();
    for line in text.lines() {
        if let Some(name) = line.strip_prefix("File: ") {
            file = name.to_owned();
        } else if line.starts_with("Dynamic section at") {
            said.insert(file.clone(), Said::default());
        } else if let Some((head, value)) = line.split_once(": [")
            && let Some(entry) = said.get_mut(&file)
        {
            let value = value.strip_suffix(']').unwrap().to_owned();
            if head.contains("(NEEDED)") {
                entry.needed.push(value);
            } else if head.contains("(SONAME)") {
                entry.soname = Some(value);
            } else if head.contains("(RUNPATH)") || head.contains("(RPATH)") {
                let paths = value.split(':').filter(|path| !path.is_empty());
                entry.search.extend(paths.map(str::to_owned));
            }
        }
    }
    said
}

#[test]
#[ignore = "requires a real system and readelf"]
fn the_elf_reader_agrees_with_readelf() {
    let mut files = Vec::new();
    for directory in ["/usr/bin", "/usr/lib", "/usr/lib32"] {
        let Ok(entries) = std::fs::read_dir(directory) else { continue };
        for entry in entries.map(Result::unwrap) {
            if entry.file_type().unwrap().is_file() && std::fs::File::open(entry.path()).is_ok() {
                files.extend(entry.path().to_str().map(str::to_owned));
            }
        }
    }
    let mut compared = 0_usize;
    for batch in files.chunks(500) {
        let theirs = readelf(batch);
        for path in batch {
            let file = std::fs::File::open(path).unwrap();
            let ours = read_file(&file).unwrap();
            // A file read as a stream gives the same answer as one read by offset.
            assert_eq!(read_stream(&mut &file).unwrap(), ours, "{path}");
            match ours {
                Outcome::Dynamic(elf) => {
                    let ours = Said { needed: elf.needed, soname: elf.soname, search: elf.search };
                    assert_eq!(Some(&ours), theirs.get(path), "{path}");
                    compared += 1;
                }
                other => {
                    assert_eq!(other, Outcome::NotDynamic, "{path}");
                    assert!(!theirs.contains_key(path), "{path}");
                }
            }
        }
    }
    eprintln!("{compared} files agree with readelf, of {}", files.len());
    assert!(compared > 0);
}

/// To install again what is installed breaks nothing, so any finding is a false one.
#[test]
#[ignore = "requires a real pacman database and package cache"]
fn installing_the_installed_packages_again_reports_nothing() {
    let local = piko_db::local::LocalDatabase::open(Path::new(DBPATH).join("local")).unwrap();
    let source = CacheDirSource::new([Path::new(CACHE).to_path_buf()]).unwrap();
    let mut steps = Vec::new();
    for package in local.iter() {
        let desc = package.desc().unwrap();
        let name = format!("{}-{}.pkg.tar.zst", package.entry().as_str(), desc.architecture());
        let Ok(file) = name.parse::<PackageFileName>() else { continue };
        let small = std::fs::metadata(Path::new(CACHE).join(&name))
            .is_ok_and(|metadata| metadata.len() < 4 * 1024 * 1024);
        if small && source.contains(&file) {
            steps.push(Step::Install { package: file, reason: PackageInstallReason::Explicit });
        }
    }
    assert!(!steps.is_empty());
    let count = steps.len();

    // A database directory of our own, for the lock, that reads the entries of the real one.
    let dbpath = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(Path::new(DBPATH).join("local"), dbpath.path().join("local"))
        .unwrap();
    let lock = DbLock::acquire(dbpath.path()).unwrap();
    let verified = Transaction::new(Path::new("/"), dbpath.path(), steps, Verification::Disabled)
        .verify(&lock, &source)
        .unwrap();
    assert_eq!(verified.link_problems(), []);
    eprintln!("{count} packages leave every library in place");
}
