//! `piko check-updates` against this machine's `/etc/pacman.conf` and its mirrors.
//!
//! ```bash
//! cargo test -p piko --test check_updates_real_system -- --ignored
//! ```

#![expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]

use std::path::Path;
use std::process::{Command, Output};

/// The name, size and date of each file of the system's `sync` directory.
fn system_databases() -> Vec<(std::ffi::OsString, u64, std::time::SystemTime)> {
    let mut files: Vec<_> = std::fs::read_dir("/var/lib/pacman/sync")
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let metadata = entry.metadata().unwrap();
            (entry.file_name(), metadata.len(), metadata.modified().unwrap())
        })
        .collect();
    files.sort();
    files
}

fn check_updates(cache: &Path, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_piko"))
        .args(["check-updates", "--quiet"])
        .args(extra)
        .env("LC_ALL", "C")
        .env("XDG_CACHE_HOME", cache)
        .output()
        .unwrap()
}

/// A check needs no root, downloads each database into the cache directory, and changes none of
/// the system's. `--norefresh` then gives the same answer from the copies.
#[test]
#[ignore = "downloads the databases of this machine's repositories"]
fn a_check_downloads_into_the_cache_directory_alone() {
    let cache = tempfile::tempdir().unwrap();
    let before = system_databases();

    let checked = check_updates(cache.path(), &[]);

    assert!(checked.status.success(), "{checked:?}");
    assert!(cache.path().join("piko/updates/sync/core.db").is_file());
    assert_eq!(system_databases(), before);

    let again = check_updates(cache.path(), &["--norefresh"]);
    assert!(again.status.success(), "{again:?}");
    assert_eq!(again.stdout, checked.stdout);
}

/// `--norefresh` downloads nothing, and makes no cache directory.
#[test]
#[ignore = "reads this machine's databases"]
fn norefresh_downloads_nothing() {
    let cache = tempfile::tempdir().unwrap();

    let checked = check_updates(cache.path(), &["--norefresh"]);

    assert!(checked.status.success(), "{checked:?}");
    assert_eq!(std::fs::read_dir(cache.path()).unwrap().count(), 0);
}
