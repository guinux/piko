//! The rules, over a root and a database of their own.
//!
//! Each test installs its packages by hand, describes the incoming ones, and asks [`check`].

use super::*;
use piko_db::fixture::{DbFixture, ElfSpec as Spec, PackageSpec};

/// A system, and a transaction on it.
struct Scene {
    root: tempfile::TempDir,
    db: DbFixture,
    /// The database path, whose `local` is a link to the fixture.
    dbpath: tempfile::TempDir,
    incoming: Vec<(String, Collected, FileList)>,
    /// The `depend` entries of each incoming package that has some, by name.
    depends: BTreeMap<String, Vec<RelationOrSoname>>,
    outgoing: Vec<(String, Vec<PathBuf>)>,
    no_extract: Vec<&'static str>,
    no_upgrade: Vec<&'static str>,
}

/// What a package holds at a path.
enum Holds<'a> {
    Elf(Spec<'a>),
    Link(&'a str),
    Text(&'a str),
}

impl Holds<'_> {
    fn write(&self, path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        match self {
            Self::Elf(spec) => std::fs::write(path, spec.build()).unwrap(),
            Self::Link(target) => std::os::unix::fs::symlink(target, path).unwrap(),
            Self::Text(text) => std::fs::write(path, text).unwrap(),
        }
    }
}

/// A library that answers to `soname`.
fn library(soname: &str) -> Holds<'_> {
    Holds::Elf(Spec { soname: Some(soname), ..Spec::default() })
}

/// A file that needs `needed`.
fn program<'a>(needed: &'a [&'a str]) -> Holds<'a> {
    Holds::Elf(Spec { needed, ..Spec::default() })
}

/// `paths` and the directories above them, sorted, as a `files` file lists them.
fn listed_paths(files: &[(&str, Holds<'_>)]) -> BTreeSet<String> {
    let mut paths = BTreeSet::new();
    for (path, _) in files {
        paths.insert((*path).to_owned());
        paths.extend(path.match_indices('/').map(|(at, _)| path.get(..=at).unwrap().to_owned()));
    }
    paths
}

impl Scene {
    fn new() -> Self {
        let (db, dbpath) = (DbFixture::new(), tempfile::tempdir().unwrap());
        std::os::unix::fs::symlink(db.path(), dbpath.path().join("local")).unwrap();
        Self {
            root: tempfile::tempdir().unwrap(),
            db,
            dbpath,
            incoming: Vec::new(),
            depends: BTreeMap::new(),
            outgoing: Vec::new(),
            no_extract: Vec::new(),
            no_upgrade: Vec::new(),
        }
    }

    /// Installs a package: its entry, and its files.
    fn installed(self, name: &str, files: &[(&str, Holds<'_>)]) -> Self {
        self.installed_with(name, &[], files)
    }

    /// [`Self::installed`], for a package that declares dependencies.
    fn installed_with(self, name: &str, depends: &[&str], files: &[(&str, Holds<'_>)]) -> Self {
        for (path, holds) in files {
            holds.write(&self.root.path().join(path));
        }
        let list: Vec<String> = self::listed_paths(files).into_iter().collect();
        self.db
            .package(&format!("{name}-1-1"))
            .desc(&PackageSpec::new(name, "1-1").depends(depends.iter().copied()).local_desc())
            .files(&format!("%FILES%\n{}\n", list.join("\n")))
            .build();
        self
    }

    /// The transaction takes the installed package `name` apart.
    fn removes(mut self, name: &str) -> Self {
        let local = LocalDatabase::open(self.db.path()).unwrap();
        let files = local.get_str(name).unwrap().file_list().unwrap();
        self.outgoing.push((name.to_owned(), files.map(PathBuf::from).collect()));
        self
    }

    /// The transaction installs a package, through a real archive.
    fn installs(mut self, name: &str, files: &[(&str, Holds<'_>)]) -> Self {
        let scratch = tempfile::tempdir().unwrap();
        let mut builder = tar::Builder::new(Vec::new());
        builder.follow_symlinks(false);
        for (path, holds) in files {
            let on_disk = scratch.path().join(path);
            holds.write(&on_disk);
            builder.append_path_with_name(&on_disk, path).unwrap();
        }
        let archive = scratch.path().join("package.tar");
        std::fs::write(&archive, builder.into_inner().unwrap()).unwrap();
        let mut collected = Collected::default();
        crate::extract::archive::walk(&archive, &Default::default(), |member, contents| {
            collected.add(member, contents).unwrap();
            Ok(())
        })
        .unwrap();
        self.incoming.push((name.to_owned(), collected, FileList::new(self::listed_paths(files))));
        self
    }

    /// The last incoming package declares dependencies.
    fn that_needs(mut self, depends: &[&str]) -> Self {
        let name = self.incoming.last().unwrap().0.clone();
        self.depends.insert(name, depends.iter().map(|text| text.parse().unwrap()).collect());
        self
    }

    /// Writes a file that no package owns.
    fn unowned(self, path: &str, holds: &Holds<'_>) -> Self {
        holds.write(&self.root.path().join(path));
        self
    }

    /// What the check finds, and whether it read the installed files.
    fn checked(&self, foreign: &[&str]) -> (Vec<Problem>, bool) {
        let (problems, scanned, _) = self.checked_for_update(Some(foreign));
        (problems, scanned)
    }

    /// [`Self::checked`], and what the end of the transaction writes in the index.
    fn checked_for_update(&self, foreign: Option<&[&str]>) -> (Vec<Problem>, bool, Update) {
        let root = RootDir::open(self.root.path()).unwrap();
        let local = LocalDatabase::open(self.db.path()).unwrap();
        let foreign = foreign.map(|names| names.iter().map(|name| (*name).to_owned()).collect());
        let skips = |path: &Path| self.no_extract.iter().any(|skipped| path == Path::new(skipped));
        let keeps = |path: &Path| self.no_upgrade.iter().any(|kept| path == Path::new(kept));
        let entries: Vec<EntryName> = self
            .incoming
            .iter()
            .map(|(name, ..)| EntryName::parse(&format!("{name}-2-1")).unwrap())
            .collect();
        let input = Input {
            root: &root,
            dbpath: self.dbpath.path(),
            local: &local,
            incoming: entries
                .iter()
                .zip(&self.incoming)
                .map(|(entry, (name, collected, ships))| Incoming {
                    entry,
                    collected,
                    ships,
                    depends: self.depends.get(name).map_or(&[], Vec::as_slice),
                    provides: &[],
                })
                .collect(),
            outgoing: self
                .outgoing
                .iter()
                .map(|(name, files)| (name.as_str(), files.as_slice()))
                .collect(),
            skips: &skips,
            keeps: &keeps,
            foreign: foreign.as_ref(),
            threads: 2,
            cancelled: &|| false,
        };
        let mut scanned = false;
        let (problems, update) = check(&input, &mut || scanned = true).unwrap();
        (problems, scanned, update)
    }

    fn problems(&self) -> Vec<Problem> {
        self.checked(&[]).0
    }
}

fn removed(package: &str, libraries: &[&str]) -> Problem {
    Problem::Removed {
        package: package.to_owned(),
        libraries: libraries.iter().map(|name| (*name).to_owned()).collect(),
        foreign: false,
        breaks: false,
    }
}

/// `libfoo` in version 1, and a program of another package that needs it.
fn foo_and_its_user() -> Scene {
    Scene::new()
        .installed(
            "libfoo",
            &[
                ("usr/lib/libfoo.so.1.0", library("libfoo.so.1")),
                ("usr/lib/libfoo.so.1", Holds::Link("libfoo.so.1.0")),
            ],
        )
        .installed("user", &[("usr/bin/user", program(&["libfoo.so.1", "libc.so.6"]))])
}

/// `libfoo` in version 2, which leaves nothing of version 1.
fn foo_2() -> [(&'static str, Holds<'static>); 2] {
    [
        ("usr/lib/libfoo.so.2.0", library("libfoo.so.2")),
        ("usr/lib/libfoo.so.2", Holds::Link("libfoo.so.2.0")),
    ]
}

#[test]
fn an_upgrade_that_drops_a_library_names_the_package_that_needs_it() {
    let scene = foo_and_its_user().removes("libfoo").installs("libfoo", &foo_2());
    assert_eq!(scene.checked(&[]), (vec![removed("user", &["libfoo.so.1"])], true));
}

#[test]
fn a_package_in_no_repository_is_marked_as_one_to_rebuild() {
    let scene = foo_and_its_user().removes("libfoo").installs("libfoo", &foo_2());
    let (problems, _) = scene.checked(&["user"]);
    assert!(matches!(problems.as_slice(), [Problem::Removed { foreign: true, .. }]));
}

/// `user` needs `middle`, which needs `libfoo`: the link between the packages is declared, and the
/// library is not.
fn foo_and_its_declared_user() -> Scene {
    Scene::new()
        .installed("libfoo", &[("usr/lib/libfoo.so.1", library("libfoo.so.1"))])
        .installed_with("middle", &["libfoo>=1"], &[])
        .installed_with("user", &["middle"], &[("usr/bin/user", program(&["libfoo.so.1"]))])
        .installed("plugins", &[("usr/lib/plugin.so", program(&["libfoo.so.1"]))])
        .removes("libfoo")
        .installs("libfoo", &foo_2())
}

/// The names of the packages in `problems` that refuse the transaction.
fn broken(problems: &[Problem]) -> Vec<&str> {
    problems.iter().filter(|problem| problem.breaks()).map(Problem::package).collect()
}

/// `plugins` works on a system without `libfoo`, as nothing it declares leads there.
#[test]
fn a_package_breaks_when_its_dependencies_lead_to_the_library() {
    let scene = foo_and_its_declared_user();
    let (problems, _) = scene.checked(&[]);
    let named: Vec<&str> = problems.iter().map(Problem::package).collect();
    assert_eq!(named, ["plugins", "user"]);
    assert_eq!(self::broken(&problems), ["user"]);
}

/// Its user needs the new library to build it again, so a refusal would leave no way out. When the
/// repositories are not known, no package is known to be in one.
#[test]
fn a_package_in_no_known_repository_never_breaks() {
    let scene = foo_and_its_declared_user();
    assert!(self::broken(&scene.checked(&["user"]).0).is_empty());
    assert!(self::broken(&scene.checked_for_update(None).0).is_empty());
}

/// The dependencies of the incoming version count, not those of the installed one.
#[test]
fn an_incoming_package_breaks_by_the_dependencies_it_declares() {
    let new = || [("usr/bin/new", program(&["libfoo.so.2"]))];
    let scene = || foo_and_its_user().installed_with("new", &["libfoo"], &[]).removes("new");
    let declared = scene().installs("new", &new()).that_needs(&["libfoo"]);
    assert_eq!(self::broken(&declared.checked(&[]).0), ["new"]);
    let optional = scene().installs("new", &new());
    let (problems, _) = optional.checked(&[]);
    assert_eq!((problems.len(), self::broken(&problems).len()), (1, 0));
}

#[test]
fn a_removal_names_the_package_that_needs_the_library() {
    let scene = foo_and_its_user().removes("libfoo");
    assert_eq!(scene.problems(), [removed("user", &["libfoo.so.1"])]);
}

/// The file name of the library changes with each version, and its soname does not. Nothing is
/// lost, and the installed files are not read.
#[test]
fn a_minor_upgrade_reads_no_installed_file() {
    let scene = foo_and_its_user().removes("libfoo").installs(
        "libfoo",
        &[
            ("usr/lib/libfoo.so.1.1", library("libfoo.so.1")),
            ("usr/lib/libfoo.so.1", Holds::Link("libfoo.so.1.1")),
        ],
    );
    assert_eq!(scene.checked(&[]), (Vec::new(), false));
}

#[test]
fn a_library_that_another_package_brings_is_not_lost() {
    let scene = foo_and_its_user()
        .removes("libfoo")
        .installs("libfoo", &foo_2())
        .installs("libfoo1", &[("usr/lib/libfoo.so.1", library("libfoo.so.1"))]);
    assert_eq!(scene.checked(&[]), (Vec::new(), false));
}

#[test]
fn a_user_that_is_rebuilt_or_removed_is_not_named() {
    let rebuilt = foo_and_its_user()
        .removes("libfoo")
        .removes("user")
        .installs("libfoo", &foo_2())
        .installs("user", &[("usr/bin/user", program(&["libfoo.so.2"]))]);
    assert_eq!(rebuilt.problems(), []);
    let removed = foo_and_its_user().removes("libfoo").removes("user");
    assert_eq!(removed.problems(), []);
}

/// The incoming version still needs the old library, so its rebuild is missing.
#[test]
fn an_incoming_package_that_needs_the_dropped_library_is_named() {
    let scene = foo_and_its_user()
        .removes("libfoo")
        .removes("user")
        .installs("libfoo", &foo_2())
        .installs("user", &[("usr/bin/user", program(&["libfoo.so.1"]))]);
    assert_eq!(scene.problems(), [removed("user", &["libfoo.so.1"])]);
}

/// A plugin for a program that is not installed has always missed its library.
#[test]
fn a_library_that_was_already_missing_is_not_reported() {
    let scene = foo_and_its_user()
        .installed("plugin", &[("usr/lib/plugin.so", program(&["libabsent.so.3"]))])
        .removes("libfoo")
        .installs("libfoo", &foo_2())
        .installs("other", &[("usr/lib/other.so", program(&["libabsent.so.3"]))]);
    assert_eq!(scene.problems(), [removed("user", &["libfoo.so.1"])]);
}

/// A library in a directory of its own is found through `$ORIGIN`, by the files that name it only.
#[test]
fn a_private_library_is_searched_where_the_file_says() {
    let private = |runpath| Spec { needed: &["libpriv.so"], runpath, ..Spec::default() };
    let scene = Scene::new()
        .installed("priv", &[("usr/lib/app/libpriv.so", library("libpriv.so"))])
        .installed("inside", &[("usr/lib/app/inside", Holds::Elf(private(Some("$ORIGIN"))))])
        .installed(
            "beside",
            &[("usr/bin/beside", Holds::Elf(private(Some("${ORIGIN}/../lib/app"))))],
        )
        .installed("outside", &[("usr/bin/outside", Holds::Elf(private(None)))])
        .removes("priv");
    let expected = [removed("beside", &["libpriv.so"]), removed("inside", &["libpriv.so"])];
    assert_eq!(scene.problems(), expected);
}

/// `usr/lib64` is a link to `usr/lib`, where the packages list their files.
#[test]
fn a_search_path_through_a_linked_directory_is_followed() {
    let runpath = Some("/usr/lib64/app");
    let user = Spec { needed: &["libpriv.so"], runpath, ..Spec::default() };
    let scene = Scene::new()
        .installed("priv", &[("usr/lib/app/libpriv.so", library("libpriv.so"))])
        .installed("user", &[("usr/bin/user", Holds::Elf(user))])
        .unowned("usr/lib64", &Holds::Link("lib"))
        .removes("priv");
    assert_eq!(scene.problems(), [removed("user", &["libpriv.so"])]);
}

/// A 64-bit library does not serve a 32-bit program, and `ld.so.conf` names the directory of the
/// 32-bit ones.
#[test]
fn a_library_of_another_kind_does_not_count() {
    let narrow =
        |soname, needed| Holds::Elf(Spec { narrow: true, soname, needed, ..Spec::default() });
    let scene = Scene::new()
        .unowned("etc/ld.so.conf", &Holds::Text("# a comment\ninclude ld.so.conf.d/*.conf\n"))
        .unowned("etc/ld.so.conf.d/lib32.conf", &Holds::Text("/usr/lib32\n"))
        .installed("libfoo", &[("usr/lib/libfoo.so.1", library("libfoo.so.1"))])
        .installed("lib32-libfoo", &[("usr/lib32/libfoo.so.1", narrow(Some("libfoo.so.1"), &[]))])
        .installed("wide", &[("usr/bin/wide", program(&["libfoo.so.1"]))])
        .installed("narrow", &[("usr/bin/narrow", narrow(None, &["libfoo.so.1"]))])
        .removes("lib32-libfoo");
    assert_eq!(scene.problems(), [removed("narrow", &["libfoo.so.1"])]);
}

/// `NoExtract` keeps the new library from being written, and the old one is deleted.
#[test]
fn a_library_that_no_extract_stops_is_lost() {
    let mut scene = foo_and_its_user().removes("libfoo").installs(
        "libfoo",
        &[
            ("usr/lib/libfoo.so.1.0", library("libfoo.so.1")),
            ("usr/lib/libfoo.so.1", Holds::Link("libfoo.so.1.0")),
        ],
    );
    assert_eq!(scene.problems(), []);
    scene.no_extract = vec!["usr/lib/libfoo.so.1.0", "usr/lib/libfoo.so.1"];
    assert_eq!(scene.problems(), [removed("user", &["libfoo.so.1"])]);
}

/// `NoUpgrade` keeps the old library on disk, whether the new version ships one at its path or not.
#[test]
fn a_library_that_no_upgrade_keeps_is_not_lost() {
    let libfoo = |soname| [("usr/lib/libfoo.so.1", library(soname))];
    for incoming in [&libfoo("libfoo.so.2")[..], &foo_2()[..]] {
        let mut scene = Scene::new()
            .installed("libfoo", &libfoo("libfoo.so.1"))
            .installed("user", &[("usr/bin/user", program(&["libfoo.so.1"]))])
            .removes("libfoo")
            .installs("libfoo", incoming);
        scene.no_upgrade = vec!["usr/lib/libfoo.so.1"];
        assert_eq!(scene.checked(&[]), (Vec::new(), false));
    }
}

/// `NoUpgrade` keeps nothing at a path that is empty: the file of the package goes there.
#[test]
fn an_incoming_file_that_no_upgrade_names_is_written_where_nothing_is() {
    let mut scene =
        foo_and_its_user().installs("new", &[("usr/bin/new", program(&["libfoo.so.2"]))]);
    scene.no_upgrade = vec!["usr/bin/new"];
    assert_eq!(scene.problems().len(), 1);
    let scene = scene.unowned("usr/bin/new", &program(&[]));
    assert_eq!(scene.problems(), []);
}

/// `ldconfig` makes a link for a library that ships none. The link stays, and leads to nothing.
#[test]
fn a_link_to_a_deleted_library_does_not_count() {
    let scene = Scene::new()
        .installed("libfoo", &[("usr/lib/libfoo.so.1.0", library("libfoo.so.1"))])
        .unowned("usr/lib/libfoo.so.1", &Holds::Link("libfoo.so.1.0"))
        .installed("user", &[("usr/bin/user", program(&["libfoo.so.1"]))])
        .removes("libfoo");
    assert_eq!(scene.problems(), [removed("user", &["libfoo.so.1"])]);
}

/// The new version ships no link either, and `ldconfig` makes the link again. It does nothing for a
/// directory that is not in its configuration.
#[test]
fn a_link_that_ldconfig_makes_again_counts() {
    let scene = |directory: &str, runpath| {
        let file = |version| format!("{directory}/libfoo.so.{version}");
        let user = Spec { needed: &["libfoo.so.1"], runpath, ..Spec::default() };
        Scene::new()
            .installed("libfoo", &[(&file("1.0"), library("libfoo.so.1"))])
            .unowned(&file("1"), &Holds::Link("libfoo.so.1.0"))
            .installed("user", &[("usr/bin/user", Holds::Elf(user))])
            .removes("libfoo")
            .installs("libfoo", &[(&file("1.1"), library("libfoo.so.1"))])
    };
    assert_eq!(scene("usr/lib", None).checked(&[]), (Vec::new(), false));
    let private = scene("usr/lib/foo", Some("/usr/lib/foo"));
    assert_eq!(private.problems(), [removed("user", &["libfoo.so.1"])]);
}

/// The library moves, and the same version of its package adds the new directory to the search.
#[test]
fn a_directory_that_the_transaction_adds_to_the_search_counts() {
    let scene = |configuration| {
        foo_and_its_user().removes("libfoo").installs(
            "libfoo",
            &[
                ("usr/lib/foo/libfoo.so.1", library("libfoo.so.1")),
                (configuration, Holds::Text("/usr/lib/foo\n")),
            ],
        )
    };
    assert_eq!(scene("etc/ld.so.conf.d/foo.conf").problems(), []);
    let elsewhere = [removed("user", &["libfoo.so.1"])];
    assert_eq!(scene("etc/foo.conf").problems(), elsewhere);
    // `NoExtract` keeps the configuration from being written.
    let mut stopped = scene("etc/ld.so.conf.d/foo.conf");
    stopped.no_extract = vec!["etc/ld.so.conf.d/foo.conf"];
    assert_eq!(stopped.problems(), elsewhere);
}

/// A program names the directory of a library through a link, which leads to the directory of each
/// version in turn.
#[test]
fn a_search_path_follows_the_links_that_the_transaction_writes() {
    let user = Spec { needed: &["libcore.so"], runpath: Some("/usr/lib/foo"), ..Spec::default() };
    let scene = Scene::new()
        .installed(
            "foo",
            &[
                ("usr/lib/foo-1/libcore.so", library("libcore.so")),
                ("usr/lib/foo", Holds::Link("foo-1")),
            ],
        )
        .installed("user", &[("usr/bin/user", Holds::Elf(user))])
        .removes("foo");
    let link = || ("usr/lib/foo", Holds::Link("foo-2"));
    let core = ("usr/lib/foo-2/libcore.so", library("libcore.so"));
    let scene = scene.installs("foo", &[core, link()]);
    assert_eq!(scene.problems(), []);

    let mut dropped = scene;
    dropped.incoming.clear();
    let dropped = dropped.installs("foo", &[link()]);
    assert_eq!(dropped.problems(), [removed("user", &["libcore.so"])]);
}

/// A script can add the directory of the copy to the search, so the program may still work. A copy
/// of another kind of code does not help it.
#[test]
fn a_package_with_its_own_copy_does_not_break() {
    let broken = |narrow| {
        let copy = Spec { soname: Some("libfoo.so.1"), narrow, ..Spec::default() };
        let user = [
            ("opt/user/user", program(&["libfoo.so.1"])),
            ("opt/user/lib/libfoo.so.1", Holds::Elf(copy)),
        ];
        let scene = Scene::new()
            .installed("libfoo", &[("usr/lib/libfoo.so.1", library("libfoo.so.1"))])
            .installed_with("user", &["libfoo"], &user)
            .removes("libfoo")
            .installs("libfoo", &foo_2());
        let (problems, _) = scene.checked(&[]);
        assert_eq!(problems.iter().map(Problem::package).collect::<Vec<_>>(), ["user"]);
        problems.iter().any(Problem::breaks)
    };
    assert!(!broken(false));
    assert!(broken(true));
}

#[test]
fn a_library_that_no_package_owns_counts() {
    let scene = foo_and_its_user()
        .unowned("usr/local/lib/libfoo.so.1", &library("libfoo.so.1"))
        .unowned("etc/ld.so.conf", &Holds::Text("/usr/local/lib\n"))
        .removes("libfoo");
    assert_eq!(scene.problems(), []);
}

/// A new package, on a system that still has the old library.
#[test]
fn an_incoming_package_that_needs_another_version_is_named() {
    let new = || program(&["libfoo.so.2"]);
    let expected = Problem::OtherVersion {
        package: "new".to_owned(),
        needed: "libfoo.so.2".to_owned(),
        installed: "libfoo.so.1".to_owned(),
        breaks: false,
    };
    let scene = foo_and_its_user().installs("new", &[("usr/bin/new", new())]);
    assert_eq!(scene.checked(&[]), (vec![expected], false));

    // With the new library in the same transaction, all is well.
    let scene =
        foo_and_its_user().installs("libfoo2", &foo_2()).installs("new", &[("usr/bin/new", new())]);
    assert_eq!(scene.problems(), []);

    // The installed version of the package does without it too.
    let scene = foo_and_its_user()
        .installed("new", &[("usr/bin/new", new())])
        .removes("new")
        .installs("new", &[("usr/bin/new", new())]);
    assert_eq!(scene.problems(), []);

    // A package holds it in a directory that the file does not name.
    let scene = foo_and_its_user()
        .installed("app", &[("usr/lib/app/libfoo.so.2", library("libfoo.so.2"))])
        .installs("new", &[("usr/bin/new", new())]);
    assert_eq!(scene.problems(), []);
}

/// A 32-bit `libfoo` in version 2 does not serve a 64-bit program.
#[test]
fn a_new_version_of_another_kind_is_not_the_one_needed() {
    let narrow = Spec { narrow: true, soname: Some("libfoo.so.2"), ..Spec::default() };
    let scene = foo_and_its_user()
        .installed("lib32-libfoo", &[("usr/lib32/libfoo.so.2", Holds::Elf(narrow))])
        .installs("new", &[("usr/bin/new", program(&["libfoo.so.2"]))])
        .that_needs(&["libfoo"]);
    let (problems, _) = scene.checked(&[]);
    assert!(matches!(problems.as_slice(), [Problem::OtherVersion { .. }]), "{problems:?}");
    assert_eq!(self::broken(&problems), ["new"]);
}

#[test]
fn a_cancelled_scan_stops() {
    let scene = foo_and_its_user().removes("libfoo");
    let root = RootDir::open(scene.root.path()).unwrap();
    let local = LocalDatabase::open(scene.db.path()).unwrap();
    let input = Input {
        root: &root,
        dbpath: scene.dbpath.path(),
        local: &local,
        incoming: Vec::new(),
        outgoing: vec![("libfoo", scene.outgoing.first().unwrap().1.as_slice())],
        skips: &|_| false,
        keeps: &|_| false,
        foreign: None,
        threads: 2,
        cancelled: &|| true,
    };
    assert_eq!(check(&input, &mut || {}).err(), Some(Cancelled));
}

/// With the index, a package that needs no lost library is not read, so a change to its files that no
/// package manager made is not seen. A package that the index does not know, or that was installed
/// again, is read.
#[test]
fn the_index_says_which_packages_to_read() {
    let scene = foo_and_its_user()
        .installed("quiet", &[("usr/bin/quiet", program(&["libc.so.6"]))])
        .removes("libfoo");
    let (problems, _, update) = scene.checked_for_update(Some(&[]));
    assert_eq!(problems, [removed("user", &["libfoo.so.1"])]);
    update.write(scene.dbpath.path());

    let now_needs_it = program(&["libfoo.so.1"]);
    now_needs_it.write(&scene.root.path().join("usr/bin/quiet"));
    assert_eq!(scene.problems(), [removed("user", &["libfoo.so.1"])]);

    // A new package, which pacman installed.
    let scene = scene.installed("late", &[("usr/bin/late", program(&["libfoo.so.1"]))]);
    let both = [removed("late", &["libfoo.so.1"]), removed("user", &["libfoo.so.1"])];
    assert_eq!(scene.problems(), both);

    // `quiet`, installed again.
    let files = scene.db.path().join("quiet-1-1/files");
    let list = std::fs::read(&files).unwrap();
    let first = std::os::unix::fs::MetadataExt::ctime_nsec(&files.metadata().unwrap());
    while std::os::unix::fs::MetadataExt::ctime_nsec(&files.metadata().unwrap()) == first {
        std::fs::write(&files, &list).unwrap();
    }
    assert_eq!(scene.problems().len(), 3);
}

/// The index is a filter: what it says of a package that no longer needs the library is checked
/// against the files.
#[test]
fn a_wrong_index_gives_no_false_warning() {
    let scene = foo_and_its_user().removes("libfoo");
    let (_, _, update) = scene.checked_for_update(Some(&[]));
    update.write(scene.dbpath.path());
    program(&["libc.so.6"]).write(&scene.root.path().join("usr/bin/user"));
    assert_eq!(scene.problems(), []);
}

/// A file that is not there now can come back, and the index would not know what it needs. A link
/// and a file that `NoExtract` stopped say nothing of the kind.
#[test]
fn a_package_with_an_unreadable_file_stays_out_of_the_index() {
    let mut scene = foo_and_its_user()
        .installed("linked", &[("usr/bin/linked", Holds::Link("user"))])
        .installed("stopped", &[("usr/bin/stopped", program(&["libfoo.so.1"]))])
        .removes("libfoo");
    scene.no_extract = vec!["usr/bin/stopped"];
    let user = scene.root.path().join("usr/bin/user");
    let aside = scene.root.path().join("aside");
    std::fs::rename(&user, &aside).unwrap();
    std::fs::remove_file(scene.root.path().join("usr/bin/stopped")).unwrap();
    let (problems, _, update) = scene.checked_for_update(Some(&[]));
    assert_eq!(problems, []);
    update.write(scene.dbpath.path());
    let index = std::fs::read_to_string(scene.dbpath.path().join("piko-links")).unwrap();
    assert!(!index.contains("[user-1-1 "), "{index}");
    assert!(index.contains("[linked-1-1 ") && index.contains("[stopped-1-1 "), "{index}");

    std::fs::rename(&aside, &user).unwrap();
    assert_eq!(scene.problems(), [removed("user", &["libfoo.so.1"])]);
}

/// The name of each form of a dependency.
#[test]
fn a_dependency_is_followed_by_its_name() {
    for (provided, needed) in [
        ("libfoo=2", "libfoo>=1"),
        ("libfoo.so=1-64", "libfoo.so"),
        ("libfoo.so=1-64", "libfoo.so=1-64"),
        ("libfoo.so=libfoo.so-64", "libfoo.so"),
        ("lib:libfoo.so.1", "lib:libfoo.so.1"),
    ] {
        let named = |text: &str| requirements::name_of(&text.parse().unwrap());
        assert_eq!(named(provided), named(needed), "{provided} and {needed}");
    }
}

/// [`can_be_code`] looks an extension up in a sorted list.
#[test]
fn the_extensions_are_sorted() {
    assert!(DATA_EXTENSIONS.is_sorted());
    for path in ["usr/bin/mkfs.ext4", "usr/bin/foo", "usr/lib/libfoo.so.1.2", "opt/foo/foo.bin"] {
        assert!(can_be_code(path), "{path}");
    }
    for path in ["usr/lib/python3/foo.py", "usr/share/foo/foo", "usr/bin/", "", "etc/foo\t0123"] {
        assert!(!can_be_code(path), "{path}");
    }
}
