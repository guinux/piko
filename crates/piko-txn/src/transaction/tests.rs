//! The tests of the whole transaction, each in a root and a database of its own.

use super::*;
use crate::source::CacheDirSource;

/// A `.PKGINFO` for `foo` at `version`, declaring `backups` as `%BACKUP%` paths.
fn pkginfo(version: &str, backups: &[&str]) -> String {
    let mut text = format!(
        "pkgname = foo\npkgbase = foo\npkgver = {version}\n\
             pkgdesc = An example package\nurl = https://example.org/\n\
             builddate = 1733737242\n\
             packager = Foobar McFooface <foobar@mcfooface.org>\n\
             size = 123\narch = x86_64\nlicense = MIT\n"
    );
    for path in backups {
        text.push_str(&format!("backup = {path}\n"));
    }
    text
}

/// A cache holding one synthetic package at version `1.0.0-1` with no backup files.
pub(crate) fn cache_with_package(name: &str, payload: &[(&str, &[u8])]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    write_package(dir.path(), name, "1.0.0-1", &[], payload);
    dir
}

/// Writes one synthetic `foo` package into `dir`.
fn write_package(
    dir: &Path,
    name: &str,
    version: &str,
    backups: &[&str],
    payload: &[(&str, &[u8])],
) {
    let mut builder = tar::Builder::new(Vec::new());

    fn add(builder: &mut tar::Builder<Vec<u8>>, path: &str, contents: &[u8]) {
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o644);
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(0);
        header.set_size(contents.len() as u64);
        header.set_cksum();
        builder.append_data(&mut header, path, contents).unwrap();
    }
    fn add_dir(builder: &mut tar::Builder<Vec<u8>>, path: &str) {
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o755);
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(0);
        header.set_size(0);
        header.set_entry_type(tar::EntryType::Directory);
        header.set_cksum();
        builder.append_data(&mut header, path, &[][..]).unwrap();
    }

    add(&mut builder, ".PKGINFO", pkginfo(version, backups).as_bytes());
    // A real package lists every parent directory it owns exactly once. The `files` reader
    // requires both halves of that, so the fixture does too.
    let mut listed: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for (path, contents) in payload {
        let mut prefix = String::new();
        let parts: Vec<&str> = path.split('/').collect();
        for part in parts.iter().take(parts.len().saturating_sub(1)) {
            prefix.push_str(part);
            prefix.push('/');
            if listed.insert(prefix.clone()) {
                add_dir(&mut builder, &prefix);
            }
        }
        add(&mut builder, path, contents);
    }
    std::fs::write(dir.join(name), builder.into_inner().unwrap()).unwrap();
}

/// A cache holding one package whose `.PKGINFO` is spelled out rather than generated.
fn cache_with_raw_pkginfo(
    name: &str,
    pkginfo: &str,
    payload: &[(&str, &[u8])],
) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let mut builder = tar::Builder::new(Vec::new());

    let mut add = |path: &str, contents: &[u8], is_dir: bool| {
        let mut header = tar::Header::new_gnu();
        header.set_mode(if is_dir { 0o755 } else { 0o644 });
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(0);
        header.set_size(contents.len() as u64);
        if is_dir {
            header.set_entry_type(tar::EntryType::Directory);
        }
        header.set_cksum();
        builder.append_data(&mut header, path, contents).unwrap();
    };

    add(".PKGINFO", pkginfo.as_bytes(), false);
    for (path, contents) in payload {
        let mut prefix = String::new();
        let parts: Vec<&str> = path.split('/').collect();
        for part in parts.iter().take(parts.len().saturating_sub(1)) {
            prefix.push_str(part);
            prefix.push('/');
            add(&prefix.clone(), &[][..], true);
        }
        add(path, contents, false);
    }
    std::fs::write(dir.path().join(name), builder.into_inner().unwrap()).unwrap();
    dir
}

pub(crate) fn dbpath() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("local")).unwrap();
    std::fs::write(dir.path().join("local/ALPM_DB_VERSION"), "9\n").unwrap();
    dir
}

#[test]
fn installs_a_package_and_records_it() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(name, &[("usr/bin/foo", b"binary")]);
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();

    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
    let step =
        Step::Install { package: name.parse().unwrap(), reason: PackageInstallReason::Explicit };

    let lock = DbLock::acquire(db.path()).unwrap();
    let report = Transaction::new(root.path(), db.path(), vec![step], Verification::Disabled)
        .ownership(Ownership::Inherit)
        .verify(&lock, &source)
        .unwrap()
        .stage()
        .unwrap()
        .commit()
        .unwrap();

    assert_eq!(report.installed.len(), 1);
    assert_eq!(std::fs::read(root.path().join("usr/bin/foo")).unwrap(), b"binary");

    // The database entry is real: piko's own reader opens it.
    let local = LocalDatabase::open(db.path().join("local")).unwrap();
    let package = local.get_str("foo").expect("the entry was not recorded");
    assert_eq!(package.version().to_string(), "1.0.0-1");
    assert_eq!(
        package.file_list().unwrap().collect::<Vec<_>>(),
        ["usr/", "usr/bin/", "usr/bin/foo"]
    );

    // And the journal is gone, so nothing looks interrupted.
    assert!(crate::journal::read(db.path()).unwrap().is_none());
}

/// The three metadata members `extract_db_file` redirects reach the entry, each carrying
/// the time the archive gave it.
///
/// The time is the load-bearing half. `ALPM-MTREE` records a time for `.INSTALL`, and
/// `piko check` compares that record against the entry's own `install`. A member written
/// with the time of the transaction reads as altered from the moment it lands.
///
/// `changelog` is the member easiest to leave out, because nothing else in piko reads it.
/// `pacman -Qc` does. So does `LocalPackage::verify_files`, against the same mtree data it
/// checks `install` against.
#[test]
fn the_database_members_keep_the_archive_time() {
    /// Distinctive, and far enough from now that a fallback to the write time is obvious.
    const STAMPED: u64 = 1_700_000_000;

    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = tempfile::tempdir().unwrap();
    let mut builder = tar::Builder::new(Vec::new());
    let mut add = |path: &str, contents: &[u8], is_dir: bool| {
        let mut header = tar::Header::new_gnu();
        header.set_mode(if is_dir { 0o755 } else { 0o644 });
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(STAMPED);
        header.set_size(contents.len() as u64);
        if is_dir {
            header.set_entry_type(tar::EntryType::Directory);
        }
        header.set_cksum();
        builder.append_data(&mut header, path, contents).unwrap();
    };
    add(".PKGINFO", pkginfo("1.0.0-1", &[]).as_bytes(), false);
    add(".INSTALL", b"post_install() { :; }\n", false);
    add(".CHANGELOG", b"1.0.0-1 first release\n", false);
    // Never parsed here. This test is about where the bytes land, not what they mean.
    add(".MTREE", b"opaque\n", false);
    add("usr/", &[][..], true);
    add("usr/bin/", &[][..], true);
    add("usr/bin/foo", b"binary", false);
    std::fs::write(cache.path().join(name), builder.into_inner().unwrap()).unwrap();

    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
    let step =
        Step::Install { package: name.parse().unwrap(), reason: PackageInstallReason::Explicit };

    let lock = DbLock::acquire(db.path()).unwrap();
    Transaction::new(root.path(), db.path(), vec![step], Verification::Disabled)
        .ownership(Ownership::Inherit)
        .verify(&lock, &source)
        .unwrap()
        .stage()
        .unwrap()
        .commit()
        .unwrap();

    let entry = db.path().join("local/foo-1.0.0-1");
    assert_eq!(std::fs::read(entry.join("changelog")).unwrap(), b"1.0.0-1 first release\n");
    for member in ["install", "changelog", "mtree"] {
        let seen = std::fs::metadata(entry.join(member))
            .unwrap_or_else(|error| panic!("{member} is not in the entry: {error}"))
            .modified()
            .unwrap()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        assert_eq!(seen, STAMPED, "{member} was stamped with the write time");
    }
}

/// `CheckSpace` runs inside `verify`, reports itself, and lets a transaction that fits
/// through.
///
/// The unit tests in `space` prove the arithmetic and `space_hardening.rs` proves the
/// refusal. What is left to pin is the wiring, in three parts:
///
/// - the builder reaches the check at all,
/// - the check runs against the transaction's own root rather than `/`,
/// - the caller is told it started.
///
/// A silent no-op would pass every other test in this crate.
#[test]
fn a_space_checked_transaction_reports_the_check_and_installs() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(name, &[("usr/bin/foo", b"binary")]);
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
    let step =
        Step::Install { package: name.parse().unwrap(), reason: PackageInstallReason::Explicit };

    let mut announced = false;
    let lock = DbLock::acquire(db.path()).unwrap();
    let verified = Transaction::new(root.path(), db.path(), vec![step], Verification::Disabled)
        .ownership(Ownership::Inherit)
        .check_space(true)
        .verify_with_progress(&lock, &source, &mut |event| {
            if matches!(event, VerifyEvent::DiskSpaceCheckStarted) {
                announced = true;
            }
        })
        .unwrap();
    assert!(announced, "the disk-space check ran without saying so");
    assert!(verified.space_problems().is_empty(), "{:?}", verified.space_problems());

    verified.stage().unwrap().commit().unwrap();
    assert!(root.path().join("usr/bin/foo").is_file());
}

/// `foo` 1.0.0-1 installed, with `libfoo.so.1`; an archive of `foo` 2.0.0-1, with `libfoo.so.2`; and
/// the package `user`, which depends on `foo` and whose program needs version 1. The cache, the
/// database, the root, and the step that upgrades `foo`.
fn an_upgrade_that_breaks_user()
-> (tempfile::TempDir, tempfile::TempDir, tempfile::TempDir, impl Fn() -> Step) {
    let library = |soname| {
        let spec = piko_db::fixture::ElfSpec { soname: Some(soname), ..Default::default() };
        spec.build()
    };
    let name = |version| format!("foo-{version}-x86_64.pkg.tar");
    let cache = tempfile::tempdir().unwrap();
    for (version, soname) in [("1.0.0-1", "libfoo.so.1"), ("2.0.0-1", "libfoo.so.2")] {
        let path = format!("usr/lib/{soname}");
        write_package(cache.path(), &name(version), version, &[], &[(&path, &library(soname))]);
    }
    let (db, root) = (dbpath(), tempfile::tempdir().unwrap());
    let step = move |version| self::install_step(name(version).parse().unwrap());
    run_steps(cache.path(), db.path(), root.path(), vec![step("1.0.0-1")]).unwrap();

    // Another package, whose program needs version 1.
    let entry = db.path().join("local/user-1-1");
    std::fs::create_dir_all(&entry).unwrap();
    let desc = piko_db::fixture::PackageSpec::new("user", "1-1").depends(["foo"]).local_desc();
    std::fs::write(entry.join("desc"), desc).unwrap();
    std::fs::write(entry.join("files"), "%FILES%\nusr/\nusr/bin/\nusr/bin/user\n").unwrap();
    let user = piko_db::fixture::ElfSpec { needed: &["libfoo.so.1"], ..Default::default() };
    std::fs::create_dir_all(root.path().join("usr/bin")).unwrap();
    std::fs::write(root.path().join("usr/bin/user"), user.build()).unwrap();
    (cache, db, root, move || step("2.0.0-1"))
}

/// The check runs over the archives that `verify` reads and the entries that it replaces, and its
/// finding does not stop the transaction, which knows no repository.
#[test]
fn a_transaction_that_breaks_a_package_says_so_and_goes_on() {
    use crate::links::Problem;
    use crate::progress::VerifyEvent;
    let (cache, db, root, step) = self::an_upgrade_that_breaks_user();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
    let lock = DbLock::acquire(db.path()).unwrap();
    let mut announced = false;
    let verified = Transaction::new(root.path(), db.path(), vec![step()], Verification::Disabled)
        .ownership(Ownership::Inherit)
        .verify_with_progress(&lock, &source, &mut |event| {
            announced |= matches!(event, VerifyEvent::LinkCheckStarted);
        })
        .unwrap();

    assert!(announced, "the installed files were read without saying so");
    assert_eq!(
        verified.link_problems(),
        [Problem::Removed {
            package: "user".to_owned(),
            libraries: vec!["libfoo.so.1".to_owned()],
            foreign: false,
            breaks: false,
        }]
    );
    verified.stage().unwrap().commit().unwrap();
    assert!(root.path().join("usr/lib/libfoo.so.2").exists());
    assert!(!root.path().join("usr/lib/libfoo.so.1").exists());

    // The next check reads neither package again: the one that stayed was read by this check, and
    // the other one is known from its archive.
    let index = std::fs::read_to_string(db.path().join("piko-links")).unwrap();
    assert!(index.contains("[foo-2.0.0-1 ") && index.contains("[user-1-1 "), "{index}");
    assert!(index.contains("64:62 libfoo.so.1\n") && !index.contains("foo-1.0.0-1"), "{index}");
}

/// `NoUpgrade` reaches the check: the old library stays on disk, so nothing is lost.
#[test]
fn a_library_that_no_upgrade_keeps_breaks_nothing() {
    let (cache, db, root, step) = self::an_upgrade_that_breaks_user();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
    let lock = DbLock::acquire(db.path()).unwrap();
    let patterns = Patterns {
        no_upgrade: PatternList::new(vec!["usr/lib/libfoo.so.1".to_owned()]),
        ..Patterns::default()
    };
    let verified = Transaction::new(root.path(), db.path(), vec![step()], Verification::Disabled)
        .ownership(Ownership::Inherit)
        .patterns(patterns)
        .verify(&lock, &source)
        .unwrap();
    assert_eq!(verified.link_problems(), []);
    verified.stage().unwrap().commit().unwrap();
    assert!(root.path().join("usr/lib/libfoo.so.1").exists());
}

/// `user` is in a repository, so the transaction is refused, and nothing is changed. The caller can
/// let it go on, and an undo always goes on.
#[test]
fn a_transaction_that_breaks_a_repository_package_is_refused() {
    let (cache, db, root, step) = self::an_upgrade_that_breaks_user();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
    let lock = DbLock::acquire(db.path()).unwrap();
    let transaction = || Transaction {
        foreign: Some(BTreeSet::new()),
        ..Transaction::new(root.path(), db.path(), vec![step()], Verification::Disabled)
            .ownership(Ownership::Inherit)
    };

    let Err(Error::BrokenLinks { problems, .. }) = transaction().verify(&lock, &source) else {
        panic!("the transaction must be refused")
    };
    assert_eq!(problems.iter().map(|problem| problem.package()).collect::<Vec<_>>(), ["user"]);
    assert!(root.path().join("usr/lib/libfoo.so.1").exists());
    crate::journal::refuse_if_present(db.path()).unwrap();

    let local = LocalDatabase::open(db.path().join("local")).unwrap();
    let installed = local.iter().map(|package| (package.name().clone(), package.entry().clone()));
    let undoes = crate::plan::Undoing { id: "1".to_owned(), installed: installed.collect() };
    let undo = Transaction { undoes: Some(undoes), ..transaction() };
    assert_eq!(undo.verify(&lock, &source).unwrap().link_problems(), problems);
    let allowed = transaction().allow_broken_links(true).verify(&lock, &source).unwrap();
    assert_eq!(allowed.link_problems(), problems);
}

/// A `backup` value is kept as written, white space included, as libalpm keeps it
/// (`be_package.c:242`). `etc/foo.conf ` then names no member, so the member
/// `etc/foo.conf` is not a backup file.
#[test]
fn a_backup_value_is_kept_as_written() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = tempfile::tempdir().unwrap();
    write_package(cache.path(), name, "1.0.0-1", &["etc/foo.conf "], &[("etc/foo.conf", b"x")]);
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
    let step =
        Step::Install { package: name.parse().unwrap(), reason: PackageInstallReason::Explicit };

    let lock = DbLock::acquire(db.path()).unwrap();
    Transaction::new(root.path(), db.path(), vec![step], Verification::Disabled)
        .ownership(Ownership::Inherit)
        .verify(&lock, &source)
        .unwrap()
        .stage()
        .unwrap()
        .commit()
        .unwrap();

    let local = LocalDatabase::open(db.path().join("local")).unwrap();
    let backups = local.get_str("foo").unwrap().backups().unwrap().to_vec();
    assert!(backups.is_empty(), "{backups:?}");
}

/// A `.PKGINFO` with an invalid shown key and an unknown key installs, and `verify` names
/// both. A package with neither is not listed.
#[test]
fn package_problems_name_what_the_install_reads_past() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let raw = pkginfo("1.0.0-1", &[]).replace("builddate = 1733737242", "builddate = soon")
        + "futurekey = 1\n";
    let cache = cache_with_raw_pkginfo(name, &raw, &[("usr/bin/foo", b"binary")]);
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
    let step =
        Step::Install { package: name.parse().unwrap(), reason: PackageInstallReason::Explicit };

    let lock = DbLock::acquire(db.path()).unwrap();
    let verified = Transaction::new(root.path(), db.path(), vec![step], Verification::Disabled)
        .ownership(Ownership::Inherit)
        .verify(&lock, &source)
        .unwrap();
    let problems = verified.package_problems();
    assert_eq!(problems.len(), 1, "{problems:?}");
    let (package, found) = problems.first().unwrap();
    assert_eq!(*package, "foo");
    assert!(
        matches!(
            found.as_slice(),
            [crate::pkginfo::Problem::InvalidField(_), crate::pkginfo::Problem::UnknownKey { .. }]
        ),
        "{found:?}"
    );
    drop(problems);

    verified.stage().unwrap().commit().unwrap();
    assert!(root.path().join("usr/bin/foo").is_file());
}

/// An entry whose `files` lists a file without its parent directories is still removed.
/// The file goes, and the directories it does not list stay, as libalpm leaves them.
#[test]
fn an_entry_without_its_parent_directories_is_removed() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(name, &[("usr/bin/foo", b"binary")]);
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
    let lock = DbLock::acquire(db.path()).unwrap();
    let install =
        Step::Install { package: name.parse().unwrap(), reason: PackageInstallReason::Explicit };
    Transaction::new(root.path(), db.path(), vec![install], Verification::Disabled)
        .ownership(Ownership::Inherit)
        .verify(&lock, &source)
        .unwrap()
        .stage()
        .unwrap()
        .commit()
        .unwrap();
    std::fs::write(db.path().join("local/foo-1.0.0-1/files"), "%FILES%\nusr/bin/foo\n\n").unwrap();

    let removal = Step::Remove { entry: EntryName::parse("foo-1.0.0-1").unwrap(), no_save: false };
    Transaction::new(root.path(), db.path(), vec![removal], Verification::Disabled)
        .verify(&lock, &source)
        .unwrap()
        .stage()
        .unwrap()
        .commit()
        .unwrap();

    assert!(!root.path().join("usr/bin/foo").exists());
    assert!(root.path().join("usr/bin").is_dir(), "an unlisted directory is not the package's");
}

/// A transaction that installs nothing is not weighed, and says nothing about space.
///
/// libalpm keeps the whole of `_alpm_sync_check` behind `if(trans->add)`, so `pacman -R`
/// runs no check at all. A removal can only free space.
#[test]
fn a_removal_only_transaction_is_not_weighed() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(name, &[("usr/bin/foo", b"binary")]);
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();

    let lock = DbLock::acquire(db.path()).unwrap();
    Transaction::new(
        root.path(),
        db.path(),
        vec![Step::Install {
            package: name.parse().unwrap(),
            reason: PackageInstallReason::Explicit,
        }],
        Verification::Disabled,
    )
    .ownership(Ownership::Inherit)
    .verify(&lock, &source)
    .unwrap()
    .stage()
    .unwrap()
    .commit()
    .unwrap();

    let mut announced = false;
    let removal = Step::Remove { entry: EntryName::parse("foo-1.0.0-1").unwrap(), no_save: false };
    let verified = Transaction::new(root.path(), db.path(), vec![removal], Verification::Disabled)
        .check_space(true)
        .verify_with_progress(&lock, &source, &mut |event| {
            if matches!(event, VerifyEvent::DiskSpaceCheckStarted) {
                announced = true;
            }
        })
        .unwrap();
    assert!(!announced, "a removal-only transaction must not be weighed");
    assert!(verified.space_problems().is_empty());
}

/// A cancellation is read between two steps, so the step already running finishes.
///
/// This pins all three halves of [`Transaction::cancel`]'s contract. The step that was
/// running is applied and recorded. The next one is not attempted. The journal stays
/// behind, naming what was done.
#[test]
fn a_cancelled_commit_finishes_its_step_and_leaves_the_journal() {
    let foo = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(foo, &[("usr/bin/foo", b"binary")]);
    let bar = "bar-1.0.0-1-x86_64.pkg.tar";
    let bar_cache = cache_with_raw_pkginfo(
        bar,
        "pkgname = bar\npkgbase = bar\npkgver = 1.0.0-1\n\
             pkgdesc = An example package\nurl = https://example.org/\n\
             builddate = 1733737242\n\
             packager = Foobar McFooface <foobar@mcfooface.org>\n\
             size = 123\narch = x86_64\nlicense = MIT\n",
        &[("usr/bin/bar", b"bar")],
    );
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source =
        CacheDirSource::new([cache.path().to_path_buf(), bar_cache.path().to_path_buf()]).unwrap();
    let lock = DbLock::acquire(db.path()).unwrap();

    // `bar` is installed first, so the cancelled transaction below has a second step that
    // is not an install. A step left unattempted must stay unattempted whatever it is.
    Transaction::new(
        root.path(),
        db.path(),
        vec![Step::Install {
            package: bar.parse().unwrap(),
            reason: PackageInstallReason::Explicit,
        }],
        Verification::Disabled,
    )
    .ownership(Ownership::Inherit)
    .verify(&lock, &source)
    .unwrap()
    .stage()
    .unwrap()
    .commit()
    .unwrap();

    let cancel = piko_net::Cancel::new();
    let steps = vec![
        Step::Install { package: foo.parse().unwrap(), reason: PackageInstallReason::Explicit },
        Step::Remove { entry: EntryName::parse("bar-1.0.0-1").unwrap(), no_save: false },
    ];
    // Raised from inside the commit, once the first step is over. This is the moment a
    // Ctrl+C lands in: a step has just been recorded, and the next has not started.
    let raise = cancel.clone();
    let error = Transaction::new(root.path(), db.path(), steps, Verification::Disabled)
        .ownership(Ownership::Inherit)
        .cancel(cancel)
        .verify(&lock, &source)
        .unwrap()
        .stage()
        .unwrap()
        .commit_with_progress(&mut |event| {
            if matches!(event, Event::StepFinished { .. }) {
                raise.request();
            }
        })
        .unwrap_err();

    assert!(matches!(error, Error::Cancelled { completed: 1, total: 2 }), "{error:?}");

    // The first step is applied and recorded.
    assert_eq!(std::fs::read(root.path().join("usr/bin/foo")).unwrap(), b"binary");
    let local = LocalDatabase::open(db.path().join("local")).unwrap();
    assert!(local.get_str("foo").is_some(), "the finished step was not recorded");
    // The second is untouched.
    assert!(local.get_str("bar").is_some(), "an unattempted step ran anyway");
    assert!(root.path().join("usr/bin/bar").exists());

    // And the journal stays, naming exactly the one step that ran.
    let record = crate::journal::read(db.path()).unwrap().expect("the journal was removed");
    assert_eq!(record.completed, [0]);
    assert_eq!(record.outstanding().len(), 1);
}

/// A cache holding one package `name` 1.0.0-1, which ships `usr/bin/<name>`, and `script` as
/// its `.INSTALL` when there is one.
pub(crate) fn cache_with_named(name: &str, script: Option<&[u8]>) -> (tempfile::TempDir, String) {
    let file = format!("{name}-1.0.0-1-x86_64.pkg.tar");
    let binary = format!("usr/bin/{name}");
    let mut payload: Vec<(&str, &[u8])> = vec![(&binary, name.as_bytes())];
    if let Some(script) = script {
        payload.push((".INSTALL", script));
    }
    let cache = cache_with_raw_pkginfo(
        &file,
        &format!(
            "pkgname = {name}\npkgbase = {name}\npkgver = 1.0.0-1\n\
                 pkgdesc = An example package\nurl = https://example.org/\n\
                 builddate = 1733737242\n\
                 packager = Foobar McFooface <foobar@mcfooface.org>\n\
                 size = 123\narch = x86_64\nlicense = MIT\n"
        ),
        &payload,
    );
    (cache, file)
}

fn names(targets: &[crate::journal::Reinstall]) -> Vec<String> {
    targets.iter().map(|target| target.name.to_string()).collect()
}

/// What stops a commit of [`commit_steps`], when the step at that position starts.
#[derive(Clone, Copy)]
enum Cut {
    /// The cancel flag is raised.
    Cancel(usize),
    /// The package file of the step is gone, so its extraction fails.
    Lose(usize),
    /// As `Lose`, and the local database is gone too, so no step before it can be recorded.
    LoseDatabase(usize),
}

/// Installs `packages` in one transaction, each a name and its `.INSTALL` if it has one,
/// and returns the commit's result with the step events it reported, in order.
///
/// Scriptlets are on, and the root's `tmp` is a file, so each scriptlet is reported as not
/// started.
fn commit_steps(
    packages: &[(&str, Option<&[u8]>)],
    cut: Option<Cut>,
) -> (tempfile::TempDir, tempfile::TempDir, Result<Report>, Vec<String>) {
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("tmp"), b"").unwrap();
    let (result, events) = commit_steps_in(db.path(), root.path(), packages, cut);
    (db, root, result, events)
}

/// [`commit_steps`], into a database and a root that exist already. A second call with the
/// same package replaces the version the first one installed.
fn commit_steps_in(
    db: &Path,
    root: &Path,
    packages: &[(&str, Option<&[u8]>)],
    cut: Option<Cut>,
) -> (Result<Report>, Vec<String>) {
    let caches: Vec<_> =
        packages.iter().map(|(name, script)| cache_with_named(name, *script)).collect();
    let source =
        CacheDirSource::new(caches.iter().map(|(cache, _)| cache.path().to_path_buf())).unwrap();
    let steps = caches
        .iter()
        .map(|(_, file)| Step::Install {
            package: file.parse().unwrap(),
            reason: PackageInstallReason::Explicit,
        })
        .collect();
    let lock = DbLock::acquire(db).unwrap();
    let cancel = piko_net::Cancel::new();
    let raise = cancel.clone();
    let mut events = Vec::new();
    let result = Transaction::new(root, db, steps, Verification::Disabled)
        .ownership(Ownership::Inherit)
        .scriptlets(true)
        .cancel(cancel)
        .verify(&lock, &source)
        .unwrap()
        .stage()
        .unwrap()
        .commit_with_progress(&mut |event| match event {
            Event::StepStarted { index, .. } => {
                events.push(format!("started {index}"));
                match cut {
                    Some(Cut::Cancel(at)) if at == index => raise.request(),
                    Some(Cut::Lose(at) | Cut::LoseDatabase(at)) if at == index => {
                        let (cache, file) = caches.get(index).unwrap();
                        std::fs::remove_file(cache.path().join(file)).unwrap();
                        if matches!(cut, Some(Cut::LoseDatabase(_))) {
                            std::fs::remove_dir_all(db.join("local")).unwrap();
                            std::fs::write(db.join("local"), b"").unwrap();
                        }
                    }
                    _ => {}
                }
            }
            Event::FlushStarted { steps } => events.push(format!("flush {steps}")),
            Event::ScriptletStarted { package, kind } => {
                events.push(format!("{} {package}", kind.as_str()));
            }
            Event::StepFinished { step: Step::Install { package, .. }, .. } => {
                events.push(format!("finished {}", package.name()));
            }
            _ => {}
        });
    (result, events)
}

/// Consecutive installs are extracted first, flushed once, then recorded in order.
#[test]
fn consecutive_installs_are_flushed_once_then_recorded_in_order() {
    let (db, root, result, events) =
        commit_steps(&[("aaa", None), ("bbb", None), ("ccc", None)], None);
    result.unwrap();
    assert_eq!(
        events,
        [
            "started 0",
            "started 1",
            "started 2",
            "flush 3",
            "finished aaa",
            "finished bbb",
            "finished ccc"
        ]
    );
    let local = LocalDatabase::open(db.path().join("local")).unwrap();
    for name in ["aaa", "bbb", "ccc"] {
        assert!(local.get_str(name).is_some(), "{name} was not recorded");
        let installed = std::fs::read(root.path().join("usr/bin").join(name)).unwrap();
        assert_eq!(installed, name.as_bytes());
    }
    assert!(crate::journal::read(db.path()).unwrap().is_none());
}

/// The steps before a `pre_*` function are recorded before it runs. The step after it joins
/// its group, so its `post_*` function runs once both are extracted and flushed.
#[test]
fn a_group_is_recorded_before_a_pre_function_runs() {
    let script: &[u8] = b"pre_install() { :; }\npost_install() { :; }\n";
    let (_db, _root, result, events) =
        commit_steps(&[("aaa", None), ("bbb", None), ("sss", Some(script)), ("ccc", None)], None);
    let report = result.unwrap();
    assert_eq!(
        events,
        [
            "started 0",
            "started 1",
            "flush 2",
            "finished aaa",
            "finished bbb",
            "started 2",
            "pre_install sss",
            "started 3",
            "flush 2",
            "post_install sss",
            "finished sss",
            "finished ccc"
        ]
    );
    let kinds: Vec<_> = report.scriptlets.iter().map(|run| run.kind).collect();
    assert_eq!(kinds, [scriptlet::Kind::PreInstall, scriptlet::Kind::PostInstall]);
}

/// Commits `aaa`, `sss` with `script`, and `ccc`, twice into the same database: an install,
/// then an upgrade. Returns the step events of each.
fn install_then_upgrade(script: &[u8]) -> [Vec<String>; 2] {
    let packages = [("aaa", None), ("sss", Some(script)), ("ccc", None)];
    let (db, root, result, installed) = commit_steps(&packages, None);
    result.unwrap();
    let (result, upgraded) = commit_steps_in(db.path(), root.path(), &packages, None);
    result.unwrap();
    [installed, upgraded]
}

/// The events of `aaa`, `sss` and `ccc` in one group, when no scriptlet function is called.
const ONE_GROUP: [&str; 7] = [
    "started 0",
    "started 1",
    "started 2",
    "flush 3",
    "finished aaa",
    "finished sss",
    "finished ccc",
];

/// A `pre_*` function ends a group only when the step calls it: `pre_install` for an install,
/// `pre_upgrade` for an upgrade.
#[test]
fn a_scriptlet_the_step_does_not_call_does_not_end_the_group() {
    let [installed, upgraded] =
        install_then_upgrade(b"pre_remove() { :; }\npost_remove() { :; }\n");
    assert_eq!(installed, ONE_GROUP);
    assert_eq!(upgraded, ONE_GROUP);

    let [_, upgraded] = install_then_upgrade(b"pre_install() { :; }\npost_install() { :; }\n");
    assert_eq!(upgraded, ONE_GROUP);

    let [installed, _] = install_then_upgrade(b"pre_upgrade() { :; }\npost_upgrade() { :; }\n");
    assert_eq!(installed, ONE_GROUP);
}

/// A `post_*` function does not end the group of its step. It runs after the whole group is
/// extracted and flushed, once the steps before its own are recorded and before the next is.
#[test]
fn a_post_function_runs_in_turn_once_its_group_is_flushed() {
    let expected = |function: &str| {
        [
            "started 0".to_owned(),
            "started 1".to_owned(),
            "started 2".to_owned(),
            "flush 3".to_owned(),
            "finished aaa".to_owned(),
            format!("{function} sss"),
            "finished sss".to_owned(),
            "finished ccc".to_owned(),
        ]
    };
    let [installed, _] = install_then_upgrade(b"post_install() { :; }\n");
    assert_eq!(installed, expected("post_install"));
    let [_, upgraded] = install_then_upgrade(b"post_upgrade() { :; }\n");
    assert_eq!(upgraded, expected("post_upgrade"));
}

/// A step that fails to extract does not lose the `post_*` functions that wait for the flush:
/// the steps before it are recorded, and their functions run, before the error is returned.
#[test]
fn a_failed_extraction_runs_the_post_functions_that_wait() {
    let script: &[u8] = b"post_install() { :; }\n";
    let packages = [("aaa", Some(script)), ("bbb", Some(script)), ("ccc", None), ("ddd", None)];
    let (db, _root, result, events) = commit_steps(&packages, Some(Cut::Lose(2)));
    assert!(matches!(result.unwrap_err(), Error::Io { .. }));
    assert_eq!(
        events,
        [
            "started 0",
            "started 1",
            "started 2",
            "flush 2",
            "post_install aaa",
            "finished aaa",
            "post_install bbb",
            "finished bbb"
        ]
    );
    let record = crate::journal::read(db.path()).unwrap().expect("the journal was removed");
    assert_eq!(record.completed, [0, 1]);
    assert_eq!(record.groups, [0..=3]);
    // `ccc` can have left files, and `ddd` never started.
    let recovery = record.recovery(&LocalDatabase::open(db.path().join("local")).unwrap());
    assert_eq!(names(&recovery.interrupted), ["ccc"]);
    assert_eq!(names(&recovery.install), ["ddd"]);
}

/// When the steps before a failed one cannot be recorded either, the error still names the
/// package that stopped the transaction.
#[test]
fn a_failure_to_record_does_not_hide_what_stopped_the_commit() {
    let packages = [("aaa", None), ("bbb", None)];
    let (db, _root, result, events) = commit_steps(&packages, Some(Cut::LoseDatabase(1)));
    assert_eq!(events, ["started 0", "started 1", "flush 1"]);
    let Error::NotRecorded { error, record } = result.unwrap_err() else {
        panic!("one of the two failures is missing");
    };
    assert!(
        matches!(&*error, Error::Io { path, .. } if path.ends_with("bbb-1.0.0-1-x86_64.pkg.tar")),
        "{error:?}"
    );
    assert!(matches!(*record, Error::Database(_)), "{record:?}");
    let journal = crate::journal::read(db.path()).unwrap().expect("the journal was removed");
    assert!(journal.completed.is_empty());
}

/// A package the system needs to start ends its group when it replaces an installed version,
/// so it is flushed and recorded before the next package starts.
#[test]
fn a_package_needed_to_start_is_flushed_at_once() {
    let packages = ["aaa", "glibc", "zzz"].map(|name| (name, None));
    let (db, root, result, installed) = commit_steps(&packages, None);
    result.unwrap();
    assert!(installed.contains(&"flush 3".to_owned()), "a fresh install: {installed:?}");

    let (result, upgraded) = commit_steps_in(db.path(), root.path(), &packages, Some(Cut::Lose(2)));
    assert!(matches!(result.unwrap_err(), Error::Io { .. }));
    assert_eq!(
        upgraded,
        ["started 0", "started 1", "flush 2", "finished aaa", "finished glibc", "started 2"]
    );
    let record = crate::journal::read(db.path()).unwrap().expect("the journal was removed");
    assert_eq!(record.completed, [0, 1]);
    assert_eq!(record.groups, [0..=1]);
}

/// A step that calls only a `pre_*` function is the first of a group. The function runs once
/// every step before it is recorded.
#[test]
fn a_step_with_only_a_pre_function_starts_a_group() {
    let expected = |function: &str| {
        [
            "started 0".to_owned(),
            "flush 1".to_owned(),
            "finished aaa".to_owned(),
            "started 1".to_owned(),
            format!("{function} sss"),
            "started 2".to_owned(),
            "flush 2".to_owned(),
            "finished sss".to_owned(),
            "finished ccc".to_owned(),
        ]
    };
    let [installed, _] = install_then_upgrade(b"pre_install() { :; }\n");
    assert_eq!(installed, expected("pre_install"));
    let [_, upgraded] = install_then_upgrade(b"pre_upgrade() { :; }\n");
    assert_eq!(upgraded, expected("pre_upgrade"));
}

/// The journal names the group a `pre_*` function starts, as the commit forms it. A stop
/// leaves the journal to read.
#[test]
fn the_journal_names_the_group_a_pre_function_starts() {
    let groups = |script: &[u8]| {
        let packages =
            [("aaa", None), ("sss", Some(script)), ("ccc", None), ("ddd", None), ("eee", None)];
        let (db, _root, result, _) = commit_steps(&packages, Some(Cut::Cancel(3)));
        assert!(matches!(result.unwrap_err(), Error::Cancelled { completed: 4, total: 5 }));
        crate::journal::read(db.path()).unwrap().expect("the journal was removed").groups
    };
    assert_eq!(groups(b"post_install() { :; }\n"), [0..=4]);
    assert_eq!(groups(b"pre_install() { :; }\n"), [1..=4]);
    assert_eq!(groups(b"pre_install() { :; }\npost_install() { :; }\n"), [1..=4]);
    assert_eq!(groups(b"post_remove() { :; }\n"), [0..=4]);
}

/// A stop records the steps already extracted, and leaves the rest unattempted.
#[test]
fn a_cancelled_commit_records_the_steps_it_extracted() {
    let (db, root, result, events) =
        commit_steps(&[("aaa", None), ("bbb", None), ("ccc", None)], Some(Cut::Cancel(1)));
    let error = result.unwrap_err();
    assert!(matches!(error, Error::Cancelled { completed: 2, total: 3 }), "{error:?}");
    assert_eq!(events, ["started 0", "started 1", "flush 2", "finished aaa", "finished bbb"]);
    let local = LocalDatabase::open(db.path().join("local")).unwrap();
    assert!(local.get_str("bbb").is_some(), "an extracted step was not recorded");
    assert!(local.get_str("ccc").is_none(), "an unattempted step ran anyway");
    assert!(!root.path().join("usr/bin/ccc").exists());
    let record = crate::journal::read(db.path()).unwrap().expect("the journal was removed");
    assert_eq!(record.completed, [0, 1]);
    assert_eq!(record.groups, [0..=2]);
    // `ccc` is in the group the journal names, but it never started.
    let recovery = record.recovery(&local);
    assert!(recovery.interrupted.is_empty(), "{recovery:?}");
    assert_eq!(names(&recovery.install), ["ccc"]);
}

/// Verification reads the flag too, so a press there does not wait for the whole phase.
///
/// Signature checking hashes every package file. A flag read only after that loop would
/// leave a long wait between the press and the stop.
#[test]
fn a_cancelled_verification_stops_before_it_stages_anything() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(name, &[("usr/bin/foo", b"binary")]);
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();

    let cancel = piko_net::Cancel::new();
    cancel.request();
    let lock = DbLock::acquire(db.path()).unwrap();
    let error = Transaction::new(
        root.path(),
        db.path(),
        vec![Step::Install {
            package: name.parse().unwrap(),
            reason: PackageInstallReason::Explicit,
        }],
        Verification::Disabled,
    )
    .ownership(Ownership::Inherit)
    .cancel(cancel)
    .verify(&lock, &source)
    .unwrap_err();

    assert!(matches!(error, Error::Cancelled { completed: 0, total: 1 }), "{error:?}");
    // Verification stages nothing, so there is no journal to leave behind.
    assert!(crate::journal::read(db.path()).unwrap().is_none());
    assert!(!root.path().join("usr/bin/foo").exists());
}

/// A flag raised after verification stops the commit before its first step.
///
/// This is the one window verification's own reads cannot cover. The press lands after
/// verification's last read and before the first step. Nothing was applied, so the journal
/// `stage` wrote is removed, as for a refusal.
#[test]
fn a_commit_cancelled_before_its_first_step_applies_nothing() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(name, &[("usr/bin/foo", b"binary")]);
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
    let lock = DbLock::acquire(db.path()).unwrap();

    let cancel = piko_net::Cancel::new();
    let verified = Transaction::new(
        root.path(),
        db.path(),
        vec![Step::Install {
            package: name.parse().unwrap(),
            reason: PackageInstallReason::Explicit,
        }],
        Verification::Disabled,
    )
    .ownership(Ownership::Inherit)
    .cancel(cancel.clone())
    .verify(&lock, &source)
    .unwrap();
    cancel.request();

    let error = verified.stage().unwrap().commit().unwrap_err();

    assert!(matches!(error, Error::Cancelled { completed: 0, total: 1 }), "{error:?}");
    assert!(!root.path().join("usr/bin/foo").exists());
    assert!(crate::journal::read(db.path()).unwrap().is_none(), "a journal was left");
}

/// Verification reads the local database, so it runs under that database's own lock. A lock
/// taken on another database protects none of what it reads.
#[test]
fn verification_refuses_the_lock_of_another_database() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(name, &[("usr/bin/foo", b"binary")]);
    let db = dbpath();
    let other = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();

    let lock = DbLock::acquire(other.path()).unwrap();
    let step =
        Step::Install { package: name.parse().unwrap(), reason: PackageInstallReason::Explicit };
    let error = Transaction::new(root.path(), db.path(), vec![step], Verification::Disabled)
        .ownership(Ownership::Inherit)
        .verify(&lock, &source)
        .unwrap_err();
    assert!(
        matches!(error, Error::Database(piko_db_write::Error::WrongLock { .. })),
        "got {error:?}"
    );
}

#[test]
fn removes_a_package_and_its_files() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(name, &[("usr/bin/foo", b"binary")]);
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();

    let lock = DbLock::acquire(db.path()).unwrap();
    Transaction::new(
        root.path(),
        db.path(),
        vec![Step::Install {
            package: name.parse().unwrap(),
            reason: PackageInstallReason::Explicit,
        }],
        Verification::Disabled,
    )
    .ownership(Ownership::Inherit)
    .verify(&lock, &source)
    .unwrap()
    .stage()
    .unwrap()
    .commit()
    .unwrap();

    let entry = EntryName::parse("foo-1.0.0-1").unwrap();
    Transaction::new(
        root.path(),
        db.path(),
        vec![Step::Remove { entry, no_save: false }],
        Verification::Disabled,
    )
    .verify(&lock, &source)
    .unwrap()
    .stage()
    .unwrap()
    .commit()
    .unwrap();

    assert!(!root.path().join("usr/bin/foo").exists());
    let local = LocalDatabase::open(db.path().join("local")).unwrap();
    assert!(local.get_str("foo").is_none(), "the entry survived removal");
}

/// A step planned against an installed state that changed before `verify` is refused,
/// before any file is deleted: another package manager changed the database after the plan.
#[test]
fn a_step_planned_against_another_installed_state_is_refused() {
    let name = "foo-2.0.0-1-x86_64.pkg.tar";
    let cache = tempfile::tempdir().unwrap();
    write_package(cache.path(), name, "2.0.0-1", &[], &[("usr/bin/foo", b"binary")]);
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
    let lock = DbLock::acquire(db.path()).unwrap();
    Transaction::new(
        root.path(),
        db.path(),
        vec![Step::Install {
            package: name.parse().unwrap(),
            reason: PackageInstallReason::Explicit,
        }],
        Verification::Disabled,
    )
    .ownership(Ownership::Inherit)
    .verify(&lock, &source)
    .unwrap()
    .stage()
    .unwrap()
    .commit()
    .unwrap();

    let stale = EntryName::parse("foo-1.0.0-1").unwrap();
    let Err(error) = Transaction::new(
        root.path(),
        db.path(),
        vec![Step::Remove { entry: stale, no_save: false }],
        Verification::Disabled,
    )
    .verify(&lock, &source) else {
        panic!("a stale removal must be refused");
    };

    assert!(
        matches!(&error, Error::PlanStale { planned: Some(planned), installed: Some(installed), .. }
                if planned == "foo-1.0.0-1" && installed == "foo-2.0.0-1"),
        "got {error:?}"
    );
    assert!(root.path().join("usr/bin/foo").exists(), "no file may be removed");

    // The install side: a fresh install expects the name not to be installed, and an
    // upgrade expects the version it was planned from.
    let local = LocalDatabase::open(db.path().join("local")).unwrap();
    let foo: alpm_types::Name = "foo".parse().unwrap();
    assert!(matches!(
        check_installed(&local, &foo, None),
        Err(Error::PlanStale { planned: None, installed: Some(_), .. })
    ));
    let current = EntryName::parse("foo-2.0.0-1").unwrap();
    assert!(check_installed(&local, &foo, Some(&current)).unwrap().is_some());
}

/// Writes package `name` at `version` into `dir`, with `members` spelled byte for byte.
///
/// `tar::Builder::append_data` normalises a name, so a test of a spelling the reader must
/// refuse cannot go through it.
fn write_raw_package(
    dir: &Path,
    name: &str,
    version: &str,
    members: &[(&str, tar::EntryType)],
) -> PackageFileName {
    use crate::extract::archive::fixture::raw;

    let mut builder = tar::Builder::new(Vec::new());
    let info = pkginfo(version, &[]).replace("= foo\n", &format!("= {name}\n"));
    raw(&mut builder, ".PKGINFO", tar::EntryType::Regular, None, info.as_bytes());
    for (path, kind) in members {
        raw(&mut builder, path, *kind, None, name.as_bytes());
    }
    let file = format!("{name}-{version}-x86_64.pkg.tar");
    std::fs::write(dir.join(&file), builder.into_inner().unwrap()).unwrap();
    file.parse().unwrap()
}

/// Runs `steps` against `root` and `db`, from `cache`, without ownership.
fn run_steps(cache: &Path, db: &Path, root: &Path, steps: Vec<Step>) -> Result<Report> {
    let source = CacheDirSource::new([cache.to_path_buf()]).unwrap();
    let lock = DbLock::acquire(db).unwrap();
    Transaction::new(root, db, steps, Verification::Disabled)
        .ownership(Ownership::Inherit)
        .verify(&lock, &source)?
        .stage()?
        .commit()
}

fn install_step(package: PackageFileName) -> Step {
    Step::Install { package, reason: PackageInstallReason::Explicit }
}

fn remove_step(entry: &str) -> Step {
    Step::Remove { entry: EntryName::parse(entry).unwrap(), no_save: false }
}

/// A member spelled `usr/./bin/tool` names the file another package in the same
/// transaction ships as `usr/bin/tool`. Conflict detection compares the strings and would
/// see two files, while extraction writes one: the second package would take the first
/// one's file over, and removing it would delete a file the first still claims. So the
/// spelling refuses the package before anything is written.
#[test]
fn a_second_spelling_of_another_package_s_file_is_refused_before_the_root_is_touched() {
    use tar::EntryType::{Directory, Regular};

    let cache = tempfile::tempdir().unwrap();
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let first = write_raw_package(
        cache.path(),
        "aaa",
        "1.0.0-1",
        &[("usr/", Directory), ("usr/bin/", Directory), ("usr/bin/tool", Regular)],
    );
    let second = write_raw_package(
        cache.path(),
        "bbb",
        "1.0.0-1",
        &[("usr/", Directory), ("usr/bin/", Directory), ("usr/./bin/tool", Regular)],
    );

    let error = run_steps(
        cache.path(),
        db.path(),
        root.path(),
        vec![install_step(first), install_step(second)],
    )
    .unwrap_err();
    assert!(matches!(error, Error::UnsafeArchivePath { .. }), "got {error:?}");
    assert!(!root.path().join("usr").exists(), "the root was touched");
}

/// An upgrade that moves a file beneath a symbolic link (`usr/sbin -> bin`) is refused at
/// `verify`. Extraction never writes through the link, and by the time it would try, the
/// upgrade has deleted the old version's files: the package would keep no binary, with its
/// entry naming the old version.
#[test]
fn a_file_beneath_a_symlinked_directory_is_refused_before_the_old_version_is_removed() {
    use tar::EntryType::{Directory, Regular};

    let cache = tempfile::tempdir().unwrap();
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("usr/bin")).unwrap();
    std::os::unix::fs::symlink("bin", root.path().join("usr/sbin")).unwrap();

    let old = write_raw_package(
        cache.path(),
        "ccc",
        "1.0.0-1",
        &[("usr/", Directory), ("usr/bin/", Directory), ("usr/bin/ccc", Regular)],
    );
    run_steps(cache.path(), db.path(), root.path(), vec![install_step(old)]).unwrap();

    let new = write_raw_package(
        cache.path(),
        "ccc",
        "2.0.0-1",
        &[("usr/", Directory), ("usr/sbin/", Directory), ("usr/sbin/ccc", Regular)],
    );
    let error =
        run_steps(cache.path(), db.path(), root.path(), vec![install_step(new)]).unwrap_err();

    let Error::FileConflicts { conflicts } = &error else {
        panic!("expected a file conflict, got {error:?}");
    };
    assert!(
        matches!(
            conflicts.as_slice(),
            [conflict::FileConflict { blocker: conflict::Blocker::Unreachable { .. }, .. }]
        ),
        "{conflicts:?}"
    );
    assert_eq!(std::fs::read(root.path().join("usr/bin/ccc")).unwrap(), b"ccc");
    assert!(crate::journal::read(db.path()).unwrap().is_none(), "a journal was left");
}

/// `verify` reads the archives on several threads. The failure it reports is still the first
/// one in step order, as a serial loop reports it, and nothing is written.
#[test]
fn the_first_unreadable_package_in_step_order_is_the_one_reported() {
    use tar::EntryType::Directory;

    let cache = tempfile::tempdir().unwrap();
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let names = ["aaa", "bbb", "ccc", "ddd", "eee", "fff", "ggg", "hhh"];
    let mut steps = Vec::new();
    for (index, name) in names.into_iter().enumerate() {
        let package = if index == 2 || index == 5 {
            let file = format!("{name}-1.0.0-1-x86_64.pkg.tar");
            std::fs::write(cache.path().join(&file), b"not an archive").unwrap();
            file.parse().unwrap()
        } else {
            write_raw_package(cache.path(), name, "1.0.0-1", &[("srv/", Directory)])
        };
        steps.push(install_step(package));
    }

    let error = run_steps(cache.path(), db.path(), root.path(), steps).unwrap_err();
    let reported = format!("{error:?}");
    assert!(reported.contains("ccc-1.0.0-1"), "{reported}");
    assert!(!root.path().join("srv").exists(), "the root was touched");
}

/// An empty directory two packages own stays when one of them is removed, as libalpm
/// keeps it (`remove.c:495`). It goes with the last owner.
#[test]
fn an_empty_directory_another_package_owns_survives_a_removal() {
    use tar::EntryType::Directory;

    let cache = tempfile::tempdir().unwrap();
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let members = [("srv/", Directory), ("srv/shared/", Directory)];
    let first = write_raw_package(cache.path(), "aaa", "1.0.0-1", &members);
    let second = write_raw_package(cache.path(), "bbb", "1.0.0-1", &members);
    let third = write_raw_package(cache.path(), "ccc", "1.0.0-1", &members);
    run_steps(
        cache.path(),
        db.path(),
        root.path(),
        vec![install_step(first), install_step(second), install_step(third)],
    )
    .unwrap();

    run_steps(cache.path(), db.path(), root.path(), vec![remove_step("bbb-1.0.0-1")]).unwrap();
    assert!(root.path().join("srv/shared").is_dir(), "a directory aaa owns was removed");

    // Removed together, the last two owners take it with them.
    run_steps(
        cache.path(),
        db.path(),
        root.path(),
        vec![remove_step("aaa-1.0.0-1"), remove_step("ccc-1.0.0-1")],
    )
    .unwrap();
    assert!(!root.path().join("srv").exists(), "a directory nobody owns was left");
}

/// The same rule during an upgrade's removal of the old version: a directory the new
/// version drops stays while another package owns it.
#[test]
fn an_upgrade_keeps_an_empty_directory_another_package_owns() {
    use tar::EntryType::Directory;

    let cache = tempfile::tempdir().unwrap();
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let members = [("srv/", Directory), ("srv/shared/", Directory)];
    let other = write_raw_package(cache.path(), "aaa", "1.0.0-1", &members);
    let old = write_raw_package(cache.path(), "bbb", "1.0.0-1", &members);
    run_steps(cache.path(), db.path(), root.path(), vec![install_step(other), install_step(old)])
        .unwrap();

    let new = write_raw_package(cache.path(), "bbb", "2.0.0-1", &[("srv/", Directory)]);
    run_steps(cache.path(), db.path(), root.path(), vec![install_step(new)]).unwrap();
    assert!(root.path().join("srv/shared").is_dir(), "a directory aaa owns was removed");
}

/// A directory the old version drops stays when a package the same transaction installs
/// ships it. That package is not in the local database when `verify` reads it.
#[test]
fn an_upgrade_keeps_an_empty_directory_a_package_of_the_same_transaction_ships() {
    use tar::EntryType::Directory;

    let cache = tempfile::tempdir().unwrap();
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let members = [("srv/", Directory), ("srv/shared/", Directory)];
    let old = write_raw_package(cache.path(), "aaa", "1.0.0-1", &members);
    run_steps(cache.path(), db.path(), root.path(), vec![install_step(old)]).unwrap();

    let incoming = write_raw_package(cache.path(), "bbb", "1.0.0-1", &members);
    let new = write_raw_package(cache.path(), "aaa", "2.0.0-1", &[("srv/", Directory)]);
    run_steps(
        cache.path(),
        db.path(),
        root.path(),
        vec![install_step(incoming), install_step(new)],
    )
    .unwrap();
    assert!(root.path().join("srv/shared").is_dir(), "a directory bbb owns was removed");
}

/// The same rule for a removal: the package installed in the same transaction keeps the
/// directory the removed package also listed.
#[test]
fn a_removal_keeps_an_empty_directory_a_package_of_the_same_transaction_ships() {
    use tar::EntryType::Directory;

    let cache = tempfile::tempdir().unwrap();
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let members = [("srv/", Directory), ("srv/shared/", Directory)];
    let old = write_raw_package(cache.path(), "aaa", "1.0.0-1", &members);
    run_steps(cache.path(), db.path(), root.path(), vec![install_step(old)]).unwrap();

    let incoming = write_raw_package(cache.path(), "bbb", "1.0.0-1", &members);
    run_steps(
        cache.path(),
        db.path(),
        root.path(),
        vec![install_step(incoming), remove_step("aaa-1.0.0-1")],
    )
    .unwrap();
    assert!(root.path().join("srv/shared").is_dir(), "a directory bbb owns was removed");
}

/// A root with `members` of `foo` installed, the cache and the database that go with it.
fn installed_foo(
    members: &[(&str, tar::EntryType)],
) -> (tempfile::TempDir, tempfile::TempDir, tempfile::TempDir) {
    let (cache, db, root) = (tempfile::tempdir().unwrap(), dbpath(), tempfile::tempdir().unwrap());
    let foo = write_raw_package(cache.path(), "foo", "1.0.0-1", members);
    run_steps(cache.path(), db.path(), root.path(), vec![install_step(foo)]).unwrap();
    (cache, db, root)
}

/// A file the system refuses to delete is named in the report, and is not counted. The entry
/// is gone, so nothing else names it.
#[test]
fn a_file_that_cannot_be_removed_is_reported() {
    use std::os::unix::fs::PermissionsExt as _;
    use tar::EntryType::{Directory, Regular};

    if rustix::process::geteuid().is_root() {
        return; // root can delete from a directory it cannot write.
    }
    let (cache, db, root) = installed_foo(&[
        ("opt/", Directory),
        ("opt/foo/", Directory),
        ("opt/foo/a", Regular),
        ("opt/b", Regular),
    ]);
    let locked = root.path().join("opt/foo");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
    let log = db.path().join("pacman.log");

    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
    let lock = DbLock::acquire(db.path()).unwrap();
    let steps = vec![remove_step("foo-1.0.0-1")];
    let report = Transaction::new(root.path(), db.path(), steps, Verification::Disabled)
        .recording(crate::history::Recording::new(
            db.path(),
            Some(log.clone()),
            crate::history::LocalZone::UTC,
        ))
        .verify(&lock, &source)
        .unwrap()
        .stage()
        .unwrap()
        .commit()
        .unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();

    let [RemovalProblem::Refused { path, .. }] = report.removal_problems.as_slice() else {
        panic!("got {:?}", report.removal_problems);
    };
    assert_eq!(path, Path::new("opt/foo/a"));
    assert_eq!(report.warnings().len(), 1);
    assert_eq!(report.removed, [("foo-1.0.0-1".to_owned(), 1)]);
    assert!(locked.join("a").exists());
    let log = std::fs::read_to_string(log).unwrap();
    let line = format!("error: cannot remove {} (", locked.join("a").display());
    assert!(log.contains(&line), "{log}");
}

/// Runs `steps`, and returns what the history store recorded of them.
fn recorded_steps(cache: &Path, db: &Path, root: &Path, steps: Vec<Step>) -> crate::history::Entry {
    let source = CacheDirSource::new([cache.to_path_buf()]).unwrap();
    let lock = DbLock::acquire(db).unwrap();
    Transaction::new(root, db, steps, Verification::Disabled)
        .ownership(Ownership::Inherit)
        .recording(Recording::new(db, None, crate::history::LocalZone::UTC))
        .verify(&lock, &source)
        .unwrap()
        .stage()
        .unwrap()
        .commit()
        .unwrap();
    let store = std::fs::read_to_string(crate::history::store::path(db)).unwrap();
    crate::history::store::parse(&store).pop().unwrap()
}

/// The install reason recorded is the one the package had, not the one the upgrade gives the
/// new version: the database keeps only the second.
#[test]
fn the_history_records_each_package_a_step_replaced_or_removed() {
    use crate::history::Former;
    use tar::EntryType::Regular;

    let (cache, db, root) = (tempfile::tempdir().unwrap(), dbpath(), tempfile::tempdir().unwrap());
    let old = write_raw_package(cache.path(), "foo", "1.0.0-1", &[("a", Regular)]);
    let new = write_raw_package(cache.path(), "foo", "2.0.0-1", &[("a", Regular)]);
    let architecture = old.architecture().clone();
    let former = |entry: &str, reason| Former {
        entry: EntryName::parse(entry).unwrap(),
        architecture: architecture.clone(),
        reason,
    };
    let run = |step| recorded_steps(cache.path(), db.path(), root.path(), vec![step]);

    let depend = Step::Install { package: old, reason: PackageInstallReason::Depend };
    assert_eq!(run(depend).former, []);
    assert_eq!(
        run(install_step(new)).former,
        [former("foo-1.0.0-1", PackageInstallReason::Depend)]
    );
    assert_eq!(
        run(remove_step("foo-2.0.0-1")).former,
        [former("foo-2.0.0-1", PackageInstallReason::Explicit)]
    );
}

/// The history is a record, so what it cannot read never refuses the removal.
#[test]
fn a_package_with_an_unreadable_desc_is_removed_and_its_former_state_is_not_recorded() {
    let (cache, db, root) = installed_foo(&[("a", tar::EntryType::Regular)]);
    std::fs::write(db.path().join("local/foo-1.0.0-1/desc"), "%NAME%\n\n").unwrap();

    let steps = vec![remove_step("foo-1.0.0-1")];
    let entry = recorded_steps(cache.path(), db.path(), root.path(), steps);

    assert_eq!(entry.former, []);
    assert_eq!(entry.actions.len(), 1);
    assert!(!root.path().join("a").exists());
}

/// The user replaced a directory of the package with a link to another disk. The link is not
/// the package's, so it stays, with what other packages have beneath it. The files beneath it
/// are named, because piko does not follow the link to delete them.
#[test]
fn a_removal_keeps_a_link_the_user_put_in_the_place_of_a_directory() {
    use tar::EntryType::{Directory, Regular};

    let (cache, db, root) = installed_foo(&[
        ("opt/", Directory),
        ("opt/foo/", Directory),
        ("opt/foo/a", Regular),
        ("opt/foo/gone", Regular),
    ]);
    std::fs::create_dir(root.path().join("data")).unwrap();
    std::fs::rename(root.path().join("opt"), root.path().join("data/opt")).unwrap();
    std::os::unix::fs::symlink("data/opt", root.path().join("opt")).unwrap();
    std::fs::remove_file(root.path().join("data/opt/foo/gone")).unwrap();

    let steps = vec![remove_step("foo-1.0.0-1")];
    let report = run_steps(cache.path(), db.path(), root.path(), steps).unwrap();

    assert!(root.path().join("opt").is_symlink(), "the user's link was removed");
    assert_eq!(
        report.removal_problems,
        [RemovalProblem::BeneathLink {
            path: PathBuf::from("opt/foo/a"),
            link: PathBuf::from("opt")
        }]
    );
    assert_eq!(report.removed, [("foo-1.0.0-1".to_owned(), 0)]);
}

/// An upgrade keeps such a link too, when the package ships nothing beneath it. `filesystem`
/// ships `opt/` and `srv/` like that.
#[test]
fn an_upgrade_keeps_a_link_the_user_put_in_the_place_of_a_directory() {
    use tar::EntryType::Directory;

    let (cache, db, root) = installed_foo(&[("opt/", Directory)]);
    std::fs::create_dir_all(root.path().join("data/opt")).unwrap();
    std::fs::remove_dir(root.path().join("opt")).unwrap();
    std::os::unix::fs::symlink("data/opt", root.path().join("opt")).unwrap();

    let new = write_raw_package(cache.path(), "foo", "2.0.0-1", &[("opt/", Directory)]);
    let report = run_steps(cache.path(), db.path(), root.path(), vec![install_step(new)]).unwrap();

    assert!(root.path().join("opt").is_symlink(), "the user's link was replaced");
    assert!(report.removal_problems.is_empty(), "{:?}", report.removal_problems);
}

/// A package the system needs to start stays whole until its new version is. The extraction
/// fails here after it wrote the new `libc.so.6`, and the old one is still in its place. For
/// any other package the old files go first, as in libalpm.
#[test]
fn a_package_needed_to_start_stays_whole_until_its_new_version_is() {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    use tar::EntryType::{Directory, Regular};

    if rustix::process::geteuid().is_root() {
        return; // root writes into a directory that refuses everyone else.
    }
    for (name, kept) in [("glibc", true), ("other", false)] {
        let cache = tempfile::tempdir().unwrap();
        let db = dbpath();
        let root = tempfile::tempdir().unwrap();
        let lib = [("usr/", Directory), ("usr/lib/", Directory), ("usr/lib/libc.so.6", Regular)];
        let old = write_raw_package(cache.path(), name, "1.0.0-1", &lib);
        run_steps(cache.path(), db.path(), root.path(), vec![install_step(old)]).unwrap();
        let libc = root.path().join("usr/lib/libc.so.6");
        let inode = std::fs::metadata(&libc).unwrap().ino();
        let locked = root.path().join("var");
        std::fs::create_dir(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();

        let members = [&lib[..], &[("var/", Directory), ("var/new", Regular)]].concat();
        let new = write_raw_package(cache.path(), name, "2.0.0-1", &members);
        let failed = run_steps(cache.path(), db.path(), root.path(), vec![install_step(new)]);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert!(failed.is_err(), "the extraction of {name} did not fail");
        assert_eq!(std::fs::metadata(&libc).unwrap().ino() == inode, kept, "{name}");
        let left = std::fs::read_dir(root.path().join("usr/lib")).unwrap().count();
        assert_eq!(left, 1, "{name} left a temporary file");
    }
}

/// The old copy of a file that is left for the extraction goes when `NoExtract` keeps the
/// new version from being written. No package would own it.
#[test]
fn a_file_left_to_an_extraction_that_skips_it_is_removed() {
    use tar::EntryType::{Directory, Regular};

    let cache = tempfile::tempdir().unwrap();
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let members = [
        ("usr/", Directory),
        ("usr/lib/", Directory),
        ("usr/lib/libc.so.6", Regular),
        ("usr/lib/unwanted", Regular),
    ];
    let old = write_raw_package(cache.path(), "glibc", "1.0.0-1", &members);
    run_steps(cache.path(), db.path(), root.path(), vec![install_step(old)]).unwrap();

    let new = write_raw_package(cache.path(), "glibc", "2.0.0-1", &members);
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
    let lock = DbLock::acquire(db.path()).unwrap();
    let steps = vec![install_step(new)];
    let patterns = Patterns {
        no_extract: PatternList::new(vec!["usr/lib/unwanted".to_owned()]),
        ..Patterns::default()
    };
    Transaction::new(root.path(), db.path(), steps, Verification::Disabled)
        .ownership(Ownership::Inherit)
        .patterns(patterns)
        .verify(&lock, &source)
        .unwrap()
        .stage()
        .unwrap()
        .commit()
        .unwrap();

    let left: Vec<_> = std::fs::read_dir(root.path().join("usr/lib"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(left, ["libc.so.6"]);
}

/// A member path that is not UTF-8 refuses the package. Conflict detection and `%FILES%`
/// hold a path as text, so they would test and record another path than the one written:
/// the file already at that name would be replaced with no conflict, and never removed.
#[test]
fn a_member_path_that_is_not_utf8_is_refused_before_the_root_is_touched() {
    use crate::extract::archive::fixture::raw_bytes;
    use std::os::unix::ffi::OsStrExt as _;
    use tar::EntryType::{Directory, Regular};

    let cache = tempfile::tempdir().unwrap();
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let existing = root.path().join("opt").join(std::ffi::OsStr::from_bytes(b"a\xff"));
    std::fs::create_dir(root.path().join("opt")).unwrap();
    std::fs::write(&existing, b"not the package's").unwrap();

    let mut builder = tar::Builder::new(Vec::new());
    raw_bytes(&mut builder, b".PKGINFO", Regular, None, pkginfo("1.0.0-1", &[]).as_bytes());
    raw_bytes(&mut builder, b"opt/", Directory, None, b"");
    raw_bytes(&mut builder, b"opt/a\xff", Regular, None, b"from the package");
    let file = "foo-1.0.0-1-x86_64.pkg.tar";
    std::fs::write(cache.path().join(file), builder.into_inner().unwrap()).unwrap();

    let error =
        run_steps(cache.path(), db.path(), root.path(), vec![install_step(file.parse().unwrap())])
            .unwrap_err();
    assert!(
        matches!(
            error,
            Error::UnsafeArchivePath { reason: crate::rootfs::UnsafePath::NotUtf8, .. }
        ),
        "got {error:?}"
    );
    assert_eq!(std::fs::read(&existing).unwrap(), b"not the package's");
}

/// A file that `--overwrite` released, where the package ships a directory, is replaced by
/// that directory. Left in place, the entry would list a directory that is a file.
#[test]
fn a_directory_replaces_the_file_that_overwrite_released() {
    use tar::EntryType::Directory;

    let cache = tempfile::tempdir().unwrap();
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("opt")).unwrap();
    std::fs::write(root.path().join("opt/thing"), b"in the way").unwrap();
    let package = write_raw_package(
        cache.path(),
        "aaa",
        "1.0.0-1",
        &[("opt/", Directory), ("opt/thing/", Directory)],
    );

    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
    let lock = DbLock::acquire(db.path()).unwrap();
    let conflicts = Transaction::new(
        root.path(),
        db.path(),
        vec![install_step(package.clone())],
        Verification::Disabled,
    )
    .verify(&lock, &source)
    .unwrap_err();
    assert!(matches!(conflicts, Error::FileConflicts { .. }), "got {conflicts:?}");

    Transaction::new(root.path(), db.path(), vec![install_step(package)], Verification::Disabled)
        .ownership(Ownership::Inherit)
        .overwrite(Overwrite::new(|path| path == Path::new("opt/thing")))
        .verify(&lock, &source)
        .unwrap()
        .stage()
        .unwrap()
        .commit()
        .unwrap();
    assert!(root.path().join("opt/thing").is_dir(), "the file was left in place");
}

/// A hard link to a file the package does not ship refuses the package. Extracted, it
/// would give a second name to a file that is already on the system.
#[test]
fn a_hard_link_to_a_file_outside_the_package_is_refused_before_the_root_is_touched() {
    use crate::extract::archive::fixture::raw;
    use std::os::unix::fs::MetadataExt as _;
    use tar::EntryType::{Directory, Link, Regular};

    let cache = tempfile::tempdir().unwrap();
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("etc")).unwrap();
    std::fs::write(root.path().join("etc/secret"), b"secret").unwrap();

    let mut builder = tar::Builder::new(Vec::new());
    raw(&mut builder, ".PKGINFO", Regular, None, pkginfo("1.0.0-1", &[]).as_bytes());
    raw(&mut builder, "opt/", Directory, None, b"");
    raw(&mut builder, "opt/link", Link, Some("etc/secret"), b"");
    let file = "foo-1.0.0-1-x86_64.pkg.tar";
    std::fs::write(cache.path().join(file), builder.into_inner().unwrap()).unwrap();

    let error =
        run_steps(cache.path(), db.path(), root.path(), vec![install_step(file.parse().unwrap())])
            .unwrap_err();
    assert!(matches!(error, Error::HardLinkOutsidePackage { .. }), "got {error:?}");
    assert!(!root.path().join("opt").exists(), "the root was touched");
    assert_eq!(std::fs::metadata(root.path().join("etc/secret")).unwrap().nlink(), 1);
}

/// A hard link whose target `NoExtract` skipped is skipped too, and the package does not
/// own it. Made anyway, it would name the file that was at the target's path before.
#[test]
fn a_hard_link_whose_target_was_not_extracted_is_skipped() {
    use crate::extract::archive::fixture::raw;
    use tar::EntryType::{Directory, Link, Regular};

    let cache = tempfile::tempdir().unwrap();
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("opt")).unwrap();
    std::fs::write(root.path().join("opt/real"), b"not the package's").unwrap();

    let mut builder = tar::Builder::new(Vec::new());
    raw(&mut builder, ".PKGINFO", Regular, None, pkginfo("1.0.0-1", &[]).as_bytes());
    raw(&mut builder, "opt/", Directory, None, b"");
    raw(&mut builder, "opt/real", Regular, None, b"from the package");
    raw(&mut builder, "opt/link", Link, Some("opt/real"), b"");
    let file = "foo-1.0.0-1-x86_64.pkg.tar";
    std::fs::write(cache.path().join(file), builder.into_inner().unwrap()).unwrap();

    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
    let lock = DbLock::acquire(db.path()).unwrap();
    let patterns = Patterns {
        no_extract: PatternList::new(vec!["opt/real".to_owned()]),
        ..Patterns::default()
    };
    Transaction::new(
        root.path(),
        db.path(),
        vec![install_step(file.parse().unwrap())],
        Verification::Disabled,
    )
    .ownership(Ownership::Inherit)
    .overwrite(Overwrite::new(|_| true))
    .patterns(patterns)
    .verify(&lock, &source)
    .unwrap()
    .stage()
    .unwrap()
    .commit()
    .unwrap();

    assert!(!root.path().join("opt/link").exists(), "the link names a file not extracted");
    assert_eq!(std::fs::read(root.path().join("opt/real")).unwrap(), b"not the package's");
    let local = LocalDatabase::open(db.path().join("local")).unwrap();
    let owned: Vec<&str> = local.get_str("foo").unwrap().file_list().unwrap().collect();
    assert_eq!(owned, ["opt/"]);
}

/// One bad `%BACKUP%` hash makes the whole entry unreadable, file list included.
///
/// Not obvious, and worth pinning. `%FILES%` and `%BACKUP%` live in one `files` file, and
/// `LocalPackage` parses it **once**, behind a single `Lazy<DbFiles>`. They are the same
/// parse, so `backups()` cannot fail unless `file_list()` fails too. The error a corrupt
/// backup hash produces names the *file list*.
///
/// That is why reading the backup list at `verify` rather than inside the removal step buys
/// no safety. Forcing the file list, which `verify` does, forces the backup list with it.
/// This test is what proves that.
///
/// The rest of the assertion checks *when* the refusal arrives. `verify` returns it, so
/// `stage` is never reached and nothing has been touched.
#[test]
fn a_malformed_backup_hash_makes_the_whole_entry_unreadable_at_verify() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(name, &[("usr/bin/foo", b"binary")]);
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();

    let lock = DbLock::acquire(db.path()).unwrap();
    Transaction::new(
        root.path(),
        db.path(),
        vec![Step::Install {
            package: name.parse().unwrap(),
            reason: PackageInstallReason::Explicit,
        }],
        Verification::Disabled,
    )
    .ownership(Ownership::Inherit)
    .verify(&lock, &source)
    .unwrap()
    .stage()
    .unwrap()
    .commit()
    .unwrap();

    // `%BACKUP%` lives in the entry's `files`, beside `%FILES%`, as `path<TAB>md5`.
    // A hash that is not one is what a corrupt entry looks like.
    let files = db.path().join("local/foo-1.0.0-1/files");
    let mut text = std::fs::read_to_string(&files).unwrap();
    text.push_str("\n%BACKUP%\netc/foo\tnot-a-hash\n");
    std::fs::write(&files, text).unwrap();

    let entry = EntryName::parse("foo-1.0.0-1").unwrap();
    let error = Transaction::new(
        root.path(),
        db.path(),
        vec![Step::Remove { entry, no_save: false }],
        Verification::Disabled,
    )
    .verify(&lock, &source)
    .unwrap_err();

    // The reason names the file list, not the backup list, because one parse produced both.
    let Error::UnreadableEntry { ref reason, .. } = error else {
        panic!("got {error:?}");
    };
    assert!(reason.contains("file list"), "{reason}");
    // Nothing was staged, so the package's files are all still there.
    assert!(root.path().join("usr/bin/foo").exists());
    assert!(crate::journal::read(db.path()).unwrap().is_none());
}

/// An unopenable local database keeps its cause typed, rather than stringified.
///
/// An `Error::Io` carrying `io::Error::other(error.to_string())` would read as `failed to
/// open <path>`, which names the wrong failure. A commit engine that cannot open the
/// database has not failed at I/O in any way the `IoAction::Open` verb describes. Such an
/// error also flattens the `piko_db::Error` underneath into an opaque string, which no
/// caller can match on at any depth.
///
/// Asserted on shape rather than wording. The downcast is to `Box<piko_db::Error>`, not to
/// `piko_db::Error`, because `#[source]` on a boxed field yields the box. See that
/// variant's own documentation for why it is boxed at all.
#[test]
fn an_unopenable_local_database_keeps_its_cause_typed() {
    let cache = tempfile::tempdir().unwrap();
    let db = tempfile::tempdir().unwrap();
    // A `local` subdirectory that already holds something, but not `ALPM_DB_VERSION`.
    // A missing marker is tolerated on an empty or absent directory. See
    // `piko_db::local::root_is_unpopulated`. So this needs an entry besides
    // the marker, to count as unreadable rather than as a fresh database.
    let local = db.path().join("local");
    std::fs::create_dir_all(&local).unwrap();
    std::fs::write(local.join("stray-file"), b"").unwrap();
    let root = tempfile::tempdir().unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();

    let step = Step::Install {
        package: "absent-1.0.0-1-x86_64.pkg.tar.zst".parse().unwrap(),
        reason: PackageInstallReason::Explicit,
    };
    let lock = DbLock::acquire(db.path()).unwrap();
    let error = Transaction::new(root.path(), db.path(), vec![step], Verification::Disabled)
        .verify(&lock, &source)
        .unwrap_err();

    assert!(
        matches!(error, Error::LocalDatabaseUnreadable { .. }),
        "expected LocalDatabaseUnreadable, got {error:?}"
    );
    // The top line says what failed, and does not pretend it was an `open` syscall.
    let message = error.to_string();
    assert!(message.contains("local database"), "{message}");

    let cause = std::error::Error::source(&error).expect("the cause must survive");
    let db_error = cause
        .downcast_ref::<Box<piko_db::Error>>()
        .expect("the cause must still be a piko_db::Error, not an opaque string");
    // Its own message reaches the user unmerged, on its own `caused by:` line.
    assert!(db_error.to_string().contains("ALPM_DB_VERSION"), "{db_error}");
}

/// A missing package is caught before anything is touched.
#[test]
fn verification_fails_before_the_system_is_changed() {
    let cache = tempfile::tempdir().unwrap();
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();

    let step = Step::Install {
        package: "absent-1.0.0-1-x86_64.pkg.tar.zst".parse().unwrap(),
        reason: PackageInstallReason::Explicit,
    };
    let lock = DbLock::acquire(db.path()).unwrap();
    let planned = Transaction::new(root.path(), db.path(), vec![step], Verification::Disabled);
    assert!(planned.verify(&lock, &source).is_err());
    // No journal, because staging never happened.
    assert!(crate::journal::read(db.path()).unwrap().is_none());
}

/// A `.PKGINFO` piko cannot record fails at `verify`, not half-way through the commit.
///
/// The parse must run before `install` extracts the payload. Otherwise a `size` line that
/// is not a number fails the transaction too late. The package's file is already in the
/// root by then, and the journal already on disk. The two assertions below pin exactly that.
#[test]
fn an_unrecordable_pkginfo_fails_before_the_root_is_touched() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let broken = pkginfo("1.0.0-1", &[]).replace("size = 123", "size = big");
    let cache = cache_with_raw_pkginfo(name, &broken, &[("usr/bin/foo", b"binary")]);
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();

    let step =
        Step::Install { package: name.parse().unwrap(), reason: PackageInstallReason::Explicit };
    let lock = DbLock::acquire(db.path()).unwrap();
    let error = Transaction::new(root.path(), db.path(), vec![step], Verification::Disabled)
        .ownership(Ownership::Inherit)
        .verify(&lock, &source)
        .unwrap_err();

    assert!(
        matches!(&error, Error::UnusableSource { reason, .. }
                     if reason.contains(".PKGINFO is unreadable")),
        "got {error:?}"
    );
    assert!(!root.path().join("usr/bin/foo").exists(), "the payload was extracted anyway");
    assert!(crate::journal::read(db.path()).unwrap().is_none(), "a journal was written");
}

/// Verifies one install of `name` from `cache`, expecting a refusal that names an entry
/// which cannot be recorded, and nothing written anywhere.
fn assert_refused_as_unrecordable(cache: &tempfile::TempDir, name: &str, payload: &str) {
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
    let step =
        Step::Install { package: name.parse().unwrap(), reason: PackageInstallReason::Explicit };
    let lock = DbLock::acquire(db.path()).unwrap();
    let error = Transaction::new(root.path(), db.path(), vec![step], Verification::Disabled)
        .ownership(Ownership::Inherit)
        .verify(&lock, &source)
        .unwrap_err();

    assert!(
        matches!(&error, Error::UnusableSource { reason, .. }
                     if reason.contains("its entry cannot be recorded")),
        "got {error:?}"
    );
    assert!(!root.path().join(payload).exists(), "the payload was extracted anyway");
    assert!(crate::journal::read(db.path()).unwrap().is_none(), "a journal was written");
    assert!(!db.path().join("local/foo-1.0.0-1").exists(), "an entry was written");
}

/// The entry format has no escaping. A group named `%REASON%`, then `1`, would read back as
/// an install reason the package chose for itself: a dependency, so an orphan. It is
/// refused at `verify`, before the payload reaches the root.
#[test]
fn a_group_that_forges_a_section_is_refused_before_the_root_is_touched() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let forged = format!("{}group = %REASON%\ngroup = 1\n", pkginfo("1.0.0-1", &[]));
    let cache = cache_with_raw_pkginfo(name, &forged, &[("usr/bin/foo", b"binary")]);
    assert_refused_as_unrecordable(&cache, name, "usr/bin/foo");
}

/// A member path holding a newline would add lines to `%FILES%`: the package would own
/// `etc/passwd` in the database, and removing it would delete that file. It is refused at
/// `verify`, before anything is extracted.
#[test]
fn a_member_path_holding_a_newline_is_refused_before_the_root_is_touched() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(name, &[("usr/bin/foo\netc/passwd", b"binary")]);
    assert_refused_as_unrecordable(&cache, name, "usr/bin");
}

/// A device node in a package is refused at `verify`, with the regular file beside it, so
/// nothing reaches the root, the journal or the database.
#[test]
fn a_device_node_in_a_package_is_refused_before_the_root_is_touched() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = tempfile::tempdir().unwrap();
    let mut builder = tar::Builder::new(Vec::new());
    for (path, contents, entry_type, mode) in [
        (".PKGINFO", pkginfo("1.0.0-1", &[]).into_bytes(), tar::EntryType::Regular, 0o644),
        ("usr/", Vec::new(), tar::EntryType::Directory, 0o755),
        ("usr/bin/", Vec::new(), tar::EntryType::Directory, 0o755),
        ("usr/bin/foo", b"binary".to_vec(), tar::EntryType::Regular, 0o755),
        ("usr/bin/tty", Vec::new(), tar::EntryType::Char, 0o666),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(entry_type);
        header.set_mode(mode);
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(0);
        header.set_size(contents.len() as u64);
        header.set_cksum();
        builder.append_data(&mut header, path, contents.as_slice()).unwrap();
    }
    std::fs::write(cache.path().join(name), builder.into_inner().unwrap()).unwrap();

    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
    let step =
        Step::Install { package: name.parse().unwrap(), reason: PackageInstallReason::Explicit };
    let lock = DbLock::acquire(db.path()).unwrap();
    let error = Transaction::new(root.path(), db.path(), vec![step], Verification::Disabled)
        .ownership(Ownership::Inherit)
        .verify(&lock, &source)
        .unwrap_err();

    assert!(
        matches!(
            &error,
            Error::UnsupportedMemberType { kind: crate::MemberType::CharacterDevice, .. }
        ),
        "got {error:?}"
    );
    assert!(!root.path().join("usr/bin").exists(), "the payload was extracted anyway");
    assert!(crate::journal::read(db.path()).unwrap().is_none(), "a journal was written");
}

/// `Staged` is the last point at which walking away costs nothing.
#[test]
fn abandoning_a_staged_transaction_leaves_no_trace() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(name, &[("usr/bin/foo", b"binary")]);
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();

    let lock = DbLock::acquire(db.path()).unwrap();
    let staged = Transaction::new(
        root.path(),
        db.path(),
        vec![Step::Install {
            package: name.parse().unwrap(),
            reason: PackageInstallReason::Explicit,
        }],
        Verification::Disabled,
    )
    .verify(&lock, &source)
    .unwrap()
    .stage()
    .unwrap();

    assert!(crate::journal::read(db.path()).unwrap().is_some(), "staging writes a journal");
    staged.abandon().unwrap();

    assert!(crate::journal::read(db.path()).unwrap().is_none());
    assert!(!root.path().join("usr/bin/foo").exists());
}

/// A root that cannot be opened is refused before the journal is written. Nothing changed,
/// so nothing may read as an interrupted transaction.
#[test]
fn a_root_that_cannot_be_opened_is_refused_before_the_journal() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(name, &[("usr/bin/foo", b"binary")]);
    let db = dbpath();
    let parent = tempfile::tempdir().unwrap();
    let root = parent.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();

    let lock = DbLock::acquire(db.path()).unwrap();
    let verified = Transaction::new(
        &root,
        db.path(),
        vec![Step::Install {
            package: name.parse().unwrap(),
            reason: PackageInstallReason::Explicit,
        }],
        Verification::Disabled,
    )
    .verify(&lock, &source)
    .unwrap();
    std::fs::remove_dir(&root).unwrap();

    let error = verified.stage().unwrap_err();
    assert!(matches!(error, Error::Io { .. }), "got {error:?}");
    assert!(crate::journal::read(db.path()).unwrap().is_none(), "a journal was left");
}

/// Commits the install of `foo` with a `PreTransaction` hook that cannot run, and with mode
/// `db_mode` on the database directory. Returns the root, the database and the error.
fn commit_with_an_unusable_hook(db_mode: u32) -> (tempfile::TempDir, tempfile::TempDir, Error) {
    use std::os::unix::fs::PermissionsExt as _;

    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(name, &[("usr/bin/foo", b"binary")]);
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let hooks = tempfile::tempdir().unwrap();
    std::fs::write(
        hooks.path().join("foo.hook"),
        "[Trigger]\nOperation = Install\nType = Path\nTarget = usr/bin/foo\n\n\
             [Action]\nWhen = PreTransaction\nExec = /bin/true\n",
    )
    .unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();

    let lock = DbLock::acquire(db.path()).unwrap();
    let staged = Transaction::new(
        root.path(),
        db.path(),
        vec![Step::Install {
            package: name.parse().unwrap(),
            reason: PackageInstallReason::Explicit,
        }],
        Verification::Disabled,
    )
    .ownership(Ownership::Inherit)
    .hook_dirs(vec![hooks.path().to_path_buf()])
    .recording(crate::history::Recording::new(db.path(), None, crate::history::LocalZone::UTC))
    .verify(&lock, &source)
    .unwrap()
    .stage()
    .unwrap();
    // The hook's `Depends` is read from the local database, which is now unreadable.
    std::fs::remove_dir_all(db.path().join("local")).unwrap();
    std::fs::write(db.path().join("local"), b"").unwrap();

    let mode = |mode| {
        std::fs::set_permissions(db.path(), std::fs::Permissions::from_mode(mode)).unwrap();
    };
    mode(db_mode);
    let error = staged.commit().unwrap_err();
    mode(0o755);
    drop(lock);
    (root, db, error)
}

/// A `PreTransaction` hook that cannot be run at all stops the transaction as a failing
/// `AbortOnFail` hook does: before the first step, and without a journal.
#[test]
fn a_pre_transaction_hook_that_cannot_run_leaves_no_journal() {
    let (root, db, error) = commit_with_an_unusable_hook(0o755);
    assert!(matches!(error, Error::LocalDatabaseUnreadable { .. }), "got {error:?}");
    assert!(crate::journal::read(db.path()).unwrap().is_none(), "a journal was left");
    assert!(!root.path().join("usr/bin/foo").exists(), "the step ran anyway");

    let store = crate::history::store::path(db.path());
    let records =
        crate::history::read(None, Some(&store), &crate::history::Query::default()).unwrap();
    let Some(crate::history::Outcome::Failed { reason }) = records.last().map(|it| &it.outcome)
    else {
        panic!("the history has no failure: {records:?}");
    };
    assert!(reason.contains("cannot be opened: "), "{reason}");
    assert!(reason.contains("Not a directory"), "{reason}");
}

/// The report of a refused file says why the file could not be removed from the cache.
#[test]
fn a_failed_discard_says_why() {
    #[derive(Debug)]
    struct Stuck;
    impl crate::source::PackageSource for Stuck {
        fn locate(&self, _: &alpm_types::PackageFileName) -> Result<crate::source::Location> {
            Err(Error::NotARemoval)
        }
        fn discard(&self, location: &crate::source::Location) -> Result<bool> {
            let source = std::io::Error::from(rustix::io::Errno::ROFS);
            Err(Error::io(location.path(), crate::IoAction::Remove, source))
        }
    }
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(name, &[]);
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
    let location = crate::source::PackageSource::locate(&source, &name.parse().unwrap()).unwrap();
    let refusal = Error::ChecksumMismatch {
        package: location.path().to_path_buf(),
        found: String::new(),
        published: String::new(),
        discarded: crate::Discarded::No,
    };
    let said = super::discard(&Stuck, &location, refusal).to_string();
    assert!(said.contains(&format!("{name}: Read-only file system")), "{said}");
}

/// A journal that cannot be removed does not hide why the transaction was refused, and it
/// says itself that no step started.
#[test]
fn a_journal_that_cannot_be_removed_does_not_hide_the_refusal() {
    if rustix::process::geteuid().is_root() {
        return; // root removes a file from a directory that refuses everyone else.
    }
    let (_root, db, error) = commit_with_an_unusable_hook(0o555);
    let said = error.to_string();
    assert!(said.contains("Not a directory") && said.contains("Permission denied"), "{said}");
    let Error::JournalNotRemoved { error, journal } = error else {
        panic!("one of the two failures is missing: {error:?}");
    };
    assert!(matches!(*error, Error::LocalDatabaseUnreadable { .. }), "{error:?}");
    assert!(
        matches!(&*journal, Error::Io { path, .. } if path.ends_with("piko-journal")),
        "{journal:?}"
    );
    assert_eq!(crate::journal::read(db.path()).unwrap().unwrap().stopped, Some(0));
}

/// A `PostTransaction` hook that piko cannot run does not stop the hooks after it. Here piko cannot
/// wait for any command, because the parent process ignored `SIGCHLD`: the signal's disposition
/// passes through `exec`, so the test starts itself again under `env --ignore-signal`.
#[test]
fn a_hook_piko_cannot_run_does_not_stop_the_next_ones() {
    const CHILD: &str = "PIKO_TEST_SIGCHLD_IGNORED";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new("env")
            .args(["--ignore-signal=CHLD", &format!("{CHILD}=1")])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "transaction::tests::a_hook_piko_cannot_run_does_not_stop_the_next_ones",
            ])
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success() && said.contains("1 passed"), "{said}");
        return;
    }

    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(name, &[("usr/bin/foo", b"binary")]);
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let hooks = tempfile::tempdir().unwrap();
    for hook in ["10-first.hook", "20-second.hook"] {
        let text = "[Trigger]\nOperation = Install\nType = Path\nTarget = usr/bin/foo\n\n\
                    [Action]\nWhen = PostTransaction\nExec = /bin/true\n";
        std::fs::write(hooks.path().join(hook), text).unwrap();
    }
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
    let step =
        Step::Install { package: name.parse().unwrap(), reason: PackageInstallReason::Explicit };

    let lock = DbLock::acquire(db.path()).unwrap();
    let report = Transaction::new(root.path(), db.path(), vec![step], Verification::Disabled)
        .ownership(Ownership::Inherit)
        .hook_dirs(vec![hooks.path().to_path_buf()])
        .verify(&lock, &source)
        .unwrap()
        .stage()
        .unwrap()
        .commit()
        .unwrap();

    let not_run: Vec<&str> = report
        .hook_problems
        .iter()
        .filter_map(|problem| match problem {
            hook::Problem::NotRun { hook, .. } => Some(hook.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(not_run, ["10-first.hook", "20-second.hook"], "{:?}", report.hook_problems);
}

/// Each problem of a transaction has its message, in English here. A hook that succeeded has
/// none, and neither has the hook that stopped the transaction, which the error names, nor a
/// failed scriptlet, which a frontend shows with its output.
#[test]
fn the_warnings_of_a_report_name_each_problem() {
    use crate::exec::{Outcome, Status};

    let outcome =
        |code, truncated| Outcome { status: Status::Exited(code), output: vec![], truncated };
    let hook = |name: &str, outcome, unsatisfied: Option<&str>| hook::Run {
        name: name.to_owned(),
        description: None,
        outcome,
        unsatisfied: unsatisfied.map(str::to_owned),
        fatal: name == "fatal.hook",
    };
    let report = Report {
        scriptlets: vec![ScriptletRun {
            package: "foo".to_owned(),
            kind: scriptlet::Kind::PostInstall,
            outcome: outcome(1, true),
        }],
        hooks: vec![
            hook("ok.hook", Some(outcome(0, false)), None),
            hook("bad.hook", Some(outcome(2, true)), None),
            hook("skipped.hook", None, Some("bar")),
            hook("fatal.hook", Some(outcome(2, false)), None),
        ],
        hook_problems: vec![hook::Problem::PostTransactionNotRun { reason: "bad".to_owned() }],
        ..Report::default()
    };

    let catalog =
        piko_i18n::Catalog::new(piko_i18n::Language::English, piko_i18n::Placeables::Plain);
    let shown: Vec<String> =
        report.warnings().iter().map(|message| catalog.format(message)).collect();
    assert_eq!(
        shown,
        [
            "foo's scriptlet output was truncated",
            "could not run the PostTransaction hooks: bad",
            "hook bad.hook's output was truncated",
            "hook bad.hook exited with status 2",
            "hook skipped.hook was skipped: nothing installed satisfies bar",
        ]
    );
}

/// A `PostTransaction` phase that cannot run is a problem on the report. Every step
/// completed, so the transaction succeeds and its journal is removed.
#[test]
fn a_post_transaction_hook_that_cannot_run_is_reported_and_the_transaction_completes() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(name, &[("usr/bin/foo", b"binary")]);
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let hooks = tempfile::tempdir().unwrap();
    std::fs::write(
        hooks.path().join("foo.hook"),
        "[Trigger]\nOperation = Install\nType = Path\nTarget = usr/bin/foo\n\n\
             [Action]\nWhen = PostTransaction\nExec = /bin/true\n",
    )
    .unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();

    let lock = DbLock::acquire(db.path()).unwrap();
    let staged = Transaction::new(
        root.path(),
        db.path(),
        vec![Step::Install {
            package: name.parse().unwrap(),
            reason: PackageInstallReason::Explicit,
        }],
        Verification::Disabled,
    )
    .ownership(Ownership::Inherit)
    .hook_dirs(vec![hooks.path().to_path_buf()])
    .verify(&lock, &source)
    .unwrap()
    .stage()
    .unwrap();

    // Once the step is done, the local database the hook's `Depends` is read from becomes
    // unreadable.
    let local = db.path().join("local");
    let report = staged
        .commit_with_progress(&mut |event| {
            if matches!(event, Event::StepFinished { .. }) {
                std::fs::rename(&local, db.path().join("local.gone")).unwrap();
                std::fs::write(&local, b"").unwrap();
            }
        })
        .unwrap();

    assert!(root.path().join("usr/bin/foo").exists());
    assert!(report.hooks.is_empty(), "{:?}", report.hooks);
    let [problem @ hook::Problem::PostTransactionNotRun { .. }] = report.hook_problems.as_slice()
    else {
        panic!("{:?}", report.hook_problems);
    };
    assert!(problem.to_string().contains("Not a directory"), "{problem}");
    assert!(crate::journal::read(db.path()).unwrap().is_none(), "a journal was left");
}

/// A scriptlet that cannot be staged does not stop the transaction half-way. Here the root's
/// `tmp` is a file. Both functions are reported as not started, and the package installs.
#[test]
fn a_scriptlet_that_cannot_be_staged_is_reported_and_the_transaction_completes() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let script: &[u8] = b"pre_install() { :; }\npost_install() { :; }\n";
    let cache = cache_with_package(name, &[(".INSTALL", script), ("usr/bin/foo", b"binary")]);
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("tmp"), b"").unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();

    let lock = DbLock::acquire(db.path()).unwrap();
    let report = Transaction::new(
        root.path(),
        db.path(),
        vec![Step::Install {
            package: name.parse().unwrap(),
            reason: PackageInstallReason::Explicit,
        }],
        Verification::Disabled,
    )
    .ownership(Ownership::Inherit)
    .scriptlets(true)
    .verify(&lock, &source)
    .unwrap()
    .stage()
    .unwrap()
    .commit()
    .unwrap();

    let kinds: Vec<_> = report.scriptlets.iter().map(|run| run.kind).collect();
    assert_eq!(kinds, [scriptlet::Kind::PreInstall, scriptlet::Kind::PostInstall]);
    for run in &report.scriptlets {
        assert!(matches!(run.outcome.status, crate::exec::Status::NotStarted(_)), "{run:?}");
    }
    assert!(root.path().join("usr/bin/foo").exists());
    assert!(crate::journal::read(db.path()).unwrap().is_none(), "a journal was left");
}

/// The check is wired in, and it stops the transaction at `verify`. That is before the
/// journal, and before a single byte is written.
#[test]
fn a_file_another_package_owns_stops_the_transaction() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(name, &[("usr/bin/tool", b"binary")]);
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();

    // Another package already owns `usr/bin/tool`, and the file is really there.
    std::fs::create_dir_all(db.path().join("local/other-1.0.0-1")).unwrap();
    std::fs::write(
        db.path().join("local/other-1.0.0-1/files"),
        "%FILES%\nusr/\nusr/bin/\nusr/bin/tool\n",
    )
    .unwrap();
    std::fs::write(
        db.path().join("local/other-1.0.0-1/desc"),
        "%NAME%\nother\n\n%VERSION%\n1.0.0-1\n\n%ARCH%\nx86_64\n",
    )
    .unwrap();
    std::fs::create_dir_all(root.path().join("usr/bin")).unwrap();
    std::fs::write(root.path().join("usr/bin/tool"), b"theirs").unwrap();

    let step =
        Step::Install { package: name.parse().unwrap(), reason: PackageInstallReason::Explicit };
    let lock = DbLock::acquire(db.path()).unwrap();
    let error = Transaction::new(root.path(), db.path(), vec![step], Verification::Disabled)
        .ownership(Ownership::Inherit)
        .verify(&lock, &source)
        .unwrap_err();

    let Error::FileConflicts { conflicts } = &error else {
        panic!("expected a file conflict, got {error:?}");
    };
    assert_eq!(conflicts.len(), 1, "{conflicts:?}");
    assert!(error.to_string().contains("usr/bin/tool"), "{error}");
    assert!(error.to_string().contains("other"), "{error}");

    // And the other package's file is untouched, which is the whole point.
    assert_eq!(std::fs::read(root.path().join("usr/bin/tool")).unwrap(), b"theirs");
    assert!(crate::journal::read(db.path()).unwrap().is_none(), "nothing was staged");
}

/// `--overwrite` lets the same transaction through, and the file does change hands.
#[test]
fn overwrite_releases_the_same_transaction() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(name, &[("usr/bin/tool", b"binary")]);
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();

    std::fs::create_dir_all(db.path().join("local/other-1.0.0-1")).unwrap();
    std::fs::write(
        db.path().join("local/other-1.0.0-1/files"),
        "%FILES%\nusr/\nusr/bin/\nusr/bin/tool\n",
    )
    .unwrap();
    std::fs::write(
        db.path().join("local/other-1.0.0-1/desc"),
        "%NAME%\nother\n\n%VERSION%\n1.0.0-1\n\n%ARCH%\nx86_64\n",
    )
    .unwrap();
    std::fs::create_dir_all(root.path().join("usr/bin")).unwrap();
    std::fs::write(root.path().join("usr/bin/tool"), b"theirs").unwrap();

    let step =
        Step::Install { package: name.parse().unwrap(), reason: PackageInstallReason::Explicit };
    let lock = DbLock::acquire(db.path()).unwrap();
    Transaction::new(root.path(), db.path(), vec![step], Verification::Disabled)
        .ownership(Ownership::Inherit)
        .overwrite(Overwrite::new(|path| path == std::path::Path::new("usr/bin/tool")))
        .verify(&lock, &source)
        .unwrap()
        .stage()
        .unwrap()
        .commit()
        .unwrap();

    assert_eq!(std::fs::read(root.path().join("usr/bin/tool")).unwrap(), b"binary");
}

/// With verification on and no signature present, `Required` stops the transaction at
/// `verify`: before the journal, before anything is written.
#[test]
fn an_unsigned_package_is_refused_when_signatures_are_required() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(name, &[("usr/bin/foo", b"binary")]);
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
    let keys = tempfile::tempdir().unwrap();

    let step =
        Step::Install { package: name.parse().unwrap(), reason: PackageInstallReason::Explicit };
    let lock = DbLock::acquire(db.path()).unwrap();
    let error = Transaction::new(
        root.path(),
        db.path(),
        vec![step],
        Verification::Enabled {
            keyring: Keyring::open(keys.path()).unwrap(),
            policy: Policy::for_package(piko_db::config::SigLevel::PACKAGE),
        },
    )
    .ownership(Ownership::Inherit)
    .verify(&lock, &source)
    .unwrap_err();

    assert!(matches!(error, Error::SignatureRejected { .. }), "got {error:?}");
    assert!(!root.path().join("usr/bin/foo").exists(), "nothing should have been written");
    assert!(crate::journal::read(db.path()).unwrap().is_none(), "nothing was staged");
    // A missing signature says nothing against the file, so it stays, as libalpm keeps a
    // package refused with `ALPM_ERR_PKG_MISSING_SIG`.
    assert!(cache.path().join(name).exists(), "an unsigned package was removed");
}

/// A named file is replaced after verification, before the commit. The commit installs the
/// bytes that were verified. The transaction reads a package three times by path, so a
/// source that served the user's own file would extract the replacement: unverified
/// bytes, installed by root.
#[test]
fn a_named_file_replaced_after_verification_does_not_reach_the_commit() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let downloads = cache_with_package(name, &[("usr/bin/foo", b"verified")]);
    let named = downloads.path().join(name);
    let cache = tempfile::tempdir().unwrap();
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();

    let source = crate::source::FileSource::new(
        HashMap::from([(name.to_owned(), named.clone())]),
        cache.path(),
        Box::new(CacheDirSource::new([cache.path().to_path_buf()]).unwrap()),
    )
    .unwrap();
    let step =
        Step::Install { package: name.parse().unwrap(), reason: PackageInstallReason::Explicit };

    let lock = DbLock::acquire(db.path()).unwrap();
    let verified = Transaction::new(root.path(), db.path(), vec![step], Verification::Disabled)
        .ownership(Ownership::Inherit)
        .verify(&lock, &source)
        .unwrap();

    // Same name, same version, other contents: what a swap after the check looks like.
    let replacement = tempfile::tempdir().unwrap();
    write_package(replacement.path(), name, "1.0.0-1", &[], &[("usr/bin/foo", b"swapped")]);
    std::fs::rename(replacement.path().join(name), &named).unwrap();

    verified.stage().unwrap().commit().unwrap();
    assert_eq!(std::fs::read(root.path().join("usr/bin/foo")).unwrap(), b"verified");
}

/// An archive that holds another package than the plan named is refused before anything
/// is written. The file name says `2.0.0-1`; the `.PKGINFO` inside says `1.0.0-1`. That is
/// an older signed build served under a newer name, which a signature check alone accepts.
#[test]
fn an_archive_holding_another_version_than_planned_is_refused() {
    let name = "foo-2.0.0-1-x86_64.pkg.tar";
    let cache = tempfile::tempdir().unwrap();
    write_package(cache.path(), name, "1.0.0-1", &[], &[("usr/bin/foo", b"older")]);
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();

    let step =
        Step::Install { package: name.parse().unwrap(), reason: PackageInstallReason::Explicit };
    let lock = DbLock::acquire(db.path()).unwrap();
    let error = Transaction::new(root.path(), db.path(), vec![step], Verification::Disabled)
        .ownership(Ownership::Inherit)
        .verify(&lock, &source)
        .unwrap_err();

    let Error::UnusableSource { reason, .. } = &error else {
        panic!("expected the archive to be refused, got {error:?}");
    };
    assert!(reason.contains("foo 1.0.0-1") && reason.contains("foo 2.0.0-1"), "{reason}");
    assert!(!root.path().join("usr/bin/foo").exists(), "nothing should have been written");

    // The refused file leaves the cache, as `prompt_to_delete` removes it.
    assert!(reason.contains("removed from the cache"), "{reason}");
    assert!(!cache.path().join(name).exists(), "the refused file stayed in the cache");
}

/// A named file that is not the planned package is refused, and stays where the user put
/// it. Only a cache file is removed.
#[test]
fn a_refused_named_file_is_left_where_the_user_put_it() {
    let name = "foo-2.0.0-1-x86_64.pkg.tar";
    let downloads = tempfile::tempdir().unwrap();
    write_package(downloads.path(), name, "1.0.0-1", &[], &[("usr/bin/foo", b"older")]);
    let named = downloads.path().join(name);
    let cache = tempfile::tempdir().unwrap();
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source = crate::source::FileSource::new(
        HashMap::from([(name.to_owned(), named.clone())]),
        cache.path(),
        Box::new(CacheDirSource::new([cache.path().to_path_buf()]).unwrap()),
    )
    .unwrap();

    let step =
        Step::Install { package: name.parse().unwrap(), reason: PackageInstallReason::Explicit };
    let lock = DbLock::acquire(db.path()).unwrap();
    let error = Transaction::new(root.path(), db.path(), vec![step], Verification::Disabled)
        .ownership(Ownership::Inherit)
        .verify(&lock, &source)
        .unwrap_err();

    let Error::UnusableSource { reason, .. } = &error else {
        panic!("expected the archive to be refused, got {error:?}");
    };
    assert!(!reason.contains("removed"), "{reason}");
    assert!(named.exists(), "the user's own file was removed");
}

/// Name and version agree, but the `.PKGINFO` declares another size and a dependency the
/// plan never saw. Every differing field is named, and nothing is written. The same
/// archive under an expectation it matches installs.
#[test]
fn an_archive_whose_fields_differ_from_the_plan_is_refused() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_raw_pkginfo(
        name,
        &format!("{}depend = glibc\n", pkginfo("1.0.0-1", &[])),
        &[("usr/bin/foo", b"binary")],
    );
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
    let (info, _) =
        crate::conflict::load_pkginfo(&cache.path().join(name), &PackageLimits::default()).unwrap();
    let archive = std::fs::read(cache.path().join(name)).unwrap();
    let step =
        || Step::Install { package: name.parse().unwrap(), reason: PackageInstallReason::Explicit };

    // What a repository entry with `%ISIZE% 124` and no `%DEPENDS%` would say.
    let planned = {
        let mut info = info.clone();
        info.size = 124;
        info.depends.clear();
        Expected::of_archive(&info)
    };
    let lock = DbLock::acquire(db.path()).unwrap();
    let error = Transaction::new(root.path(), db.path(), vec![step()], Verification::Disabled)
        .ownership(Ownership::Inherit)
        .expectations(HashMap::from([(name.to_owned(), planned)]))
        .verify(&lock, &source)
        .unwrap_err();
    let Error::UnusableSource { reason, .. } = &error else {
        panic!("expected the archive to be refused, got {error:?}");
    };
    assert!(reason.contains("size, depend differ"), "{reason}");
    assert!(!root.path().join("usr/bin/foo").exists(), "nothing should have been written");
    assert!(!cache.path().join(name).exists(), "the refused file stayed in the cache");

    // Put back, as a download would: the same archive under a matching expectation.
    std::fs::write(cache.path().join(name), &archive).unwrap();
    Transaction::new(root.path(), db.path(), vec![step()], Verification::Disabled)
        .ownership(Ownership::Inherit)
        .expectations(HashMap::from([(name.to_owned(), Expected::of_archive(&info))]))
        .verify(&lock, &source)
        .unwrap()
        .stage()
        .unwrap()
        .commit()
        .unwrap();
    assert_eq!(std::fs::read(root.path().join("usr/bin/foo")).unwrap(), b"binary");
}

/// An archive that inflates far past the size its plan declares is refused while it is read,
/// before anything is written. It stays in the cache: it passed its checksum and signature
/// checks, so a new download gives the same file.
#[test]
fn an_archive_inflating_past_its_declared_size_is_refused_while_read() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let payload = vec![b'x'; 3 * 1024 * 1024];
    let cache = cache_with_raw_pkginfo(
        name,
        &pkginfo("1.0.0-1", &[]),
        &[("usr/share/foo/big", payload.as_slice())],
    );
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
    let (info, _) =
        crate::conflict::load_pkginfo(&cache.path().join(name), &PackageLimits::default()).unwrap();

    let lock = DbLock::acquire(db.path()).unwrap();
    let error = Transaction::new(
        root.path(),
        db.path(),
        vec![Step::Install {
            package: name.parse().unwrap(),
            reason: PackageInstallReason::Explicit,
        }],
        Verification::Disabled,
    )
    .ownership(Ownership::Inherit)
    .expectations(HashMap::from([(name.to_owned(), Expected::of_archive(&info))]))
    .verify(&lock, &source)
    .unwrap_err();

    assert!(
        matches!(
            error,
            Error::PackageLimitExceeded { limit: crate::PackageLimit::DeclaredSize, .. }
        ),
        "got {error:?}"
    );
    assert!(!root.path().join("usr/share/foo/big").exists(), "nothing should be written");
    assert!(cache.path().join(name).exists(), "a signed archive was removed from the cache");
}

/// The same holds for the name: `bar`'s file name over `foo`'s archive is refused.
#[test]
fn an_archive_holding_another_package_than_planned_is_refused() {
    let name = "bar-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(name, &[("usr/bin/foo", b"binary")]);
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();

    let step =
        Step::Install { package: name.parse().unwrap(), reason: PackageInstallReason::Explicit };
    let lock = DbLock::acquire(db.path()).unwrap();
    let error = Transaction::new(root.path(), db.path(), vec![step], Verification::Disabled)
        .ownership(Ownership::Inherit)
        .verify(&lock, &source)
        .unwrap_err();

    assert!(matches!(error, Error::UnusableSource { .. }), "got {error:?}");
    assert!(!root.path().join("usr/bin/foo").exists(), "nothing should have been written");
}

/// The same package under `Optional` installs, and records `none` rather than claiming a
/// verification that did not happen.
#[test]
fn an_optional_policy_installs_and_records_that_nothing_was_verified() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(name, &[("usr/bin/foo", b"binary")]);
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
    let keys = tempfile::tempdir().unwrap();

    let lock = DbLock::acquire(db.path()).unwrap();
    Transaction::new(
        root.path(),
        db.path(),
        vec![Step::Install {
            package: name.parse().unwrap(),
            reason: PackageInstallReason::Explicit,
        }],
        Verification::Enabled {
            keyring: Keyring::open(keys.path()).unwrap(),
            policy: Policy::for_package(
                piko_db::config::SigLevel::PACKAGE | piko_db::config::SigLevel::PACKAGE_OPTIONAL,
            ),
        },
    )
    .ownership(Ownership::Inherit)
    .verify(&lock, &source)
    .unwrap()
    .stage()
    .unwrap()
    .commit()
    .unwrap();

    let text = std::fs::read_to_string(db.path().join("local/foo-1.0.0-1/desc")).unwrap();
    assert!(text.contains("%VALIDATION%\nnone\n"), "{text}");
}

/// A per-file override in `policy_overrides` is checked instead of `verification`'s own
/// fallback `policy`. This proves a package can be held to a stricter policy than the
/// transaction's default. One repository's `SigLevel` can differ from another's that way.
#[test]
fn a_policy_override_takes_precedence_over_the_fallback() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(name, &[("usr/bin/foo", b"binary")]);
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
    let keys = tempfile::tempdir().unwrap();

    let step =
        Step::Install { package: name.parse().unwrap(), reason: PackageInstallReason::Explicit };
    let lock = DbLock::acquire(db.path()).unwrap();
    let error = Transaction::new(
        root.path(),
        db.path(),
        vec![step],
        Verification::Enabled {
            keyring: Keyring::open(keys.path()).unwrap(),
            policy: Policy::for_package(
                piko_db::config::SigLevel::PACKAGE | piko_db::config::SigLevel::PACKAGE_OPTIONAL,
            ),
        },
    )
    .ownership(Ownership::Inherit)
    // The fallback above would accept an unsigned package, but this file's own override
    // requires one.
    .policy_overrides(HashMap::from([(
        name.to_owned(),
        Policy::for_package(piko_db::config::SigLevel::PACKAGE),
    )]))
    .verify(&lock, &source)
    .unwrap_err();

    assert!(matches!(error, Error::SignatureRejected { .. }), "got {error:?}");
}

/// Installs `foo-<version>` from `cache` into `root`/`db`, and returns what it did.
fn install_foo(cache: &Path, db: &Path, root: &Path, lock: &DbLock, version: &str) -> Report {
    let source = CacheDirSource::new([cache.to_path_buf()]).unwrap();
    Transaction::new(
        root,
        db,
        vec![Step::Install {
            package: format!("foo-{version}-x86_64.pkg.tar").parse().unwrap(),
            reason: PackageInstallReason::Explicit,
        }],
        Verification::Disabled,
    )
    .ownership(Ownership::Inherit)
    .verify(lock, &source)
    .unwrap()
    .stage()
    .unwrap()
    .commit()
    .unwrap()
}

/// The fake remove transaction (`add.c:508`). A file the old version owned and the new one
/// does not must go. Everything both ship survives, with the new content.
///
/// Without this, the old file stayed on disk owned by nobody: the entry naming it had just
/// been replaced.
#[test]
fn an_upgrade_deletes_the_files_the_new_version_drops() {
    let cache = tempfile::tempdir().unwrap();
    write_package(
        cache.path(),
        "foo-1.0.0-1-x86_64.pkg.tar",
        "1.0.0-1",
        &[],
        &[("usr/bin/foo", b"old"), ("usr/share/foo/dropped", b"gone soon")],
    );
    write_package(
        cache.path(),
        "foo-2.0.0-1-x86_64.pkg.tar",
        "2.0.0-1",
        &[],
        &[("usr/bin/foo", b"new")],
    );

    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let lock = DbLock::acquire(db.path()).unwrap();

    install_foo(cache.path(), db.path(), root.path(), &lock, "1.0.0-1");
    assert!(root.path().join("usr/share/foo/dropped").exists());

    install_foo(cache.path(), db.path(), root.path(), &lock, "2.0.0-1");

    assert!(
        !root.path().join("usr/share/foo/dropped").exists(),
        "the dropped file was orphaned on disk"
    );
    // Its directory, which the new version does not ship either, went with it.
    assert!(!root.path().join("usr/share/foo").exists(), "the emptied directory stayed");
    // Everything both versions ship survives, holding the new content.
    assert_eq!(std::fs::read(root.path().join("usr/bin/foo")).unwrap(), b"new");
    assert!(root.path().join("usr/bin").is_dir(), "a shared directory was destroyed");

    let local = LocalDatabase::open(db.path().join("local")).unwrap();
    let package = local.get_str("foo").expect("the new entry was not recorded");
    assert_eq!(package.version().to_string(), "2.0.0-1");
    assert_eq!(
        package.file_list().unwrap().collect::<Vec<_>>(),
        ["usr/", "usr/bin/", "usr/bin/foo"]
    );
}

/// A backup file the new version still ships is left exactly where it is — no `.pacsave`,
/// no deletion. `should_skip_file`'s third clause (`remove.c:594`). Removing it would
/// throw away the user's edits a moment before the new copy lands beside them.
#[test]
fn an_upgrade_leaves_a_backup_file_the_new_version_still_ships() {
    let cache = tempfile::tempdir().unwrap();
    for version in ["1.0.0-1", "2.0.0-1"] {
        write_package(
            cache.path(),
            &format!("foo-{version}-x86_64.pkg.tar"),
            version,
            &["etc/foo.conf"],
            &[("etc/foo.conf", b"shipped")],
        );
    }

    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let lock = DbLock::acquire(db.path()).unwrap();

    install_foo(cache.path(), db.path(), root.path(), &lock, "1.0.0-1");
    // The install recorded the hash of what it shipped, so this edit is detectable —
    // which is the whole point of `%BACKUP%`.
    std::fs::write(root.path().join("etc/foo.conf"), b"edited by the user").unwrap();

    let report = install_foo(cache.path(), db.path(), root.path(), &lock, "2.0.0-1");

    assert!(report.pacsaves.is_empty(), "{:?}", report.pacsaves);
    assert!(
        !root.path().join("etc/foo.conf.pacsave").exists(),
        "a .pacsave was created for a file the new version still manages"
    );
    // The user's edit survives untouched. The two versions ship the same bytes, so
    // `resolve_backup`'s second rule keeps what is there and drops the `.pacnew`.
    assert_eq!(std::fs::read(root.path().join("etc/foo.conf")).unwrap(), b"edited by the user");
    assert!(
        !root.path().join("etc/foo.conf.pacnew").exists(),
        "a redundant .pacnew was left behind"
    );
}

/// But a modified backup file the new version **drops** is saved rather than deleted.
/// This is the one outcome with no recovery if it goes wrong.
#[test]
fn an_upgrade_saves_a_modified_backup_file_the_new_version_drops() {
    let cache = tempfile::tempdir().unwrap();
    write_package(
        cache.path(),
        "foo-1.0.0-1-x86_64.pkg.tar",
        "1.0.0-1",
        &["etc/foo.conf"],
        &[("etc/foo.conf", b"shipped"), ("usr/bin/foo", b"old")],
    );
    write_package(
        cache.path(),
        "foo-2.0.0-1-x86_64.pkg.tar",
        "2.0.0-1",
        &[],
        &[("usr/bin/foo", b"new")],
    );

    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let lock = DbLock::acquire(db.path()).unwrap();

    install_foo(cache.path(), db.path(), root.path(), &lock, "1.0.0-1");
    std::fs::write(root.path().join("etc/foo.conf"), b"edited by the user").unwrap();

    let report = install_foo(cache.path(), db.path(), root.path(), &lock, "2.0.0-1");

    assert_eq!(report.pacsaves, [PathBuf::from("etc/foo.conf.pacsave")]);
    assert_eq!(
        std::fs::read(root.path().join("etc/foo.conf.pacsave")).unwrap(),
        b"edited by the user"
    );
    assert!(!root.path().join("etc/foo.conf").exists(), "the original was left behind");
}

/// A second save rotates the first out of the way rather than writing over it.
///
/// Both copies are the user's own edits, from two different times. Overwriting one is a
/// loss nothing recovers from, which is why `shift_pacsave` (`remove.c:347`) exists.
#[test]
fn a_second_pacsave_rotates_the_first_one_out_of_the_way() {
    let cache = tempfile::tempdir().unwrap();
    for version in ["1.0.0-1", "2.0.0-1", "3.0.0-1"] {
        write_package(
            cache.path(),
            &format!("foo-{version}-x86_64.pkg.tar"),
            version,
            &["etc/foo.conf"],
            &[("etc/foo.conf", b"shipped"), ("usr/bin/foo", b"binary")],
        );
    }
    // The version that drops the backup file, so each install of it saves what is there.
    write_package(
        cache.path(),
        "foo-9.0.0-1-x86_64.pkg.tar",
        "9.0.0-1",
        &[],
        &[("usr/bin/foo", b"binary")],
    );

    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let lock = DbLock::acquire(db.path()).unwrap();

    // Three rounds, each editing the file and then upgrading to the version that drops it.
    for (round, edit) in
        [b"first edit".as_slice(), b"second edit", b"third edit"].iter().enumerate()
    {
        let version = ["1.0.0-1", "2.0.0-1", "3.0.0-1"].get(round).unwrap();
        install_foo(cache.path(), db.path(), root.path(), &lock, version);
        std::fs::write(root.path().join("etc/foo.conf"), edit).unwrap();
        let report = install_foo(cache.path(), db.path(), root.path(), &lock, "9.0.0-1");
        assert_eq!(report.pacsaves, [PathBuf::from("etc/foo.conf.pacsave")]);
        assert!(report.backup_problems.is_empty(), "{:?}", report.backup_problems);
    }

    // The newest save is the plain one; the older two moved up, oldest furthest.
    assert_eq!(std::fs::read(root.path().join("etc/foo.conf.pacsave")).unwrap(), b"third edit");
    assert_eq!(std::fs::read(root.path().join("etc/foo.conf.pacsave.1")).unwrap(), b"second edit");
    assert_eq!(std::fs::read(root.path().join("etc/foo.conf.pacsave.2")).unwrap(), b"first edit");
}

/// A package whose archive lists a member twice still produces a usable entry.
///
/// The whole chain is covered: `install` claims the path once, `record::files` writes one line, and
/// the entry can be read back and removed. libalpm writes the duplicate, and reads it back without
/// complaint.
#[test]
fn a_package_that_lists_a_member_twice_stays_manageable() {
    let cache = tempfile::tempdir().unwrap();
    let mut builder = tar::Builder::new(Vec::new());
    let mut add = |path: &str, contents: &[u8], directory: bool| {
        let mut header = tar::Header::new_gnu();
        header.set_mode(if directory { 0o755 } else { 0o644 });
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(0);
        header.set_size(contents.len() as u64);
        if directory {
            header.set_entry_type(tar::EntryType::Directory);
        }
        header.set_cksum();
        builder.append_data(&mut header, path, contents).unwrap();
    };
    add(".PKGINFO", pkginfo("1.0.0-1", &[]).as_bytes(), false);
    add("usr/", &[][..], true);
    add("usr/bin/", &[][..], true);
    add("usr/bin/foo", b"binary", false);
    add("usr/", &[][..], true);
    std::fs::write(cache.path().join("foo-1.0.0-1-x86_64.pkg.tar"), builder.into_inner().unwrap())
        .unwrap();

    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let lock = DbLock::acquire(db.path()).unwrap();
    install_foo(cache.path(), db.path(), root.path(), &lock, "1.0.0-1");

    // This checks the record itself, because the assertion below would also pass on a
    // list that merely happens to parse.
    let text = std::fs::read_to_string(db.path().join("local/foo-1.0.0-1/files")).unwrap();
    assert_eq!(text.matches("usr/\n").count(), 1, "{text}");

    let local = LocalDatabase::open(db.path().join("local")).unwrap();
    let package = local.get_str("foo").expect("the entry was not recorded");
    assert_eq!(
        package.file_list().expect("the entry piko wrote will not re-open").collect::<Vec<_>>(),
        ["usr/", "usr/bin/", "usr/bin/foo"]
    );

    // It can actually be removed now, which is what an unreadable entry prevented.
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
    let entry = EntryName::parse("foo-1.0.0-1").unwrap();
    Transaction::new(
        root.path(),
        db.path(),
        vec![Step::Remove { entry, no_save: false }],
        Verification::Disabled,
    )
    .verify(&lock, &source)
    .unwrap()
    .stage()
    .unwrap()
    .commit()
    .unwrap();
    assert!(!root.path().join("usr/bin/foo").exists());
}

/// The headline case: a **fresh** install records `%BACKUP%`.
///
/// `add.c:333`'s `if(backup)` sits outside the `notouch || needbackup` branch. So libalpm
/// records a hash for every backup file it extracted, including one that was simply not on
/// the system before. This is what `extract_step`'s `Filters` are for. A default `Filters`
/// leaves `is_backup` always false, and then no fresh install records a hash.
#[test]
fn a_fresh_install_records_the_backup_hash() {
    let cache = tempfile::tempdir().unwrap();
    write_package(
        cache.path(),
        "foo-1.0.0-1-x86_64.pkg.tar",
        "1.0.0-1",
        &["etc/foo.conf"],
        &[("etc/foo.conf", b"shipped"), ("usr/bin/foo", b"binary")],
    );

    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let lock = DbLock::acquire(db.path()).unwrap();
    install_foo(cache.path(), db.path(), root.path(), &lock, "1.0.0-1");

    let expected = alpm_types::Md5Checksum::calculate_from(b"shipped").to_string();
    let text = std::fs::read_to_string(db.path().join("local/foo-1.0.0-1/files")).unwrap();
    assert!(text.contains(&format!("%BACKUP%\netc/foo.conf\t{expected}")), "{text}");

    // piko's own reader gives it back, which is what the next upgrade depends on.
    let local = LocalDatabase::open(db.path().join("local")).unwrap();
    let backups = local.get_str("foo").unwrap().backups().unwrap().to_vec();
    assert_eq!(backups.len(), 1, "{backups:?}");
}

/// The case the whole `.pacnew` mechanism exists for: the user edited the file *and* the
/// package changed it. Neither copy may be discarded, so both stay.
#[test]
fn an_upgrade_leaves_a_pacnew_when_the_user_and_the_package_both_changed_it() {
    let cache = tempfile::tempdir().unwrap();
    for (version, shipped) in [("1.0.0-1", &b"first"[..]), ("2.0.0-1", &b"second"[..])] {
        write_package(
            cache.path(),
            &format!("foo-{version}-x86_64.pkg.tar"),
            version,
            &["etc/foo.conf"],
            &[("etc/foo.conf", shipped)],
        );
    }

    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let lock = DbLock::acquire(db.path()).unwrap();

    install_foo(cache.path(), db.path(), root.path(), &lock, "1.0.0-1");
    std::fs::write(root.path().join("etc/foo.conf"), b"edited by the user").unwrap();

    install_foo(cache.path(), db.path(), root.path(), &lock, "2.0.0-1");

    assert_eq!(
        std::fs::read(root.path().join("etc/foo.conf")).unwrap(),
        b"edited by the user",
        "the user's configuration was overwritten"
    );
    assert_eq!(std::fs::read(root.path().join("etc/foo.conf.pacnew")).unwrap(), b"second");
    // `%BACKUP%` records what the *package* shipped, not what is on disk. It is the
    // baseline the next upgrade compares against, not a description of the file.
    let expected = alpm_types::Md5Checksum::calculate_from(b"second").to_string();
    let text = std::fs::read_to_string(db.path().join("local/foo-2.0.0-1/files")).unwrap();
    assert!(text.contains(&expected), "{text}");
}

/// A `NoExtract` path is never written, never owned, and never reported to a hook.
///
/// The last of the three is why this is one change. A hook told a path changed that
/// nothing was allowed to write would be a lie.
#[test]
fn a_no_extract_path_is_absent_from_the_root_the_entry_and_the_hooks() {
    let cache = tempfile::tempdir().unwrap();
    write_package(
        cache.path(),
        "foo-1.0.0-1-x86_64.pkg.tar",
        "1.0.0-1",
        &[],
        &[("usr/bin/foo", b"binary"), ("usr/share/locale/de.mo", b"translation")],
    );

    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let lock = DbLock::acquire(db.path()).unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();

    let patterns = Patterns {
        no_extract: PatternList::new(vec!["usr/share/locale/*".to_owned()]),
        no_upgrade: PatternList::default(),
    };
    let verified = Transaction::new(
        root.path(),
        db.path(),
        vec![Step::Install {
            package: "foo-1.0.0-1-x86_64.pkg.tar".parse().unwrap(),
            reason: PackageInstallReason::Explicit,
        }],
        Verification::Disabled,
    )
    .ownership(Ownership::Inherit)
    .patterns(patterns.clone())
    .verify(&lock, &source)
    .unwrap();

    // The hooks are told the same list extraction obeys, from the same setting.
    assert_eq!(verified.state.summary.no_extract, patterns.no_extract);

    verified.stage().unwrap().commit().unwrap();

    assert!(!root.path().join("usr/share/locale/de.mo").exists(), "it was written anyway");
    assert!(root.path().join("usr/bin/foo").exists());
    let text = std::fs::read_to_string(db.path().join("local/foo-1.0.0-1/files")).unwrap();
    assert!(!text.contains("de.mo"), "the entry claims a file that is not there:\n{text}");
}

/// The log names the directory, the mode it has and the mode the package records, in
/// libalpm's words.
#[test]
fn a_directory_permission_difference_is_logged() {
    use std::os::unix::fs::PermissionsExt as _;
    let cache = tempfile::tempdir().unwrap();
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    write_package(cache.path(), name, "1.0.0-1", &[], &[("etc/foo/key", b"secret")]);

    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("etc/foo");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::set_permissions(root.path().join("etc"), std::fs::Permissions::from_mode(0o755))
        .unwrap();
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    let lock = DbLock::acquire(db.path()).unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
    let log = cache.path().join("pacman.log");

    Transaction::new(
        root.path(),
        db.path(),
        vec![Step::Install {
            package: name.parse().unwrap(),
            reason: PackageInstallReason::Explicit,
        }],
        Verification::Disabled,
    )
    .ownership(Ownership::Inherit)
    .recording(Recording::new(db.path(), Some(log.clone()), crate::history::LocalZone::UTC))
    .verify(&lock, &source)
    .unwrap()
    .stage()
    .unwrap()
    .commit()
    .unwrap();

    let text = std::fs::read_to_string(&log).unwrap();
    let expected = format!(
        "[PIKO] warning: directory permissions differ on {}/, filesystem: 700  package: 755",
        directory.display()
    );
    assert!(text.contains(&expected), "{text}");
    assert_eq!(text.matches("permissions differ").count(), 1, "{text}");
}

/// A `NoUpgrade` path is never overwritten and never removed.
///
/// This checks both halves, because libalpm consults the same list in two places —
/// `add.c:303` and `should_skip_file` (`remove.c:592`). Wiring only the first would let
/// `remove` delete the very file the directive protects.
#[test]
fn a_no_upgrade_path_is_neither_overwritten_nor_removed() {
    let cache = tempfile::tempdir().unwrap();
    for version in ["1.0.0-1", "2.0.0-1"] {
        write_package(
            cache.path(),
            &format!("foo-{version}-x86_64.pkg.tar"),
            version,
            // Declared `%BACKUP%` *as well*, which is the sharp case. Without it, the
            // three-way rule has no original to compare against, and keeps both anyway.
            // The test would then pass even with `NoUpgrade` ignored.
            &["etc/foo.conf"],
            &[("etc/foo.conf", version.as_bytes())],
        );
    }

    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let lock = DbLock::acquire(db.path()).unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
    let patterns = Patterns {
        no_extract: PatternList::default(),
        no_upgrade: PatternList::new(vec!["etc/foo.conf".to_owned()]),
    };

    let install = |version: &str| {
        Transaction::new(
            root.path(),
            db.path(),
            vec![Step::Install {
                package: format!("foo-{version}-x86_64.pkg.tar").parse().unwrap(),
                reason: PackageInstallReason::Explicit,
            }],
            Verification::Disabled,
        )
        .ownership(Ownership::Inherit)
        .patterns(patterns.clone())
        .verify(&lock, &source)
        .unwrap()
        .stage()
        .unwrap()
        .commit()
        .unwrap()
    };

    install("1.0.0-1");
    // Deliberately *not* edited. `%BACKUP%` records what 1.0.0-1 shipped. So the three-way
    // rule would find `original == local`, conclude the user never touched it, and install
    // the new version. That is exactly what `NoUpgrade` forbids. libalpm never gets there:
    // `notouch` is decided first, and no hash is compared (`add.c:303`).
    install("2.0.0-1");

    assert_eq!(
        std::fs::read(root.path().join("etc/foo.conf")).unwrap(),
        b"1.0.0-1",
        "NoUpgrade did not protect the installed file"
    );
    assert_eq!(
        std::fs::read(root.path().join("etc/foo.conf.pacnew")).unwrap(),
        b"2.0.0-1",
        "the packaged version should be waiting beside it"
    );

    // The removal leaves it too.
    let entry = EntryName::parse("foo-2.0.0-1").unwrap();
    Transaction::new(
        root.path(),
        db.path(),
        vec![Step::Remove { entry, no_save: false }],
        Verification::Disabled,
    )
    .patterns(patterns)
    .verify(&lock, &source)
    .unwrap()
    .stage()
    .unwrap()
    .commit()
    .unwrap();
    assert_eq!(
        std::fs::read(root.path().join("etc/foo.conf")).unwrap(),
        b"1.0.0-1",
        "the removal deleted a file NoUpgrade protects"
    );
}

/// An install as a dependency records `%REASON%`, matching pacman.
#[test]
fn a_dependency_install_records_its_reason() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(name, &[("usr/bin/foo", b"binary")]);
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();

    let lock = DbLock::acquire(db.path()).unwrap();
    Transaction::new(
        root.path(),
        db.path(),
        vec![Step::Install {
            package: name.parse().unwrap(),
            reason: PackageInstallReason::Depend,
        }],
        Verification::Disabled,
    )
    .ownership(Ownership::Inherit)
    .verify(&lock, &source)
    .unwrap()
    .stage()
    .unwrap()
    .commit()
    .unwrap();

    let text = std::fs::read_to_string(db.path().join("local/foo-1.0.0-1/desc")).unwrap();
    assert!(text.contains("%REASON%\n1\n"), "{text}");
}

/// Installs the package `name` from `cache` under `verification` and `published`, and
/// returns its `%VALIDATION%` lines.
fn install_validated(
    cache: &Path,
    name: &str,
    verification: Verification,
    published: Option<Published>,
) -> Result<Vec<String>> {
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source = CacheDirSource::new([cache.to_path_buf()]).unwrap();
    let step =
        Step::Install { package: name.parse().unwrap(), reason: PackageInstallReason::Explicit };
    let published: HashMap<String, Published> =
        published.into_iter().map(|published| (name.to_owned(), published)).collect();
    let lock = DbLock::acquire(db.path()).unwrap();
    Transaction::new(root.path(), db.path(), vec![step], verification)
        .ownership(Ownership::Inherit)
        .published(published)
        .verify(&lock, &source)?
        .stage()?
        .commit()?;

    let desc = std::fs::read_to_string(db.path().join("local/foo-1.0.0-1/desc")).unwrap();
    Ok(desc
        .split("%VALIDATION%\n")
        .nth(1)
        .unwrap()
        .lines()
        .take_while(|line| !line.is_empty())
        .map(str::to_owned)
        .collect())
}

/// What a database publishes for the bytes of `file`, with `signature` if it has one.
fn published_for(file: &Path, signature: Option<&[u8]>) -> Published {
    use base64::Engine as _;
    let sha256 = alpm_types::Sha256Checksum::calculate_from(std::fs::read(file).unwrap());
    let signature = signature.map(|bytes| {
        let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
        alpm_types::Base64OpenPGPSignature::new(encoded).unwrap()
    });
    Published::new(sha256, signature)
}

/// A GnuPG home with one generated signing key.
///
/// A key generated locally is ultimately trusted, so `TrustedOnly` accepts its signatures.
fn signing_keyring() -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt as _;
    let home = tempfile::tempdir().unwrap();
    std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let output = std::process::Command::new("gpg")
        .arg("--homedir")
        .arg(home.path())
        .args(["--batch", "--pinentry-mode", "loopback", "--passphrase", ""])
        .args(["--quick-generate-key", "piko test <test@example.invalid>", "ed25519"])
        .args(["sign", "never"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    home
}

/// A detached signature of `file`, made with the key in `home`.
fn detached_signature(home: &Path, file: &Path) -> Vec<u8> {
    let output = std::process::Command::new("gpg")
        .arg("--homedir")
        .arg(home)
        .args(["--batch", "--pinentry-mode", "loopback", "--passphrase", ""])
        .args(["--output", "-", "--detach-sign"])
        .arg(file)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    output.stdout
}

/// Package signatures checked under `SigLevel = Required`, against the keyring in `home`.
fn required(home: &Path) -> Verification {
    Verification::Enabled {
        keyring: Keyring::open(home).unwrap(),
        policy: Policy::for_package(piko_db::config::SigLevel::PACKAGE),
    }
}

/// A repository package whose SHA-256 is not the one its database publishes is refused and
/// removed from the cache. Signature checking is off: libalpm compares `%SHA256SUM%` under
/// `SigLevel = Never` too.
#[test]
fn a_package_whose_checksum_differs_from_its_database_is_refused_and_removed() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(name, &[("usr/bin/foo", b"binary")]);
    let other = cache_with_package(name, &[("usr/bin/foo", b"another binary")]);
    let published = published_for(&other.path().join(name), None);

    let error =
        install_validated(cache.path(), name, Verification::Disabled, Some(published)).unwrap_err();

    let Error::ChecksumMismatch { discarded, .. } = &error else {
        panic!("expected a checksum mismatch, got {error:?}");
    };
    assert_eq!(*discarded, crate::Discarded::Removed);
    assert!(!cache.path().join(name).exists(), "the refused file stayed in the cache");
}

/// Serves a cache, and announces its packages last one first, as if each had just arrived.
#[derive(Debug)]
struct Announcing(CacheDirSource);

impl crate::source::PackageSource for Announcing {
    fn locate(&self, file_name: &PackageFileName) -> Result<crate::source::Location> {
        self.0.locate(file_name)
    }

    fn discard(&self, location: &crate::source::Location) -> Result<bool> {
        self.0.discard(location)
    }

    fn prefetch_with(
        &self,
        file_names: &[PackageFileName],
        ready: &(dyn Fn(&PackageFileName) + Sync),
    ) -> Result<()> {
        file_names.iter().rev().for_each(ready);
        Ok(())
    }
}

/// A package checked as it arrives changes no answer. The refusal returned is still the first
/// one in step order, a refused package still comes before an archive that cannot be read,
/// and only the package it names is removed.
#[test]
fn a_refusal_found_during_the_downloads_keeps_its_place() {
    let file = |name: &str| format!("{name}-1.0.0-1-x86_64.pkg.tar");
    for early in [false, true] {
        let cache = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let mut published = HashMap::new();
        // `aaa` is the published file, and no archive. The others are not the published ones.
        for name in ["aaa", "bbb", "ccc"] {
            let cached = cache.path().join(file(name));
            std::fs::write(&cached, b"not an archive").unwrap();
            let expected = if name == "aaa" { cached } else { other.path().join(name) };
            if name != "aaa" {
                std::fs::write(&expected, b"another build").unwrap();
            }
            published.insert(file(name), published_for(&expected, None));
        }
        let steps = ["aaa", "bbb", "ccc"]
            .map(|name| Step::Install {
                package: file(name).parse().unwrap(),
                reason: PackageInstallReason::Explicit,
            })
            .to_vec();
        let cached = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
        let source: Box<dyn crate::source::PackageSource> =
            if early { Box::new(Announcing(cached)) } else { Box::new(cached) };
        let (db, root) = (dbpath(), tempfile::tempdir().unwrap());
        let lock = DbLock::acquire(db.path()).unwrap();

        let error = Transaction::new(root.path(), db.path(), steps, Verification::Disabled)
            .published(published)
            .verify(&lock, source.as_ref())
            .unwrap_err();

        let Error::ChecksumMismatch { package, discarded, .. } = &error else {
            panic!("expected a checksum mismatch, got {error:?}");
        };
        assert!(package.ends_with(file("bbb")), "{package:?}, early: {early}");
        assert_eq!(*discarded, crate::Discarded::Removed);
        let left = ["aaa", "bbb", "ccc"].map(|name| cache.path().join(file(name)).exists());
        assert_eq!(left, [true, false, true], "early: {early}");
    }
}

/// A package that matches its database's checksum installs, and `%VALIDATION%` says what
/// was checked. A package with nothing published records `none`, as before.
#[test]
fn a_package_matching_its_database_checksum_records_sha256() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(name, &[("usr/bin/foo", b"binary")]);
    let published = published_for(&cache.path().join(name), None);

    let validation =
        install_validated(cache.path(), name, Verification::Disabled, Some(published)).unwrap();
    assert_eq!(validation, ["sha256"]);

    let validation = install_validated(cache.path(), name, Verification::Disabled, None);
    assert_eq!(validation.unwrap(), ["none"]);
}

/// With signatures checked, the database's signature is checked in place of the `.sig`
/// beside the file, as `_alpm_pkg_validate_internal` does. A `.sig` that is not a signature
/// at all changes nothing. The checksum is not compared: the signature covers the file.
#[test]
fn a_database_signature_is_checked_in_place_of_the_sig_beside_the_file() {
    let keys = signing_keyring();
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(name, &[("usr/bin/foo", b"binary")]);
    let file = cache.path().join(name);
    let signature = detached_signature(keys.path(), &file);
    std::fs::write(piko_sig::signature_path(&file), b"not a signature").unwrap();
    let published = published_for(&file, Some(&signature));

    let validation = install_validated(cache.path(), name, required(keys.path()), Some(published));
    assert_eq!(validation.unwrap(), ["pgp"]);
}

/// A database signature over other bytes refuses the package, although a good `.sig` sits
/// beside it. The file and its `.sig` are removed from the cache.
#[test]
fn a_database_signature_that_does_not_match_refuses_the_package() {
    let keys = signing_keyring();
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(name, &[("usr/bin/foo", b"binary")]);
    let file = cache.path().join(name);
    std::fs::write(piko_sig::signature_path(&file), detached_signature(keys.path(), &file))
        .unwrap();
    let other = cache_with_package(name, &[("usr/bin/foo", b"another binary")]);
    let signature_of_other = detached_signature(keys.path(), &other.path().join(name));
    let published = published_for(&file, Some(&signature_of_other));

    let error =
        install_validated(cache.path(), name, required(keys.path()), Some(published)).unwrap_err();
    let Error::SignatureRejected { discarded, .. } = &error else {
        panic!("expected a signature refusal, got {error:?}");
    };
    assert_eq!(*discarded, crate::Discarded::Removed);
    assert!(!file.exists(), "the refused file stayed in the cache");
    assert!(!piko_sig::signature_path(&file).exists(), "its .sig stayed in the cache");
}

/// A `.sig` made by a key the keyring does not hold refuses the package, and the file and
/// its `.sig` are removed from the cache, as `prompt_to_delete` removes them.
#[test]
fn a_package_whose_sig_is_refused_is_removed_from_the_cache() {
    let keys = signing_keyring();
    let stranger = signing_keyring();
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(name, &[("usr/bin/foo", b"binary")]);
    let file = cache.path().join(name);
    std::fs::write(piko_sig::signature_path(&file), detached_signature(stranger.path(), &file))
        .unwrap();

    let error = install_validated(cache.path(), name, required(keys.path()), None).unwrap_err();
    let Error::SignatureRejected { refusal, discarded, .. } = &error else {
        panic!("expected a signature refusal, got {error:?}");
    };
    assert!(
        matches!(refusal, crate::SignatureRefusal::Policy(piko_sig::Rejection::KeyUnknown { .. })),
        "{refusal:?}"
    );
    assert_eq!(error.remedies().len(), 2, "an unknown key comes with what to do");
    assert_eq!(*discarded, crate::Discarded::Removed);
    assert!(!file.exists(), "the refused file stayed in the cache");
    assert!(!piko_sig::signature_path(&file).exists(), "its .sig stayed in the cache");
}

/// With no database signature, the `.sig` beside the file is checked, and the checksum is
/// compared too.
#[test]
fn without_a_database_signature_the_sig_and_the_checksum_are_both_checked() {
    let keys = signing_keyring();
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(name, &[("usr/bin/foo", b"binary")]);
    let file = cache.path().join(name);
    std::fs::write(piko_sig::signature_path(&file), detached_signature(keys.path(), &file))
        .unwrap();
    let published = published_for(&file, None);

    let validation = install_validated(cache.path(), name, required(keys.path()), Some(published));
    assert_eq!(validation.unwrap(), ["sha256", "pgp"]);
}

/// A journal left by an unfinished transaction refuses the next one in `verify`, before any
/// package is read, and the journal is left as it was.
#[test]
fn a_leftover_journal_refuses_the_transaction_in_verify() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(name, &[("usr/bin/foo", b"binary")]);
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
    let leftover = [crate::journal::Intent::Remove { entry: "bar-1.0-1".to_owned() }];
    std::mem::forget(
        crate::journal::Journal::begin(db.path(), root.path(), &leftover, None).unwrap(),
    );
    let journal = std::fs::read(db.path().join(crate::journal::JOURNAL_FILE)).unwrap();

    let step =
        Step::Install { package: name.parse().unwrap(), reason: PackageInstallReason::Explicit };
    let lock = DbLock::acquire(db.path()).unwrap();
    let error = Transaction::new(root.path(), db.path(), vec![step], Verification::Disabled)
        .ownership(Ownership::Inherit)
        .verify(&lock, &source)
        .unwrap_err();

    assert!(matches!(error, Error::UnfinishedTransaction { .. }), "got {error:?}");
    assert_eq!(std::fs::read(db.path().join(crate::journal::JOURNAL_FILE)).unwrap(), journal);
}

/// A journal that appears between `verify` and `stage` refuses `stage`, and is not written
/// over. `stage` runs under `db.lck`, so this is the refusal no race can pass.
#[test]
fn a_journal_written_after_verify_refuses_stage() {
    let name = "foo-1.0.0-1-x86_64.pkg.tar";
    let cache = cache_with_package(name, &[("usr/bin/foo", b"binary")]);
    let db = dbpath();
    let root = tempfile::tempdir().unwrap();
    let source = CacheDirSource::new([cache.path().to_path_buf()]).unwrap();
    let step =
        Step::Install { package: name.parse().unwrap(), reason: PackageInstallReason::Explicit };
    let lock = DbLock::acquire(db.path()).unwrap();
    let verified = Transaction::new(root.path(), db.path(), vec![step], Verification::Disabled)
        .ownership(Ownership::Inherit)
        .verify(&lock, &source)
        .unwrap();

    let other = [crate::journal::Intent::Remove { entry: "bar-1.0-1".to_owned() }];
    std::mem::forget(crate::journal::Journal::begin(db.path(), root.path(), &other, None).unwrap());
    let journal = std::fs::read(db.path().join(crate::journal::JOURNAL_FILE)).unwrap();

    let error = verified.stage().unwrap_err();
    assert!(matches!(error, Error::UnfinishedTransaction { .. }), "got {error:?}");
    assert_eq!(std::fs::read(db.path().join(crate::journal::JOURNAL_FILE)).unwrap(), journal);
    assert!(!root.path().join("usr/bin/foo").exists(), "files were written anyway");
}

/// The release that runs in the tests of the kept modules.
const RUNNING: &str = "6.12.1-1-MANJARO";

/// A kernel package whose release is `release`, in `cache`.
fn write_kernel(cache: &Path, version: &str, release: &str) -> PackageFileName {
    use tar::EntryType::{Directory, Regular};

    let directory = format!("usr/lib/modules/{release}/");
    let below = |name: &str| format!("{directory}{name}");
    let (image, order, kernel, module) =
        (below("vmlinuz"), below("modules.order"), below("kernel/"), below("kernel/usb.ko.zst"));
    let members = [
        ("usr/", Directory),
        ("usr/lib/", Directory),
        ("usr/lib/modules/", Directory),
        (directory.as_str(), Directory),
        (kernel.as_str(), Directory),
        (module.as_str(), Regular),
        (order.as_str(), Regular),
        (image.as_str(), Regular),
    ];
    write_raw_package(cache, "linux", version, &members)
}

/// [`run_steps`] while the kernel `running` runs in `root`.
fn run_steps_on(
    running: &str,
    cache: &Path,
    db: &Path,
    root: &Path,
    steps: Vec<Step>,
) -> Result<Report> {
    let source = CacheDirSource::new([cache.to_path_buf()]).unwrap();
    let lock = DbLock::acquire(db).unwrap();
    let mut transaction = Transaction::new(root, db, steps, Verification::Disabled)
        .ownership(Ownership::Inherit)
        .check_space(true);
    transaction.running = Some(running.to_owned());
    transaction.verify(&lock, &source)?.stage()?.commit()
}

/// The running kernel, installed then updated, with its modules kept.
struct UpdatedKernel {
    cache: tempfile::TempDir,
    db: tempfile::TempDir,
    root: tempfile::TempDir,
    report: Report,
}

impl UpdatedKernel {
    fn new() -> Self {
        let (cache, db, root) =
            (tempfile::tempdir().unwrap(), dbpath(), tempfile::tempdir().unwrap());
        let old = write_kernel(cache.path(), "6.12.1-1", RUNNING);
        let new = write_kernel(cache.path(), "6.12.2-1", "6.12.2-1-MANJARO");
        let run = |package| {
            let steps = vec![install_step(package)];
            run_steps_on(RUNNING, cache.path(), db.path(), root.path(), steps).unwrap()
        };
        run(old);
        let report = run(new);
        Self { cache, db, root, report }
    }

    fn modules(&self, release: &str, name: &str) -> PathBuf {
        self.root.path().join("usr/lib/modules").join(release).join(name)
    }

    fn record(&self, release: &str) -> PathBuf {
        self.root.path().join(crate::kept_modules::RECORD_DIR).join(release)
    }

    /// Installs an unrelated package while the kernel `running` runs.
    fn install_another(&self, running: &str) -> Result<Report> {
        let package = write_raw_package(
            self.cache.path(),
            "foo",
            "1.0.0-1",
            &[
                ("usr/", tar::EntryType::Directory),
                ("usr/bin/", tar::EntryType::Directory),
                ("usr/bin/foo", tar::EntryType::Regular),
            ],
        );
        let steps = vec![install_step(package)];
        run_steps_on(running, self.cache.path(), self.db.path(), self.root.path(), steps)
    }
}

/// The modules stay, the image goes, and no file is reported as left behind.
#[test]
fn an_update_of_the_running_kernel_leaves_its_modules_on_disk() {
    let system = UpdatedKernel::new();

    assert!(system.modules(RUNNING, "kernel/usb.ko.zst").is_file());
    assert!(system.modules(RUNNING, "modules.order").is_file());
    assert!(!system.modules(RUNNING, "vmlinuz").exists());
    assert!(system.modules("6.12.2-1-MANJARO", "vmlinuz").is_file());
    assert_eq!(system.report.modules_kept.as_deref(), Some(RUNNING));
    assert!(system.report.modules_note().is_some());
    assert!(system.report.warnings().is_empty(), "{:?}", system.report);
    assert_eq!(system.report.restart_advised, ["linux"]);
}

/// Without a record nothing would ever delete the files, so they go with their package.
#[test]
fn modules_whose_record_cannot_be_written_are_deleted_and_reported() {
    let (cache, db, root) = (tempfile::tempdir().unwrap(), dbpath(), tempfile::tempdir().unwrap());
    std::fs::write(root.path().join("var"), b"in the way").unwrap();
    let old = write_kernel(cache.path(), "6.12.1-1", RUNNING);
    let new = write_kernel(cache.path(), "6.12.2-1", "6.12.2-1-MANJARO");
    let run = |package| {
        let steps = vec![install_step(package)];
        run_steps_on(RUNNING, cache.path(), db.path(), root.path(), steps).unwrap()
    };
    run(old);
    let report = run(new);

    assert!(!root.path().join("usr/lib/modules").join(RUNNING).exists());
    assert_eq!(report.modules_kept, None);
    assert_eq!(report.warnings().len(), 1, "{report:?}");
}

/// An undo before the restart installs the running kernel again, over the files that stayed.
#[test]
fn the_running_kernel_is_installed_again_over_its_kept_modules() {
    let system = UpdatedKernel::new();
    let old = write_kernel(system.cache.path(), "6.12.1-1", RUNNING);
    let steps = vec![install_step(old)];
    let (cache, db, root) = (system.cache.path(), system.db.path(), system.root.path());
    run_steps_on(RUNNING, cache, db, root, steps).unwrap();

    assert!(system.modules(RUNNING, "vmlinuz").is_file());
    assert!(!system.modules("6.12.2-1-MANJARO", "").exists());
    // The record is still there, and its files have an owner again.
    let report = system.install_another("6.6.1-1-lts").unwrap();
    assert!(report.warnings().is_empty(), "{report:?}");
    assert!(system.modules(RUNNING, "kernel/usb.ko.zst").is_file());
    assert!(!system.record(RUNNING).exists());
}

/// A file that piko did not keep stays a conflict, in the same directory.
#[test]
fn a_file_no_record_lists_is_still_a_conflict() {
    let system = UpdatedKernel::new();
    std::fs::write(system.modules(RUNNING, "vmlinuz"), b"the user's").unwrap();
    let old = write_kernel(system.cache.path(), "6.12.1-1", RUNNING);
    let steps = vec![install_step(old)];
    let (cache, db, root) = (system.cache.path(), system.db.path(), system.root.path());
    match run_steps_on(RUNNING, cache, db, root, steps) {
        Err(Error::FileConflicts { conflicts }) => assert_eq!(conflicts.len(), 1, "{conflicts:?}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_first_transaction_under_another_kernel_deletes_what_was_kept() {
    let system = UpdatedKernel::new();
    // What `depmod` writes, and a file nobody recorded.
    std::fs::write(system.modules(RUNNING, "modules.dep"), b"").unwrap();

    system.install_another(RUNNING).unwrap();
    assert!(system.modules(RUNNING, "kernel/usb.ko.zst").is_file());

    let report = system.install_another("6.12.2-1-MANJARO").unwrap();
    assert!(report.warnings().is_empty(), "{report:?}");
    assert!(!system.modules(RUNNING, "").exists());
    assert!(!system.record(RUNNING).exists());
    assert!(system.modules("6.12.2-1-MANJARO", "kernel/usb.ko.zst").is_file());
}

/// The user can answer a refusal with an undo, which takes the files back.
#[test]
fn a_refused_transaction_deletes_no_kept_module() {
    let system = UpdatedKernel::new();
    std::fs::create_dir_all(system.root.path().join("usr/bin")).unwrap();
    std::fs::write(system.root.path().join("usr/bin/foo"), b"the user's").unwrap();
    let refused = system.install_another("6.12.2-1-MANJARO");
    assert!(matches!(refused, Err(Error::FileConflicts { .. })), "{refused:?}");
    assert!(system.modules(RUNNING, "kernel/usb.ko.zst").is_file());
    assert!(system.record(RUNNING).is_file());
}

#[test]
fn the_cleanup_leaves_a_file_it_did_not_record() {
    let system = UpdatedKernel::new();
    let own = system.modules(RUNNING, "kernel/own.ko");
    std::fs::write(&own, b"the user's").unwrap();
    system.install_another("6.12.2-1-MANJARO").unwrap();
    assert!(own.is_file());
    assert!(!system.modules(RUNNING, "kernel/usb.ko.zst").exists());
}

/// The path of a module goes through a link the user made: nothing behind the link is deleted.
#[test]
fn the_cleanup_follows_no_link() {
    let system = UpdatedKernel::new();
    let elsewhere = tempfile::tempdir().unwrap();
    let (kernel, moved) = (system.modules(RUNNING, "kernel"), elsewhere.path().join("kernel"));
    std::fs::create_dir(&moved).unwrap();
    std::fs::write(moved.join("usb.ko.zst"), b"the user's").unwrap();
    std::fs::remove_dir_all(&kernel).unwrap();
    std::os::unix::fs::symlink(&moved, &kernel).unwrap();

    let report = system.install_another("6.12.2-1-MANJARO").unwrap();
    assert_eq!(report.modules_problems.len(), 1, "{report:?}");
    assert!(moved.join("usb.ko.zst").is_file());
    assert!(system.record(RUNNING).is_file());
}

/// With a file list that cannot be read, who owns a file is not known.
#[test]
fn the_cleanup_deletes_nothing_when_the_owners_are_not_known() {
    use crate::kept_modules::Problem;

    let system = UpdatedKernel::new();
    std::fs::write(system.db.path().join("local/linux-6.12.2-1/files"), b"\xff").unwrap();
    let (root, db) = (system.root.path(), system.db.path());
    let problems = crate::kept_modules::clean(root, db, "6.12.2-1-MANJARO");
    assert!(matches!(problems.as_slice(), [Problem::NotCleaned { .. }]), "{problems:?}");
    assert!(system.modules(RUNNING, "kernel/usb.ko.zst").is_file());
    assert!(system.record(RUNNING).is_file());
}

/// What an interrupted write of a record left lists nothing, and goes.
#[test]
fn the_cleanup_deletes_a_record_that_was_cut_short() {
    let system = UpdatedKernel::new();
    let cut = system.record("6.12.9-1-MANJARO.new");
    std::fs::write(&cut, b"usr/lib/modules/6.12.9-1-MANJ").unwrap();
    let report = system.install_another(RUNNING).unwrap();
    assert!(report.warnings().is_empty(), "{report:?}");
    assert!(!cut.exists());
}

/// The advice to restart covers every program, so nothing is said twice.
#[test]
fn the_other_programs_are_mentioned_only_without_an_advice_to_restart() {
    let note = |others: bool, packages: &[&str]| {
        let mut report = Report::default();
        report.stale.others = others;
        report.restart_advised = packages.iter().map(|name| (*name).to_owned()).collect();
        report.stale_note().is_some()
    };

    assert!(note(true, &[]));
    assert!(!note(true, &["linux"]));
    assert!(!note(false, &[]));
}

/// A service that maps the file an update replaced is found, and only on the running system. No
/// systemd describes the services of this root, so the service is counted and not offered.
#[test]
fn the_report_counts_a_service_that_systemd_does_not_describe() {
    let (cache, db, root) = (tempfile::tempdir().unwrap(), dbpath(), tempfile::tempdir().unwrap());
    let below = |path: &str| root.path().join(path);
    std::fs::create_dir_all(below("proc/4000101")).unwrap();
    std::fs::create_dir_all(below("etc/systemd/system")).unwrap();
    std::fs::write(below("etc/systemd/system/sshd.service"), "[Service]\n").unwrap();
    std::fs::write(below("proc/4000101/cgroup"), "0::/system.slice/sshd.service\n").unwrap();
    let maps = "7f00-7f01 r-xp 00001000 00:1b 4242   /usr/lib/libssl.so.3 (deleted)\n";
    std::fs::write(below("proc/4000101/maps"), maps).unwrap();
    std::os::unix::fs::symlink(root.path(), below("proc/4000101/root")).unwrap();
    let update = |version: &str, running: Option<&str>| {
        let library = [("usr/lib/libssl.so.3", tar::EntryType::Regular)];
        let steps = vec![install_step(write_raw_package(cache.path(), "ssl", version, &library))];
        let report = match running {
            Some(running) => run_steps_on(running, cache.path(), db.path(), root.path(), steps),
            None => run_steps(cache.path(), db.path(), root.path(), steps),
        };
        let stale = report.unwrap().stale;
        assert!(stale.services.is_empty(), "{stale:?}");
        stale.others
    };

    assert!(!update("1-1", Some(RUNNING)), "nothing was replaced");
    assert!(update("2-1", Some(RUNNING)));
    assert!(!update("3-1", None), "nothing runs in another root");
}
