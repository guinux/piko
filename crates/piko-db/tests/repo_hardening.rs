//! Security properties of the repository database reader, exercised through the public API.
//!
//! Mirrors `tests/hardening.rs`, extended for two properties specific to a repository archive.
//! One is bounded decompression, which piko does itself because its decoder has no size cap
//! of its own. The other is the `.db`/`.files` version-skew defence documented on
//! [`piko_db::Error::FilesVersionSkew`].

#![expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a failing assertion in a test should abort it loudly"
)]

use std::{path::Path, time::Duration};

use piko_db::{
    DescFieldError, EntryNameError, Error, Limit, Limits,
    fixture::{MINIMAL_REPO_DESC_V2, MINIMAL_REPO_FILES, RepoFixture},
    repo::{RepoDatabase, RepoDiagnostic, RepoName, RepoOpenOptions, freshness},
};

/// Runs `body` on another thread, failing if it does not finish within `timeout`.
fn with_timeout(timeout: Duration, body: impl FnOnce() + Send + 'static) {
    let (sender, receiver) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        body();
        let _ = sender.send(());
    });

    match receiver.recv_timeout(timeout) {
        Ok(()) => handle.join().unwrap(),
        Err(_) => panic!("operation did not finish within {timeout:?} — it is blocking"),
    }
}

/// [`MINIMAL_REPO_DESC_V2`] with its `%NAME%` and `%VERSION%` rewritten.
fn desc_for(name: &str, version: &str) -> String {
    MINIMAL_REPO_DESC_V2
        .replacen("%NAME%\nfoo", &format!("%NAME%\n{name}"), 1)
        .replacen("%VERSION%\n1.0.0-1", &format!("%VERSION%\n{version}"), 1)
        .replacen("%BASE%\nfoo", &format!("%BASE%\n{name}"), 1)
}

fn entry(name: &str, version: &str) -> String {
    format!("{name}-{version}")
}

/// The package-count bound exists to stop an allocation, so it must fire *during* the walk.
/// Checking the assembled list's length after the walk would decompress and parse every `desc`
/// in an oversized archive first. That is the exact cost the bound exists to prevent.
///
/// This is proven the same way as `walk_matching`'s early stop. It uses a total inflated limit
/// the whole archive genuinely cannot satisfy, which an aborted walk never reaches.
#[test]
fn an_archive_with_too_many_packages_aborts_before_parsing_all_of_them() {
    let fixture = RepoFixture::new();

    // Ten packages, each `desc` padded so that reading all of them must exceed
    // `repo_inflated_bytes`. Reading only the first few need not.
    let descs: Vec<(String, String)> = (0..10)
        .map(|index| {
            let name = format!("pkg{index}");
            let padded = format!("{}{}", desc_for(&name, "1.0.0-1"), "\n".repeat(4096));
            (format!("{}/desc", entry(&name, "1.0.0-1")), padded)
        })
        .collect();
    let members: Vec<(&str, &[u8])> =
        descs.iter().map(|(path, body)| (path.as_str(), body.as_bytes())).collect();
    let path = fixture.write_gzip_archive("core.db", &members);

    let options = RepoOpenOptions::new().limits(Limits {
        repo_max_packages: 2,
        repo_inflated_bytes: 16 * 1024,
        ..Limits::default()
    });
    let err = RepoDatabase::open_with(&path, options).unwrap_err();

    assert!(
        matches!(&err, Error::TooManyEntries { max: 2, .. }),
        "the package bound must fire before the inflated-size bound the full walk would \
         have tripped, proving the walk stopped early; got {err:?}"
    );
}

/// A flood of unusable members must not allocate a diagnostic per member without bound. It
/// must also not stop the archive's readable packages from being read.
#[test]
fn a_flood_of_unusable_members_is_bounded_without_failing_the_open() {
    let fixture = RepoFixture::new();

    let good_desc = desc_for("foo", "1.0.0-1");
    let good_path = format!("{}/desc", entry("foo", "1.0.0-1"));
    let junk: Vec<(String, &[u8])> = (0..200)
        .map(|index| (format!("not-a-valid-entry-{index}/desc"), b"x".as_slice()))
        .collect();

    let mut members: Vec<(&str, &[u8])> = vec![(good_path.as_str(), good_desc.as_bytes())];
    members.extend(junk.iter().map(|(path, body)| (path.as_str(), *body)));
    let path = fixture.write_gzip_archive("core.db", &members);

    let options =
        RepoOpenOptions::new().limits(Limits { max_diagnostics: 10, ..Limits::default() });
    let db = RepoDatabase::open_with(&path, options).unwrap();

    assert_eq!(db.len(), 1, "the one readable package must still be readable");
    assert_eq!(db.diagnostics().len(), 10, "diagnostics must be bounded");
    assert_eq!(db.diagnostics_dropped(), 190, "the overflow must be counted, not hidden");
}

#[test]
fn a_decompression_bomb_is_caught_as_limit_exceeded_not_a_parse_error() {
    let fixture = RepoFixture::new();
    let huge_desc = format!("{}{}", desc_for("foo", "1.0.0-1"), "x".repeat(10_000));
    let path = fixture.write_gzip_archive(
        "core.db",
        &[(&format!("{}/desc", entry("foo", "1.0.0-1")), huge_desc.as_bytes())],
    );

    let options =
        RepoOpenOptions::new().limits(Limits { repo_inflated_bytes: 1024, ..Limits::default() });
    let err = RepoDatabase::open_with(&path, options).unwrap_err();

    assert!(
        matches!(&err, Error::LimitExceeded { limit: Limit::RepoInflated, .. }),
        "a bomb must be reported as a limit violation, not a truncated-archive parse error; got {err:?}"
    );
}

/// The bound fires during the walk, so that it stops the parse of an oversized archive.
#[test]
fn an_archive_with_too_many_packages_is_refused() {
    let fixture = RepoFixture::new();
    let members: Vec<(String, Vec<u8>)> = (0..8)
        .map(|i| {
            (
                format!("{}/desc", entry(&format!("pkg{i}"), "1.0.0-1")),
                desc_for(&format!("pkg{i}"), "1.0.0-1").into_bytes(),
            )
        })
        .collect();
    let borrowed: Vec<(&str, &[u8])> =
        members.iter().map(|(p, c)| (p.as_str(), c.as_slice())).collect();
    let path = fixture.write_gzip_archive("core.db", &borrowed);

    let options =
        RepoOpenOptions::new().limits(Limits { repo_max_packages: 4, ..Limits::default() });
    let err = RepoDatabase::open_with(&path, options).unwrap_err();

    assert!(matches!(err, Error::TooManyEntries { max: 4, .. }), "got {err:?}");
}

#[test]
fn an_oversized_member_is_refused() {
    let fixture = RepoFixture::new();
    let huge_desc = format!("{}{}", desc_for("foo", "1.0.0-1"), "x".repeat(1024));
    let path = fixture.write_gzip_archive(
        "core.db",
        &[(&format!("{}/desc", entry("foo", "1.0.0-1")), huge_desc.as_bytes())],
    );

    let options = RepoOpenOptions::new().limits(Limits { desc_bytes: 16, ..Limits::default() });
    let err = RepoDatabase::open_with(&path, options).unwrap_err();
    assert!(matches!(&err, Error::LimitExceeded { limit: Limit::Desc, .. }), "got {err:?}");

    let path = fixture.write_gzip_archive(
        "core.files",
        &[(&format!("{}/files", entry("foo", "1.0.0-1")), MINIMAL_REPO_FILES.as_bytes())],
    );
    let options =
        RepoOpenOptions::new().limits(Limits { repo_entry_bytes: 16, ..Limits::default() });
    let err = RepoDatabase::open_with(&path, options).unwrap_err();
    assert!(matches!(&err, Error::LimitExceeded { limit: Limit::RepoEntry, .. }), "got {err:?}");
}

/// A `desc` has the bound of an installed one, with the default limits: a repository member of
/// 2 MiB, which unknown sections fill, builds many times its size.
#[test]
fn a_desc_member_has_the_bound_of_an_installed_one() {
    let fixture = RepoFixture::new();
    let unknown = "%X%\n\n".repeat(400_000);
    let path = fixture.write_gzip_archive(
        "core.db",
        &[(
            &format!("{}/desc", entry("foo", "1.0.0-1")),
            format!("{}{unknown}", desc_for("foo", "1.0.0-1")).as_bytes(),
        )],
    );
    let err = RepoDatabase::open(&path).unwrap_err();
    assert!(matches!(&err, Error::LimitExceeded { limit: Limit::Desc, .. }), "got {err:?}");
}

/// An open database keeps the text of every `desc`, so their total has a bound of its own.
#[test]
fn the_total_of_the_desc_members_is_bounded() {
    let fixture = RepoFixture::new();
    let members = descs_with(4, "");
    let total: usize = members.iter().map(|(_, body)| body.len()).sum();
    let path = fixture.write_gzip_archive("core.db", &borrow(&members));
    let open = |max: usize| {
        let limits = Limits { repo_descs_bytes: max as u64, ..Limits::default() };
        RepoDatabase::open_with(&path, RepoOpenOptions::new().limits(limits))
    };

    assert_eq!(open(total).unwrap().len(), 4, "exactly at the bound must open");
    let err = open(total - 1).unwrap_err();
    assert!(matches!(&err, Error::LimitExceeded { limit: Limit::RepoDescs, .. }), "got {err:?}");
}

/// A member costs memory whether it parses or not: a rejected `desc` leaves its name in the
/// duplicate check, and an empty `files` an entry in the index. So every one is counted, by the
/// open and by the read of a `.files` on demand.
#[test]
fn a_member_that_yields_no_package_is_counted_too() {
    let fixture = RepoFixture::new();
    let options =
        || RepoOpenOptions::new().limits(Limits { repo_max_packages: 4, ..Limits::default() });
    let too_many = |member: &str, body: &str| -> Vec<(String, Vec<u8>)> {
        (0..5)
            .map(|index| {
                let base = entry(&format!("pkg{index}"), "1-1");
                (format!("{base}/{member}"), body.as_bytes().to_vec())
            })
            .collect()
    };

    for (member, body) in [("desc", "not a desc"), ("files", "")] {
        let path = fixture.write_gzip_archive("each.db", &borrow(&too_many(member, body)));
        let err = RepoDatabase::open_with(&path, options()).unwrap_err();
        assert!(matches!(&err, Error::TooManyEntries { max: 4, .. }), "{member}: {err:?}");
    }

    let db = descs_with(1, "");
    fixture.write_gzip_archive("core.db", &borrow(&db));
    fixture.write_gzip_archive("core.files", &borrow(&too_many("files", "")));
    let repo = RepoName::parse("core").unwrap();
    let db = RepoDatabase::open_repo_with(fixture.path(), &repo, options()).unwrap();
    let err = db.iter().next().unwrap().file_list().unwrap_err();
    assert!(matches!(&*err, Error::TooManyEntries { max: 4, .. }), "{err:?}");
}

/// No directory can have a name of more than 255 bytes. Such a member is reported, and the report
/// does not keep a name of any length: an archive can hold thousands.
#[test]
fn a_member_with_a_name_no_directory_can_have_is_reported_in_short() {
    let fixture = RepoFixture::new();
    let long = "a".repeat(60_000);
    let path = fixture.write_gzip_archive(
        "core.db",
        &[
            (&format!("{long}-1-1/desc"), desc_for(&long, "1-1").as_bytes()),
            (&format!("{long}/other"), b""),
            (&format!("{}/desc", entry("foo", "1-1")), desc_for("foo", "1-1").as_bytes()),
        ],
    );
    let db = RepoDatabase::open(&path).unwrap();

    assert_eq!(db.len(), 1);
    match db.diagnostics() {
        [
            RepoDiagnostic::InvalidEntryName { path, source: EntryNameError::TooLong },
            RepoDiagnostic::UnexpectedShape { path: other },
        ] => assert!(path.len() < 300 && other.len() < 300, "{} {}", path.len(), other.len()),
        other => panic!("got {other:?}"),
    }
}

/// A member that is not UTF-8 is one bad package. The others open, and keep their file lists.
#[test]
fn a_member_that_is_not_utf8_costs_only_its_package() {
    let fixture = RepoFixture::new();
    let not_utf8 = |text: &str| [text.as_bytes(), b"\xff\xfe\n"].concat();
    let desc = |name: &str| (format!("{}/desc", entry(name, "1-1")), desc_for(name, "1-1"));
    let files = |name: &str| format!("{}/files", entry(name, "1-1"));
    let (bad_desc, _) = desc("bad-desc");
    let bad_desc = (bad_desc, not_utf8("%NAME%\n"));
    let descs = ["bad-files", "good"].map(|name| {
        let (path, text) = desc(name);
        (path, text.into_bytes())
    });
    let lists = [
        (files("bad-files"), not_utf8("%FILES%\n")),
        (files("good"), MINIMAL_REPO_FILES.as_bytes().to_vec()),
    ];
    let small = [&[bad_desc], &descs[..]].concat();
    let whole = [&small[..], &lists[..]].concat();
    fixture.write_gzip_archive("repo.db", &borrow(&small));
    fixture.write_gzip_archive("repo.files", &borrow(&whole));
    fixture.write_gzip_archive("alone.files", &borrow(&whole));

    for repo in ["repo", "alone"] {
        let repo = RepoName::parse(repo).unwrap();
        let db =
            RepoDatabase::open_repo_with(fixture.path(), &repo, RepoOpenOptions::new()).unwrap();
        assert_eq!(db.len(), 2, "{repo}");
        assert!(
            matches!(db.diagnostics().first(), Some(RepoDiagnostic::InvalidDesc { entry, source: DescFieldError::NotUtf8(_) })
                if entry == "bad-desc-1-1"),
            "{:?}",
            db.diagnostics()
        );

        let (bad, good) = (db.get_str("bad-files").unwrap(), db.get_str("good").unwrap());
        let check = |error: &Error| {
            assert!(
                matches!(error, Error::RepoFilesUnparsable { name, source }
                    if name.as_ref() == "bad-files" && source.to_string().contains("UTF-8")),
                "got {error:?}"
            );
        };
        let mut targeted = db.file_lists([bad, good]);
        assert!(targeted.pop().unwrap().1.is_ok());
        check(&targeted.pop().unwrap().1.unwrap_err());
        check(&bad.file_list().unwrap_err());
        assert!(good.file_list().is_ok());
    }
}

/// A GNU long name is read whole before the member it names, so the member bound does not
/// cover it. It has a bound of its own, tested on the size its header declares.
#[test]
fn an_oversized_extension_header_is_refused() {
    use std::io::Write as _;

    let mut builder = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::GNULongName);
    header.set_path("././@LongLink").unwrap();
    header.set_size(1 << 20);
    header.set_cksum();
    builder.append(&header, vec![b'a'; 1 << 20].as_slice()).unwrap();
    let desc = desc_for("foo", "1.0.0-1");
    let mut header = tar::Header::new_gnu();
    header.set_size(desc.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    let member = format!("{}/desc", entry("foo", "1.0.0-1"));
    builder.append_data(&mut header, member, desc.as_bytes()).unwrap();
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(&builder.into_inner().unwrap()).unwrap();
    let fixture = RepoFixture::new();
    let path = fixture.write_archive("core.db", &encoder.finish().unwrap());

    let err = RepoDatabase::open(&path).unwrap_err();

    assert!(
        matches!(&err, Error::LimitExceeded { limit: Limit::RepoExtension, .. }),
        "got {err:?}"
    );
}

#[test]
fn a_fifo_named_like_an_archive_does_not_block() {
    let fixture = RepoFixture::new();
    let path = fixture.path().join("core.db");

    let made = std::process::Command::new("mkfifo").arg(&path).status().is_ok_and(|s| s.success());
    if !made {
        eprintln!("skipping: mkfifo is unavailable");
        return;
    }

    with_timeout(Duration::from_secs(10), move || {
        let err = RepoDatabase::open(&path).unwrap_err();
        assert!(
            matches!(&err, Error::NotARegularFile { .. } | Error::Io { .. }),
            "a FIFO must be refused, not blocked on; got {err:?}"
        );
    });
}

#[test]
fn a_db_only_database_has_no_file_lists() {
    let fixture = RepoFixture::new();
    let path = fixture.write_gzip_archive(
        "core.db",
        &[(&format!("{}/desc", entry("foo", "1.0.0-1")), desc_for("foo", "1.0.0-1").as_bytes())],
    );

    let db = RepoDatabase::open(&path).unwrap();
    assert_eq!(db.variant(), piko_db::repo::Variant::Default);

    let package = db.get_str("foo").unwrap();
    let err = package.file_list().unwrap_err();
    assert!(matches!(&*err, Error::FilesUnavailable { .. }), "got {err:?}");
}

/// An xz database opens like a gzip one, whatever its name says.
#[test]
fn an_xz_archive_opens() {
    let fixture = RepoFixture::new();
    let bytes = piko_db::fixture::xz_tar(&[(
        &format!("{}/desc", entry("foo", "1.0.0-1")),
        desc_for("foo", "1.0.0-1").as_bytes(),
    )]);
    let path = fixture.write_archive("core.db", &bytes);

    let db = RepoDatabase::open(&path).unwrap();
    assert_eq!(db.len(), 1);
    assert!(db.get_str("foo").is_some());
}

#[test]
fn a_with_files_archive_populates_everything_in_one_pass() {
    let fixture = RepoFixture::new();
    let path = fixture.write_gzip_archive(
        "core.files",
        &[
            (&format!("{}/desc", entry("foo", "1.0.0-1")), desc_for("foo", "1.0.0-1").as_bytes()),
            (&format!("{}/files", entry("foo", "1.0.0-1")), MINIMAL_REPO_FILES.as_bytes()),
        ],
    );

    let db = RepoDatabase::open(&path).unwrap();
    assert_eq!(db.variant(), piko_db::repo::Variant::DefaultWithFiles);

    let package = db.get_str("foo").unwrap();
    let files: Vec<_> = package.file_list().unwrap().collect();
    assert_eq!(files, [Path::new("usr/"), Path::new("usr/bin/"), Path::new("usr/bin/foo")]);
}

/// `RepoDatabase::file_lists`'s targeted walk (`archive::walk_matching`) re-implements the
/// same per-member and total-inflated-size checks as the ordinary eager walk. It runs over a
/// `.files` archive that a `file_lists` caller never explicitly opens, and must be bounded
/// the same way.
#[test]
fn a_targeted_file_lookup_is_also_bounded_by_the_inflated_limit() {
    let fixture = RepoFixture::new();
    fixture.write_gzip_archive(
        "repo.db",
        &[(&format!("{}/desc", entry("foo", "1.0.0-1")), desc_for("foo", "1.0.0-1").as_bytes())],
    );
    let huge_files = format!("{MINIMAL_REPO_FILES}{}", "x".repeat(10_000));
    fixture.write_gzip_archive(
        "repo.files",
        &[(&format!("{}/files", entry("foo", "1.0.0-1")), huge_files.as_bytes())],
    );

    // Comfortably fits `repo.db` (one tiny `desc`, plus tar overhead) but not `repo.files`
    // (its `files` member alone is over 10 000 bytes). The same limit is evaluated fresh for
    // each archive independently, since opening and the later targeted walk each drive their
    // own `BoundedReader`.
    let repo = RepoName::parse("repo").unwrap();
    let options =
        RepoOpenOptions::new().limits(Limits { repo_inflated_bytes: 8192, ..Limits::default() });
    let db = RepoDatabase::open_repo_with(fixture.path(), &repo, options).unwrap();

    let foo = db.get_str("foo").unwrap();
    let mut results = db.file_lists([foo]);

    assert_eq!(results.len(), 1);
    let (_, result) = results.pop().unwrap();
    let err = result.unwrap_err();
    assert!(
        matches!(&*err, Error::LimitExceeded { limit: Limit::RepoInflated, .. }),
        "got {err:?}"
    );
}

/// Every `RepoPackage` a `RepoDatabase` produces shares one `Arc<FilesSource>`. A package from
/// a *different* database must never be resolved against it. Doing so would silently serve one
/// repository's file list under another's name. That is exactly what keying `FilesArena` by
/// name and version exists to prevent, one layer down.
#[test]
fn file_lists_rejects_a_package_that_did_not_come_from_this_database() {
    let fixture = RepoFixture::new();
    let core_path = fixture.write_gzip_archive(
        "core.files",
        &[
            (&format!("{}/desc", entry("foo", "1.0.0-1")), desc_for("foo", "1.0.0-1").as_bytes()),
            (&format!("{}/files", entry("foo", "1.0.0-1")), MINIMAL_REPO_FILES.as_bytes()),
        ],
    );
    let extra_path = fixture.write_gzip_archive(
        "extra.files",
        &[
            (&format!("{}/desc", entry("foo", "1.0.0-1")), desc_for("foo", "1.0.0-1").as_bytes()),
            (&format!("{}/files", entry("foo", "1.0.0-1")), MINIMAL_REPO_FILES.as_bytes()),
        ],
    );

    let core = RepoDatabase::open(&core_path).unwrap();
    let extra = RepoDatabase::open(&extra_path).unwrap();

    let foo_from_extra = extra.get_str("foo").unwrap();
    let mut results = core.file_lists([foo_from_extra]);

    assert_eq!(results.len(), 1);
    let (_, result) = results.pop().unwrap();
    let err = result.unwrap_err();
    assert!(matches!(&*err, Error::ForeignPackage { .. }), "got {err:?}");
}

/// pacman refreshes `.db` and `.files` independently, so they routinely disagree about which build
/// is current. The paths of the wrong build must never be served silently.
mod files_version_skew {
    use super::{RepoDatabase, RepoFixture, RepoName, RepoOpenOptions, desc_for, entry};
    use piko_db::{Error, fixture::MINIMAL_REPO_FILES};

    fn build_skewed_repo(fixture: &RepoFixture) -> RepoDatabase {
        fixture.write_gzip_archive(
            "repo.db",
            &[
                // Present in .db at 2-1, but .files only has 1-1 — the drift case.
                (&format!("{}/desc", entry("foo", "2-1")), desc_for("foo", "2-1").as_bytes()),
                // Present in .db only; .files has no entry for it at all.
                (&format!("{}/desc", entry("bar", "1-1")), desc_for("bar", "1-1").as_bytes()),
            ],
        );
        fixture.write_gzip_archive(
            "repo.files",
            &[
                (&format!("{}/desc", entry("foo", "1-1")), desc_for("foo", "1-1").as_bytes()),
                (&format!("{}/files", entry("foo", "1-1")), MINIMAL_REPO_FILES.as_bytes()),
            ],
        );

        let repo = RepoName::parse("repo").unwrap();
        RepoDatabase::open_repo_with(fixture.path(), &repo, RepoOpenOptions::new()).unwrap()
    }

    #[test]
    fn a_version_mismatch_is_a_skew_error_never_a_silent_substitution() {
        let fixture = RepoFixture::new();
        let db = build_skewed_repo(&fixture);

        assert_eq!(db.variant(), piko_db::repo::Variant::Default, "must prefer .db");

        let foo = db.get_str("foo").unwrap();
        assert_eq!(
            foo.version().to_string(),
            "2-1",
            "the .db version is authoritative for the package itself"
        );

        let err = foo.file_list().unwrap_err();
        match &*err {
            Error::FilesVersionSkew { db_version, files_version, .. } => {
                assert_eq!(db_version.to_string(), "2-1");
                assert_eq!(files_version.to_string(), "1-1");
            }
            other => panic!("expected FilesVersionSkew, got {other:?}"),
        }
    }

    /// A `files` member that does not parse is named with its cause, and costs no other package its
    /// list: from a `.files` read on demand, from a targeted walk, and from a `.files` opened alone.
    #[test]
    fn a_malformed_file_list_is_reported_with_its_cause() {
        let fixture = RepoFixture::new();
        let desc = |name: &str| (format!("{}/desc", entry(name, "1-1")), desc_for(name, "1-1"));
        let files = |name: &str, text: &str| (format!("{}/files", entry(name, "1-1")), text.into());
        let write = |archive: &str, members: &[(String, String)]| {
            let members: Vec<(&str, &[u8])> =
                members.iter().map(|(path, text)| (path.as_str(), text.as_bytes())).collect();
            fixture.write_gzip_archive(archive, &members);
        };
        let list = [
            desc("bad"),
            files("bad", "%FILES%\n/absolute\n\n"),
            desc("good"),
            files("good", MINIMAL_REPO_FILES),
        ];
        write("repo.db", &[desc("bad"), desc("good")]);
        write("repo.files", &list);
        write("alone.files", &list);

        let check = |error: &Error| {
            assert!(
                matches!(error, Error::RepoFilesUnparsable { name, source }
                    if name.as_ref() == "bad" && source.to_string().contains("/absolute")),
                "got {error:?}"
            );
        };
        for repo in ["repo", "alone"] {
            let repo = RepoName::parse(repo).unwrap();
            let db = RepoDatabase::open_repo_with(fixture.path(), &repo, RepoOpenOptions::new())
                .unwrap();
            let (bad, good) = (db.get_str("bad").unwrap(), db.get_str("good").unwrap());

            let mut targeted = db.file_lists([bad, good]);
            assert!(targeted.pop().unwrap().1.is_ok());
            check(&targeted.pop().unwrap().1.unwrap_err());

            check(&bad.file_list().unwrap_err());
            assert!(good.file_list().is_ok());
        }
    }

    #[test]
    fn a_package_absent_from_files_is_missing_not_empty() {
        let fixture = RepoFixture::new();
        let db = build_skewed_repo(&fixture);

        let bar = db.get_str("bar").unwrap();
        let err = bar.file_list().unwrap_err();
        assert!(matches!(&*err, Error::FilesMissingForPackage { .. }), "got {err:?}");
    }

    /// The expensive part — decompressing `.files` — is shared and cached (see
    /// `FilesSource::arena`, backed by `Lazy`). The skew check itself is a cheap lookup
    /// against that cached arena. It is deliberately recomputed on each call rather than
    /// memoized. So this test checks that the reported content stays consistent, not that the
    /// same `Arc` is handed back.
    #[test]
    fn the_skew_error_is_consistent_across_repeated_calls() {
        let fixture = RepoFixture::new();
        let db = build_skewed_repo(&fixture);
        let foo = db.get_str("foo").unwrap();

        let first = foo.file_list().unwrap_err().to_string();
        let second = foo.file_list().unwrap_err().to_string();
        assert_eq!(first, second);
        assert!(first.contains("2-1") && first.contains("1-1"), "{first}");
    }
}

/// Dating an archive inflates all of it, so it needs the same inflated bound as an open.
#[test]
fn dating_a_decompression_bomb_is_caught_as_limit_exceeded() {
    let fixture = RepoFixture::new();
    let huge = "x".repeat(10_000);
    let path = fixture.write_gzip_archive_at(
        "core.db",
        &[(&format!("{}/desc", entry("foo", "1.0.0-1")), huge.as_bytes())],
        1_000,
    );

    let limits = Limits { repo_inflated_bytes: 1024, ..Limits::default() };
    let err = freshness::newest_member_time(&path, &limits).unwrap_err();
    assert!(matches!(&err, Error::LimitExceeded { limit: Limit::RepoInflated, .. }), "got {err:?}");
}

/// The compressed-size bound fires before any decompression starts.
#[test]
fn dating_an_oversized_archive_is_refused_before_decompression() {
    let fixture = RepoFixture::new();
    let path = fixture.write_gzip_archive_at("core.db", &[("foo-1.0.0-1/desc", b"x")], 1_000);

    let limits = Limits { repo_compressed_bytes: 4, ..Limits::default() };
    let err = freshness::newest_member_time(&path, &limits).unwrap_err();
    assert!(
        matches!(&err, Error::LimitExceeded { limit: Limit::RepoCompressed, .. }),
        "got {err:?}"
    );
}

#[test]
fn dating_a_fifo_does_not_block() {
    let fixture = RepoFixture::new();
    let path = fixture.path().join("core.db");

    let made = std::process::Command::new("mkfifo").arg(&path).status().is_ok_and(|s| s.success());
    if !made {
        eprintln!("skipping: mkfifo is unavailable");
        return;
    }

    with_timeout(Duration::from_secs(10), move || {
        let err = freshness::newest_member_time(&path, &Limits::default()).unwrap_err();
        assert!(
            matches!(&err, Error::NotARegularFile { .. } | Error::Io { .. }),
            "a FIFO must be refused, not blocked on; got {err:?}"
        );
    });
}

/// A symlink to a FIFO is followed, as an archive's final symlink is, and then refused by the
/// same regular-file check.
#[test]
fn dating_a_symlink_to_a_fifo_does_not_block() {
    let fixture = RepoFixture::new();
    let fifo = fixture.path().join("fifo");
    let made = std::process::Command::new("mkfifo").arg(&fifo).status().is_ok_and(|s| s.success());
    if !made {
        eprintln!("skipping: mkfifo is unavailable");
        return;
    }
    let path = fixture.path().join("core.db");
    std::os::unix::fs::symlink(&fifo, &path).unwrap();

    with_timeout(Duration::from_secs(10), move || {
        let err = freshness::newest_member_time(&path, &Limits::default()).unwrap_err();
        assert!(
            matches!(&err, Error::NotARegularFile { .. } | Error::Io { .. }),
            "a FIFO must be refused, not blocked on; got {err:?}"
        );
    });
}

/// `desc` members for `count` packages, each with `relations` appended, as archive members.
fn descs_with(count: usize, relations: &str) -> Vec<(String, Vec<u8>)> {
    (0..count)
        .map(|index| {
            let name = format!("pkg{index}");
            let body = format!("{}{relations}", desc_for(&name, "1.0.0-1"));
            (format!("{}/desc", entry(&name, "1.0.0-1")), body.into_bytes())
        })
        .collect()
}

fn borrow(members: &[(String, Vec<u8>)]) -> Vec<(&str, &[u8])> {
    members.iter().map(|(path, body)| (path.as_str(), body.as_slice())).collect()
}

fn relation_limit(max: usize) -> RepoOpenOptions {
    RepoOpenOptions::new().limits(Limits { repo_max_relations: max, ..Limits::default() })
}

/// The entries are counted because the byte bounds do not limit what a parse builds from them.
///
/// The fourth entry here does not parse. Counted after the parse, it would drop the package as
/// `InvalidDesc` and the open would succeed. Counted before, the open fails on the bound.
#[test]
fn a_relation_entry_is_counted_before_it_is_parsed() {
    let fixture = RepoFixture::new();
    let members = descs_with(1, "%PROVIDES%\na\nb\nc\nd>=\n\n");
    let path = fixture.write_gzip_archive("core.db", &borrow(&members));

    let err = RepoDatabase::open_with(&path, relation_limit(3)).unwrap_err();
    assert!(matches!(&err, Error::TooManyRelations { max: 3, .. }), "got {err:?}");
}

/// The bound is on the sum over the archive. A bound per package would let an archive spread
/// the same flood over `repo_max_packages` packages.
#[test]
fn the_relation_bound_covers_the_whole_archive_not_one_package() {
    let fixture = RepoFixture::new();
    let members = descs_with(4, "%CONFLICTS%\na\n\n%GROUPS%\ng\n\n");
    let path = fixture.write_gzip_archive("core.db", &borrow(&members));

    let err = RepoDatabase::open_with(&path, relation_limit(7)).unwrap_err();
    assert!(matches!(&err, Error::TooManyRelations { max: 7, .. }), "got {err:?}");

    let db = RepoDatabase::open_with(&path, relation_limit(8)).unwrap();
    assert_eq!(db.len(), 4, "an archive at exactly the bound must open");
}

/// `%DEPENDS%` is parsed on demand, by the planner, long after the open. It is counted at the
/// open anyway, or a flood of dependencies would pass it and be built with no bound at all.
#[test]
fn deferred_dependencies_are_counted_at_open() {
    let fixture = RepoFixture::new();
    let members = descs_with(1, "%DEPENDS%\na\nb\nc\nd\n\n");
    let path = fixture.write_gzip_archive("core.db", &borrow(&members));

    let err = RepoDatabase::open_with(&path, relation_limit(3)).unwrap_err();
    assert!(matches!(&err, Error::TooManyRelations { max: 3, .. }), "got {err:?}");
}

/// `alpm-repo-db` parses a `files` member into one `PathBuf` per line. The lines are counted
/// before that parse, with the default limit, whichever way the member is reached: by opening
/// the `.files` archive, or through the lazy load a `.db` defers to its sibling.
#[test]
fn a_files_member_with_too_many_lines_is_refused_before_it_is_parsed() {
    let max = Limits::default().repo_entry_paths;
    let fixture = RepoFixture::new();
    // The `%FILES%` header is one line, so `max` paths make `max + 1` lines.
    let files = format!("%FILES%\n{}", "a\n".repeat(max));
    let desc = desc_for("foo", "1.0.0-1");
    let desc_path = format!("{}/desc", entry("foo", "1.0.0-1"));
    let files_path = format!("{}/files", entry("foo", "1.0.0-1"));
    let files_archive = fixture.write_gzip_archive(
        "core.files",
        &[(&desc_path, desc.as_bytes()), (&files_path, files.as_bytes())],
    );
    let db_archive = fixture.write_gzip_archive("core.db", &[(&desc_path, desc.as_bytes())]);

    let err = RepoDatabase::open(&files_archive).unwrap_err();
    assert!(
        matches!(&err, Error::TooManyEntryPaths { max: m, entry, .. } if *m == max && entry == "foo-1.0.0-1"),
        "got {err:?}"
    );

    let db = RepoDatabase::open(&db_archive).unwrap();
    let err = db.get_str("foo").unwrap().file_list().unwrap_err();
    assert!(matches!(&*err, Error::TooManyEntryPaths { .. }), "got {err:?}");
}

/// The files arena stores 8 bytes of offsets per path, which the byte bound does not count.
/// So the paths have a bound of their own, on the sum over the archive.
#[test]
fn file_list_paths_are_bounded_across_the_archive() {
    let fixture = RepoFixture::new();
    let mut members: Vec<(String, Vec<u8>)> = Vec::new();
    for index in 0..3 {
        let name = format!("pkg{index}");
        let base = entry(&name, "1.0.0-1");
        members.push((format!("{base}/desc"), desc_for(&name, "1.0.0-1").into_bytes()));
        members.push((format!("{base}/files"), MINIMAL_REPO_FILES.as_bytes().to_vec()));
    }
    let path = fixture.write_gzip_archive("core.files", &borrow(&members));
    let paths =
        |max| RepoOpenOptions::new().limits(Limits { repo_max_paths: max, ..Limits::default() });

    let err = RepoDatabase::open_with(&path, paths(8)).unwrap_err();
    assert!(matches!(&err, Error::TooManyPaths { max: 8, .. }), "got {err:?}");

    assert!(RepoDatabase::open_with(&path, paths(9)).is_ok(), "exactly at the bound must open");
}

/// A tar archive of `entries`, zstd-compressed with a window of `2^window_log` bytes.
fn zstd_tar(entries: &[(&str, &[u8])], window_log: u32) -> Vec<u8> {
    use std::io::Write as _;

    let mut builder = tar::Builder::new(Vec::new());
    for (path, content) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, path, *content).unwrap();
    }
    let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), 1).unwrap();
    encoder.window_log(window_log).unwrap();
    encoder.write_all(&builder.into_inner().unwrap()).unwrap();
    encoder.finish().unwrap()
}

/// A zstd frame declares its window size, and the decoder allocates it. piko caps it at
/// `compression::ZSTD_WINDOW_LOG_MAX`, so a frame one step past the cap is refused, and one
/// at the cap still opens.
#[test]
fn a_zstd_archive_past_the_window_bound_is_refused() {
    let fixture = RepoFixture::new();
    let desc = desc_for("foo", "1.0.0-1");
    let member = format!("{}/desc", entry("foo", "1.0.0-1"));
    let bound = piko_db::compression::ZSTD_WINDOW_LOG_MAX;

    let path =
        fixture.write_archive("core.db", &zstd_tar(&[(&member, desc.as_bytes())], bound + 1));
    let err = RepoDatabase::open(&path).unwrap_err();
    assert!(matches!(&err, Error::Io { .. }), "got {err:?}");

    let path = fixture.write_archive("core.db", &zstd_tar(&[(&member, desc.as_bytes())], bound));
    let db = RepoDatabase::open(&path).unwrap();
    assert_eq!(db.len(), 1, "a window at the bound must still open");
}

/// A bzip2 or lz4 database is refused before any decoder runs, and the error names the
/// format, so a user can tell a refused format from a corrupt download.
#[test]
fn a_bzip2_or_lz4_archive_is_refused_by_name() {
    use piko_db::compression::Unsupported;

    let fixture = RepoFixture::new();
    for (magic, expected) in [
        (b"BZh91AY&SY".as_slice(), Unsupported::Bzip2),
        (&[0x04, 0x22, 0x4d, 0x18, 0x64][..], Unsupported::Lz4),
    ] {
        let path = fixture.write_archive("core.db", magic);
        let err = RepoDatabase::open(&path).unwrap_err();
        assert!(
            matches!(&err, Error::UnsupportedCompression { format, .. } if *format == expected),
            "got {err:?}"
        );
    }
}
