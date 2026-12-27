//! A destination named by a bare file name, in the current directory.
//!
//! The current directory belongs to the process, so this file holds one test.

#![expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]

use std::{io::Write as _, path::Path};

use piko_db::{Limits, local::LocalDatabase};
use piko_db_write::{AtomicFile, DbLock, LocalDbWriter, ResumableFile};

#[test]
fn a_bare_destination_is_written_in_the_current_directory() {
    let dir = tempfile::tempdir().unwrap();
    std::env::set_current_dir(dir.path()).unwrap();

    let mut atomic = AtomicFile::create(Path::new("core.db")).unwrap();
    atomic.write_all(b"database").unwrap();
    atomic.commit().unwrap();
    assert_eq!(std::fs::read(dir.path().join("core.db")).unwrap(), b"database");

    let mut resumable = ResumableFile::open(Path::new("foo.pkg.tar.zst")).unwrap();
    resumable.write_all(b"package").unwrap();
    resumable.commit().unwrap();
    assert_eq!(std::fs::read(dir.path().join("foo.pkg.tar.zst")).unwrap(), b"package");

    let dbpath = Path::new("");
    let lock = DbLock::acquire(dbpath).unwrap();
    let writer = LocalDbWriter::new(dbpath, &lock, Limits::default()).unwrap();
    assert!(LocalDatabase::open(writer.root()).unwrap().is_empty());
}
