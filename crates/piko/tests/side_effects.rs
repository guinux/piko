//! Scriptlets and hooks, run for real through the `piko` binary.
//!
//! ```text
//! cargo test -p piko --test side_effects
//! ```
//!
//! # Why these live here and not in `piko-txn`
//!
//! [`piko_txn::exec::Runner`] starts commands by re-executing piko itself. That is how it
//! enters a chroot without `unsafe`. A unit test inside `piko-txn` has no piko binary:
//! `current_exe()` is the test harness, and handing libtest `__exec-in-root /root /bin/sh …`
//! makes it treat those as name filters, run nothing, and exit zero. A scriptlet would then be
//! reported as having succeeded without ever running, which is worse than no test at all.
//!
//! So the execution tests run the real binary, from the one crate that has one.
//!
//! Everything writes into a `tempfile::TempDir`. Nothing here touches the real system.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "a failing assertion in a test should abort it loudly"
)]

use std::{
    path::Path,
    process::{Command, Output, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

const PIKO: &str = env!("CARGO_BIN_EXE_piko");

/// A `piko` command in English, whatever the locale of the machine. The tests compare its
/// output with English text.
fn piko_command() -> Command {
    let mut command = Command::new(PIKO);
    command.env("LC_ALL", "C");
    command
}

fn pkginfo(name: &str, version: &str, depends: &[&str], backups: &[&str]) -> String {
    let depends: String = depends.iter().map(|entry| format!("depend = {entry}\n")).collect();
    let backups: String = backups.iter().map(|entry| format!("backup = {entry}\n")).collect();
    format!(
        "pkgname = {name}\npkgbase = {name}\npkgver = {version}\npkgdesc = x\n\
         url = https://example.org/\nbuilddate = 1733737242\n\
         packager = A <a@b.c>\nsize = 4\narch = x86_64\nlicense = MIT\n{depends}{backups}"
    )
}

/// Writes a `foo` package carrying `script` as its `.INSTALL`.
fn write_package(cache: &Path, version: &str, script: Option<&str>) {
    write_package_with(cache, "foo", version, script, &[]);
}

/// As [`write_package`], but with the `0:0` a real package names.
///
/// Only [`chrooted_scriptlets_and_hooks_really_run`] wants this. It runs piko under
/// `unshare --user --map-root-user`, where the running user *is* uid 0 and the outer uid has
/// no mapping at all. So an archive naming the caller's own ids would fail the `chown` with
/// `EINVAL`. Everywhere else the reverse holds. See [`package_tar`].
fn write_package_as_root(cache: &Path, version: &str, script: Option<&str>) {
    std::fs::write(
        cache.join(format!("foo-{version}-x86_64.pkg.tar")),
        package_tar_owned("foo", version, script, &[], &[], &[], 0, 0),
    )
    .unwrap();
}

/// As [`write_package`], shipping `extra` payload paths on top of the usual `usr/bin/<name>`,
/// for a package named `name` rather than always `foo`.
///
/// Each `extra` entry is a `(path, contents)` pair. Contents matter only for a file the
/// transaction reads back, such as a `.hook` the package installs. Otherwise they are ignored.
fn write_package_with(
    cache: &Path,
    name: &str,
    version: &str,
    script: Option<&str>,
    extra: &[(&str, &str)],
) {
    std::fs::write(
        cache.join(format!("{name}-{version}-x86_64.pkg.tar")),
        package_tar(name, version, script, extra),
    )
    .unwrap();
}

/// As [`write_package_with`], for a package whose `.PKGINFO` declares `depends`.
///
/// The repository `desc` a test writes is not what the installed entry carries. An install
/// copies `.PKGINFO`. So a package whose dependency must survive into `<dbpath>/local` has to
/// declare it here too.
fn write_package_depending_on(cache: &Path, name: &str, version: &str, depends: &[&str]) {
    std::fs::write(
        cache.join(format!("{name}-{version}-x86_64.pkg.tar")),
        package_tar_owned(
            name,
            version,
            None,
            &[],
            depends,
            &[],
            u64::from(rustix::process::getuid().as_raw()),
            u64::from(rustix::process::getgid().as_raw()),
        ),
    )
    .unwrap();
}

/// Builds the bytes of a `foo`-shaped package archive, without writing it anywhere. Shared by
/// [`write_package_with`] (which puts it straight in the cache) and a download test (which
/// serves the same bytes over HTTP instead).
///
/// # Why the archive is owned by the caller
///
/// An install always extracts under `Ownership::FromArchive`, so every member is `chown`ed to
/// the ids the archive names. A real package names `0:0`, which needs `CAP_CHOWN`. Naming the
/// running user's own ids instead keeps the whole path reachable from an ordinary test. A
/// `chown` to one's own uid and gid needs no privilege, and Linux still runs the same
/// `chown_common` that clears `S_ISUID`/`S_ISGID`. So the ordering these tests sit downstream
/// of stays exercised, rather than skipped.
///
/// The one test that needs `0:0` instead uses [`write_package_as_root`], which says why.
fn package_tar(name: &str, version: &str, script: Option<&str>, extra: &[(&str, &str)]) -> Vec<u8> {
    package_tar_owned(
        name,
        version,
        script,
        extra,
        &[],
        &[],
        u64::from(rustix::process::getuid().as_raw()),
        u64::from(rustix::process::getgid().as_raw()),
    )
}

/// [`package_tar`], for a package that declares `backups` as `%BACKUP%` paths.
///
/// A path declared here must also be shipped in `extra`, the way a real package ships the
/// configuration file it backs up.
fn package_tar_with_backups(
    name: &str,
    version: &str,
    extra: &[(&str, &str)],
    backups: &[&str],
) -> Vec<u8> {
    package_tar_owned(
        name,
        version,
        None,
        extra,
        &[],
        backups,
        u64::from(rustix::process::getuid().as_raw()),
        u64::from(rustix::process::getgid().as_raw()),
    )
}

/// [`package_tar`], with the ownership every member names spelled out.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a distinct part of the archive this builds"
)]
fn package_tar_owned(
    name: &str,
    version: &str,
    script: Option<&str>,
    extra: &[(&str, &str)],
    depends: &[&str],
    backups: &[&str],
    uid: u64,
    gid: u64,
) -> Vec<u8> {
    package_tar_full(name, version, script, extra, depends, backups, "", uid, gid)
}

/// Writes a package whose `.PKGINFO` declares `replaces` and `conflicts`.
///
/// `verify` compares every archive's `.PKGINFO` with the repository `desc` the plan used, as
/// pacman does. So a package in a repository written with [`Sandbox::write_repo_with_relations`]
/// must declare the same relations, or the install is refused.
fn write_package_with_relations(
    cache: &Path,
    name: &str,
    version: &str,
    replaces: &[&str],
    conflicts: &[&str],
) {
    let relations: String = replaces
        .iter()
        .map(|entry| format!("replaces = {entry}\n"))
        .chain(conflicts.iter().map(|entry| format!("conflict = {entry}\n")))
        .collect();
    std::fs::write(
        cache.join(format!("{name}-{version}-x86_64.pkg.tar")),
        package_tar_full(
            name,
            version,
            None,
            &[],
            &[],
            &[],
            &relations,
            u64::from(rustix::process::getuid().as_raw()),
            u64::from(rustix::process::getgid().as_raw()),
        ),
    )
    .unwrap();
}

/// [`package_tar_owned`], with `relations` appended to the `.PKGINFO` as written.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a distinct part of the archive this builds"
)]
fn package_tar_full(
    name: &str,
    version: &str,
    script: Option<&str>,
    extra: &[(&str, &str)],
    depends: &[&str],
    backups: &[&str],
    relations: &str,
    uid: u64,
    gid: u64,
) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());

    let mut add = |path: &str, contents: &[u8], directory: bool| {
        let mut header = tar::Header::new_gnu();
        header.set_mode(if directory { 0o755 } else { 0o644 });
        header.set_uid(uid);
        header.set_gid(gid);
        header.set_mtime(0);
        header.set_size(contents.len() as u64);
        if directory {
            header.set_entry_type(tar::EntryType::Directory);
        }
        header.set_cksum();
        builder.append_data(&mut header, path, contents).unwrap();
    };

    let info = format!("{}{relations}", pkginfo(name, version, depends, backups));
    add(".PKGINFO", info.as_bytes(), false);
    if let Some(script) = script {
        add(".INSTALL", script.as_bytes(), false);
    }
    add("usr/", &[][..], true);
    add("usr/bin/", &[][..], true);
    add(&format!("usr/bin/{name}"), version.as_bytes(), false);

    // A real package lists every parent directory it owns exactly once, and `alpm-db` will
    // not re-read a `%FILES%` section that repeats one.
    let mut listed: std::collections::BTreeSet<String> =
        ["usr/".to_owned(), "usr/bin/".to_owned()].into_iter().collect();
    for (path, contents) in extra {
        let mut prefix = String::new();
        let parts: Vec<&str> = path.split('/').collect();
        for part in parts.iter().take(parts.len().saturating_sub(1)) {
            prefix.push_str(part);
            prefix.push('/');
            if listed.insert(prefix.clone()) {
                add(&prefix, &[][..], true);
            }
        }
        add(path, contents.as_bytes(), false);
    }

    builder.into_inner().unwrap()
}

/// The SHA-256 of `bytes`, as `%SHA256SUM%` spells it.
fn sha256_of(bytes: &[u8]) -> String {
    alpm_types::Sha256Checksum::calculate_from(bytes).to_string()
}

/// What a repository publishes about a package file: its `%SHA256SUM%` and its `%CSIZE%`.
///
/// piko compares every repository package with the checksum, and refuses a download that goes
/// past the size. So both must describe the bytes the test installs.
/// [`Sandbox::published`] computes them.
#[derive(Clone, Debug)]
struct Published {
    sha256: String,
    size: u64,
}

impl Published {
    fn of(bytes: &[u8]) -> Self {
        Self { sha256: sha256_of(bytes), size: u64::try_from(bytes.len()).unwrap() }
    }
}

/// A minimal, valid repository `desc` for `name` at `version`, naming exactly the file
/// [`write_package_with`] writes (no compression suffix) so `CacheDirSource` finds it.
fn repo_desc(name: &str, version: &str, depends: &[&str], published: &Published) -> String {
    let Published { sha256, size } = published;
    let mut desc = format!(
        "%FILENAME%\n{name}-{version}-x86_64.pkg.tar\n\n\
         %NAME%\n{name}\n\n\
         %BASE%\n{name}\n\n\
         %VERSION%\n{version}\n\n\
         %DESC%\nAn example package\n\n\
         %CSIZE%\n{size}\n\n\
         %ISIZE%\n4\n\n\
         %SHA256SUM%\n{sha256}\n\n\
         %URL%\nhttps://example.org/\n\n\
         %ARCH%\nx86_64\n\n\
         %BUILDDATE%\n1733737242\n\n\
         %PACKAGER%\nFoobar McFooface <foobar@mcfooface.org>\n\n"
    );
    if !depends.is_empty() {
        desc.push_str("%DEPENDS%\n");
        for dep in depends {
            desc.push_str(dep);
            desc.push('\n');
        }
        desc.push('\n');
    }
    desc
}

/// One repository entry with relations beyond `%DEPENDS%`: name, version, depends, replaces,
/// conflicts.
type RepoEntryWithRelations<'a> = (&'a str, &'a str, &'a [&'a str], &'a [&'a str], &'a [&'a str]);

/// As [`repo_desc`], also declaring `%REPLACES%`/`%CONFLICTS%`. The `update` tests need this to
/// prove those fields drive a real removal. Kept separate so every other call site's plain
/// 3-tuple through [`Sandbox::write_repo`] stays as it is.
fn repo_desc_with_relations(
    name: &str,
    version: &str,
    depends: &[&str],
    replaces: &[&str],
    conflicts: &[&str],
    published: &Published,
) -> String {
    let mut desc = repo_desc(name, version, depends, published);
    for (key, values) in [("REPLACES", replaces), ("CONFLICTS", conflicts)] {
        if values.is_empty() {
            continue;
        }
        desc.push_str(&format!("%{key}%\n"));
        for value in values {
            desc.push_str(value);
            desc.push('\n');
        }
        desc.push('\n');
    }
    desc
}

/// A throwaway root, database and cache, with a `pacman.conf` pointing at the cache.
struct Sandbox {
    dir: tempfile::TempDir,
}

impl Sandbox {
    fn new() -> Self {
        Self::build(None)
    }

    /// As [`Sandbox::new`], but the `[test]` repository also carries a `Server` directive, so a
    /// download test has somewhere to download from.
    fn with_server(url: &str) -> Self {
        Self::build(Some(url))
    }

    fn build(server: Option<&str>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        for sub in ["cache", "root", "db/local", "db/sync", "hooks"] {
            std::fs::create_dir_all(dir.path().join(sub)).unwrap();
        }
        std::fs::write(dir.path().join("db/local/ALPM_DB_VERSION"), "9\n").unwrap();
        let server_line = server.map(|url| format!("Server = {url}\n")).unwrap_or_default();
        std::fs::write(
            dir.path().join("pacman.conf"),
            format!(
                "[options]\nCacheDir = {}/\nLogFile = {}\nSigLevel = Never\n\n[test]\n\
                 SigLevel = Never\n{server_line}",
                dir.path().join("cache").display(),
                dir.path().join("pacman.log").display()
            ),
        )
        .unwrap();
        Self { dir }
    }

    fn path(&self, sub: &str) -> std::path::PathBuf {
        self.dir.path().join(sub)
    }

    /// Adds a `ParallelDownloads` line to `[options]`.
    fn set_parallel_downloads(&self, count: u32) {
        let path = self.path("pacman.conf");
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(
            &path,
            text.replace("[options]\n", &format!("[options]\nParallelDownloads = {count}\n")),
        )
        .unwrap();
    }

    /// The transaction log this sandbox's `pacman.conf` names, or an empty string if nothing
    /// wrote one.
    fn log(&self) -> String {
        std::fs::read_to_string(self.path("pacman.log")).unwrap_or_default()
    }

    /// The history store beside this sandbox's database, or an empty string.
    fn history(&self) -> String {
        std::fs::read_to_string(self.path("db/piko-history")).unwrap_or_default()
    }

    fn write_hook(&self, name: &str, body: &str) {
        std::fs::write(self.path("hooks").join(name), body).unwrap();
    }

    /// Rewrites both `SigLevel` directives to `Required DatabaseOptional`, with a `GPGDir` of
    /// its own.
    ///
    /// The keyring is a throwaway empty directory. That is all an unsigned package needs to be
    /// refused. `Policy::for_package` asks for a check, and no `.sig` is beside the file.
    /// `piko_sig::decide` resolves zero signatures under `Required` as a rejection, without ever
    /// consulting a key. A test that needs a valid signature has to generate a key instead, as
    /// `piko-db`'s `signed_database.rs` does.
    fn require_signatures(&self) {
        std::fs::create_dir_all(self.path("gnupg")).unwrap();
        let conf = std::fs::read_to_string(self.path("pacman.conf")).unwrap();
        // `DatabaseOptional`, not a bare `Required`. The fixture repository database is
        // unsigned too, and a `Required` database is refused at open. The run would then fail
        // for want of a repository, never reaching the package this test is about.
        let patched =
            conf.replace("SigLevel = Never", "SigLevel = Required DatabaseOptional").replace(
                "[options]\n",
                &format!("[options]\nGPGDir = {}/\n", self.path("gnupg").display()),
            );
        assert_ne!(patched, conf, "the pacman.conf layout moved; fix this helper");
        std::fs::write(self.path("pacman.conf"), patched).unwrap();
    }

    /// Adds a `RootDir` directive to `[options]`, pointing at this sandbox's own root.
    ///
    /// Rewritten rather than appended, for the reason [`Sandbox::set_hold_pkg`] states. A
    /// subcommand with no `--root` flag of its own reads this, the way `piko check` and
    /// `piko owns` both do.
    fn set_root_dir(&self) {
        let conf = std::fs::read_to_string(self.path("pacman.conf")).unwrap();
        let patched = conf.replace(
            "[options]\n",
            &format!("[options]\nRootDir = {}/\n", self.path("root").display()),
        );
        assert_ne!(patched, conf, "the [options] section moved; fix this helper");
        std::fs::write(self.path("pacman.conf"), patched).unwrap();
    }

    /// Runs `piko owns` for `targets`. Reads `RootDir` from the sandbox's `pacman.conf`, so
    /// [`Sandbox::set_root_dir`] must have run first.
    fn run_owns(&self, targets: &[&str], extra: &[&str]) -> Output {
        let mut command = piko_command();
        command
            .arg("owns")
            .arg("--config")
            .arg(self.path("pacman.conf"))
            .arg("--dbpath")
            .arg(self.path("db"))
            .stdin(Stdio::null())
            .args(extra)
            .args(targets);
        command.output().unwrap()
    }

    /// Runs `command`, which only reads, over the databases of the sandbox.
    fn run_read(&self, command: &[&str], names: &[&str]) -> Output {
        piko_command()
            .args(command)
            .arg("--config")
            .arg(self.path("pacman.conf"))
            .arg("--dbpath")
            .arg(self.path("db"))
            .args(names)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    /// Adds a `HoldPkg` directive to `[options]`, as `/etc/pacman.conf` ships with.
    ///
    /// Rewritten rather than appended. `[options]` is the first section in the file
    /// [`Sandbox::build`] writes. A line appended to the end would land inside `[test]`, where
    /// `HoldPkg` is not a valid directive.
    fn set_hold_pkg(&self, names: &str) {
        let conf = std::fs::read_to_string(self.path("pacman.conf")).unwrap();
        let patched = conf.replace("[options]\n", &format!("[options]\nHoldPkg = {names}\n"));
        assert_ne!(patched, conf, "the [options] section moved; fix this helper");
        std::fs::write(self.path("pacman.conf"), patched).unwrap();
    }

    /// Runs `piko remove` for `targets`, answering the prompts with `answer`. `None` sends no
    /// answer at all: a closed stdin, which is what an unattended run has.
    ///
    /// `--hookdir` points at the sandbox's own empty directory so a removal that goes through
    /// does not run this machine's real `/usr/share/libalpm/hooks`.
    fn run_remove(&self, targets: &[&str], extra: &[&str], answer: Option<&str>) -> Output {
        let mut command = piko_command();
        command
            .arg("remove")
            .arg("--config")
            .arg(self.path("pacman.conf"))
            .arg("--root")
            .arg(self.path("root"))
            .arg("--dbpath")
            .arg(self.path("db"))
            .arg("--hookdir")
            .arg(self.path("hooks"))
            .args(extra)
            .args(targets)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let Some(answer) = answer else {
            return command.stdin(Stdio::null()).output().unwrap();
        };
        let mut child = command.stdin(Stdio::piped()).spawn().unwrap();
        std::io::Write::write_all(&mut child.stdin.take().unwrap(), answer.as_bytes()).unwrap();
        child.wait_with_output().unwrap()
    }

    /// Runs `piko merge`, answering the prompts with `answer` when one is given.
    ///
    /// `--diffprog` and `--mergeprog` are pointed at `true`, a program that starts, prints
    /// nothing and succeeds. A test here checks what piko does with a pair, not what an
    /// external program shows.
    fn run_merge(&self, extra: &[&str], answer: Option<&str>) -> Output {
        self.run_merge_reviewed_by("true", extra, answer)
    }

    /// As [`Sandbox::run_merge`], with `diffprog` as the program that shows a difference.
    fn run_merge_reviewed_by(
        &self,
        diffprog: &str,
        extra: &[&str],
        answer: Option<&str>,
    ) -> Output {
        let mut command = piko_command();
        command
            .arg("merge")
            .arg("--config")
            .arg(self.path("pacman.conf"))
            .arg("--root")
            .arg(self.path("root"))
            .arg("--dbpath")
            .arg(self.path("db"))
            .arg("--diffprog")
            .arg(diffprog)
            .arg("--mergeprog")
            .arg("true")
            .args(extra)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let Some(answer) = answer else {
            return command.stdin(Stdio::null()).output().unwrap();
        };
        let mut child = command.stdin(Stdio::piped()).spawn().unwrap();
        std::io::Write::write_all(&mut child.stdin.take().unwrap(), answer.as_bytes()).unwrap();
        child.wait_with_output().unwrap()
    }

    /// Installs a package that ships `etc/foo.conf` and declares it as a `%BACKUP%` path.
    fn install_with_backup(&self, version: &str, shipped: &str) -> Output {
        std::fs::write(
            self.path(&format!("cache/conf-{version}-x86_64.pkg.tar")),
            package_tar_with_backups(
                "conf",
                version,
                &[("etc/foo.conf", shipped)],
                &["etc/foo.conf"],
            ),
        )
        .unwrap();
        self.write_repo(&[("conf", version, &[])]);
        self.run_install(&["conf"], &[])
    }

    /// Writes `<dbpath>/sync/test.db` with one `desc` per `(name, version, depends)` triple.
    /// `piko install <name>` resolves against this, through the `[test]` repository configured
    /// in `pacman.conf`.
    fn write_repo(&self, packages: &[(&str, &str, &[&str])]) {
        let bodies: Vec<(String, Vec<u8>)> = packages
            .iter()
            .map(|(name, version, depends)| {
                let published = self.published(name, version);
                (
                    format!("{name}-{version}/desc"),
                    repo_desc(name, version, depends, &published).into_bytes(),
                )
            })
            .collect();
        let entries: Vec<(&str, &[u8])> =
            bodies.iter().map(|(path, body)| (path.as_str(), body.as_slice())).collect();
        std::fs::write(self.path("db/sync/test.db"), piko_db::fixture::gzip_tar(&entries)).unwrap();
    }

    /// The `%SHA256SUM%` and `%CSIZE%` to publish for `name` at `version`.
    ///
    /// Those of the file in the cache, when the test put one there first. Otherwise those of
    /// [`package_tar`]'s default archive, which is what a download test serves. A test that
    /// writes another archive after the repository publishes a checksum it does not match, and
    /// piko refuses the archive.
    fn published(&self, name: &str, version: &str) -> Published {
        let cached = self.path(&format!("cache/{name}-{version}-x86_64.pkg.tar"));
        match std::fs::read(cached) {
            Ok(bytes) => Published::of(&bytes),
            Err(_) => Published::of(&package_tar(name, version, None, &[])),
        }
    }

    /// As [`Sandbox::write_repo`], for entries that also declare `%REPLACES%`/`%CONFLICTS%`.
    fn write_repo_with_relations(&self, packages: &[RepoEntryWithRelations<'_>]) {
        let bodies: Vec<(String, Vec<u8>)> = packages
            .iter()
            .map(|(name, version, depends, replaces, conflicts)| {
                let published = self.published(name, version);
                (
                    format!("{name}-{version}/desc"),
                    repo_desc_with_relations(
                        name, version, depends, replaces, conflicts, &published,
                    )
                    .into_bytes(),
                )
            })
            .collect();
        let entries: Vec<(&str, &[u8])> =
            bodies.iter().map(|(path, body)| (path.as_str(), body.as_slice())).collect();
        std::fs::write(self.path("db/sync/test.db"), piko_db::fixture::gzip_tar(&entries)).unwrap();
    }

    fn run_install(&self, targets: &[&str], extra: &[&str]) -> Output {
        self.run_install_as(Path::new(PIKO), targets, extra)
    }

    /// As [`Self::run_install`], running the `piko` binary at `program`.
    fn run_install_as(&self, program: &Path, targets: &[&str], extra: &[&str]) -> Output {
        let mut command = Command::new(program);
        command
            .env("LC_ALL", "C")
            .arg("install")
            .arg("--config")
            .arg(self.path("pacman.conf"))
            .arg("--root")
            .arg(self.path("root"))
            .arg("--dbpath")
            .arg(self.path("db"))
            .arg("--hookdir")
            .arg(self.path("hooks"))
            // `install` asks for confirmation before committing. Every test here checks the
            // transaction's outcome, not the prompt, so it opts out. A child inheriting the
            // test harness's own stdin would otherwise hang waiting for an answer nobody is
            // there to give.
            .arg("--noconfirm")
            .stdin(Stdio::null())
            .args(extra)
            .args(targets);
        command.output().unwrap()
    }

    /// Runs `piko update` for `targets`, with the given extra arguments. As [`Self::run_install`],
    /// non-interactive by default.
    ///
    /// `update` refreshes every configured repository before planning, unless `--norefresh` is
    /// in `extra`. A sandbox built with [`Self::new`] carries no `Server`, so it has nowhere to
    /// refresh from. Any test exercising solve or apply logic against a hand-written
    /// [`Self::write_repo`] fixture must therefore pass `--norefresh`.
    fn run_update(&self, targets: &[&str], extra: &[&str]) -> Output {
        let mut command = piko_command();
        command
            .arg("update")
            .arg("--config")
            .arg(self.path("pacman.conf"))
            .arg("--root")
            .arg(self.path("root"))
            .arg("--dbpath")
            .arg(self.path("db"))
            .arg("--hookdir")
            .arg(self.path("hooks"))
            .arg("--noconfirm")
            .stdin(Stdio::null())
            .args(extra)
            .args(targets);
        command.output().unwrap()
    }

    /// Runs `piko install foo`, registering `foo` at `version` in the `test` repository first.
    fn install(&self, version: &str, extra: &[&str]) -> Output {
        self.write_repo(&[("foo", version, &[])]);
        self.run_install(&["foo"], extra)
    }
}

/// Adds the installed package `name`, whose `member` is not UTF-8.
fn write_unreadable_entry(sandbox: &Sandbox, name: &str, member: &str) {
    let entry = sandbox.path(&format!("db/local/{name}-1.0.0-1"));
    std::fs::create_dir(&entry).unwrap();
    let desc = format!("%NAME%\n{name}\n\n%VERSION%\n1.0.0-1\n\n%ARCH%\nany\n\n");
    std::fs::write(entry.join("desc"), desc).unwrap();
    std::fs::write(entry.join("files"), "%FILES%\nusr/\n").unwrap();
    std::fs::write(entry.join(member), b"%NAME%\n\xff\n").unwrap();
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// What piko says when a scriptlet was attempted and did not succeed.
///
/// The exec helper reports its own reason and exits `ExitCode::FAILURE`. So this line reads the
/// same whether the failure was the `chroot` or the `exec` that follows it. It is the evidence
/// that the scriptlet was tried and its failure surfaced, rather than swallowed.
const SCRIPTLET_FAILED: &str = "post_install scriptlet exited with status 1";

const SCRIPT: &str = "\
post_install() {
  echo \"POST_INSTALL $1\"
}
post_upgrade() {
  echo \"POST_UPGRADE $1 $2\"
}
pre_remove() {
  echo \"PRE_REMOVE $1\"
}
";

/// The exec helper is the running program, never the file at its path. Here the install
/// replaces the file piko runs from, before the scriptlet that follows it. The scriptlet must
/// still reach the helper, which then fails closed exactly as
/// `a_scriptlet_that_cannot_enter_the_root_fails_closed` describes. A helper started by its
/// path would find the package's text file there, and could not be started at all.
#[test]
fn a_scriptlet_runs_after_the_install_replaces_the_running_binary() {
    let sandbox = Sandbox::new();
    let running = sandbox.path("root/usr/bin/piko");
    std::fs::create_dir_all(running.parent().unwrap()).unwrap();
    std::fs::copy(PIKO, &running).unwrap();
    write_package_with(
        &sandbox.path("cache"),
        "foo",
        "1.0.0-1",
        Some(SCRIPT),
        &[("usr/bin/piko", "not a program")],
    );
    sandbox.write_repo(&[("foo", "1.0.0-1", &[])]);

    let output = sandbox.run_install_as(&running, &["foo"], &["--overwrite", "*"]);
    let seen = text(&output);

    assert!(output.status.success(), "{seen}");
    assert_eq!(std::fs::read_to_string(&running).unwrap(), "not a program", "{seen}");
    assert!(!seen.contains("could not be started"), "the helper was started by its path:\n{seen}");
    assert!(
        seen.contains(SCRIPTLET_FAILED) || seen.contains("POST_INSTALL 1.0.0-1"),
        "the scriptlet did not reach the helper:\n{seen}"
    );
}

/// The root is a temporary directory holding only the package's own files, so the scriptlet
/// cannot run. It fails at one of two points, and the privileges of whoever runs the suite
/// decide which. `chroot` is refused without `CAP_SYS_CHROOT`. Where `chroot` is granted, the
/// `exec` that follows finds no `/bin/sh` inside the root. Both are the same answer, and
/// `SCRIPTLET_FAILED` is what both spell.
///
/// That is not a gap in coverage. It is the security property, asserted directly. The command
/// must fail closed, and never fall back to running on the host. So everything below checks
/// that piko reached the point of trying, and reported honestly when it could not. It does not
/// check a scriptlet's side effects.
///
/// The chroot path itself is exercised by `chrooted_scriptlets_and_hooks_really_run`, which
/// needs unprivileged user and mount namespaces and is `#[ignore]`d.
#[test]
fn a_scriptlet_that_cannot_enter_the_root_fails_closed() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", Some(SCRIPT));

    let output = sandbox.install("1.0.0-1", &[]);
    let seen = text(&output);

    assert!(output.status.success(), "the install itself should still succeed:\n{seen}");
    assert!(seen.contains(SCRIPTLET_FAILED), "the scriptlet's failure was not reported:\n{seen}");
    assert!(
        seen.contains("could not enter the root") || seen.contains("could not run /bin/sh"),
        "the scriptlet failed for neither of the two reasons the root allows:\n{seen}"
    );
    assert!(
        !seen.contains("POST_INSTALL"),
        "the scriptlet ran outside the chroot, on the host:\n{seen}"
    );
    // libalpm discards a scriptlet's exit status at every call site, and so does piko: the
    // package is installed either way.
    assert!(sandbox.path("root/usr/bin/foo").exists());
}

/// `--noscriptlet` must mean nothing is attempted at all: no staging, no shell, no message.
#[test]
fn noscriptlet_does_not_even_try() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", Some(SCRIPT));

    let seen = text(&sandbox.install("1.0.0-1", &["--noscriptlet"]));

    assert!(!seen.contains("could not enter the root"), "a scriptlet was still attempted:\n{seen}");
    assert!(!seen.contains("POST_INSTALL"), "{seen}");
    assert!(!sandbox.path("root/tmp").exists(), "a staging directory was created anyway");
}

/// A package with no `.INSTALL` must not attempt anything either.
#[test]
fn a_package_without_a_scriptlet_runs_nothing() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);

    let seen = text(&sandbox.install("1.0.0-1", &[]));
    assert!(!seen.contains("could not enter the root"), "{seen}");
    assert!(!sandbox.path("root/tmp").exists(), "a staging directory was created anyway");
}

/// A `PreTransaction` hook with `AbortOnFail` must stop the transaction with nothing written.
///
/// The hook fails because `/bin/false` cannot be reached inside a root that holds neither it
/// nor a `chroot` this process may enter. That is a perfectly good failure for the purpose:
/// what is under test is that the *transaction* stops and leaves no trace.
#[test]
fn abort_on_fail_stops_the_transaction_before_anything_changes() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    sandbox.write_hook(
        "10-abort.hook",
        "[Trigger]\nOperation = Install\nType = Package\nTarget = foo\n\n\
         [Action]\nWhen = PreTransaction\nExec = /bin/false\nAbortOnFail\n",
    );

    let output = sandbox.install("1.0.0-1", &[]);
    let seen = text(&output);

    assert!(!output.status.success(), "the transaction should have been refused:\n{seen}");
    assert!(seen.contains("AbortOnFail"), "{seen}");
    assert!(!sandbox.path("root/usr/bin/foo").exists(), "files were written anyway");
    assert!(
        sandbox.path("db/local/foo-1.0.0-1").symlink_metadata().is_err(),
        "an entry was written"
    );
    // Nothing was applied, so nothing should look interrupted.
    assert!(!sandbox.path("db/piko-journal").exists(), "a journal was left behind");
}

/// A package file named by path is installed from a private copy staged under the cache, and
/// the copy is gone once the command returns. The user's own file is left as it was.
#[test]
fn a_named_package_file_is_installed_from_a_private_copy() {
    let sandbox = Sandbox::new();
    let downloads = tempfile::tempdir().unwrap();
    let named = downloads.path().join("foo-1.0.0-1-x86_64.pkg.tar");
    let bytes = package_tar("foo", "1.0.0-1", None, &[]);
    std::fs::write(&named, &bytes).unwrap();

    let output = sandbox.run_install(&[named.to_str().unwrap()], &[]);
    let seen = text(&output);

    assert!(output.status.success(), "{seen}");
    assert!(sandbox.path("root/usr/bin/foo").exists(), "the named file was not installed:\n{seen}");
    assert_eq!(std::fs::read(&named).unwrap(), bytes, "the user's file was changed");
    let staging_left = std::fs::read_dir(sandbox.path("cache"))
        .unwrap()
        .filter_map(Result::ok)
        .any(|entry| entry.file_name().to_string_lossy().starts_with("piko-staging."));
    assert!(!staging_left, "the staging directory was left in the cache");
}

/// A package file named by path is held to the global `SigLevel` when the configuration sets
/// no `LocalFileSigLevel`, as libalpm holds it (`alpm_option_get_local_file_siglevel`). Under
/// `SigLevel = Required`, an unsigned file is refused and nothing is installed.
#[test]
fn an_unsigned_named_file_is_refused_under_the_inherited_sig_level() {
    let sandbox = Sandbox::new();
    sandbox.write_repo(&[]);
    sandbox.require_signatures();
    let conf = std::fs::read_to_string(sandbox.path("pacman.conf")).unwrap();
    assert!(!conf.contains("FileSigLevel"), "this test needs a configuration with no file level");
    let downloads = tempfile::tempdir().unwrap();
    let named = downloads.path().join("foo-1.0.0-1-x86_64.pkg.tar");
    std::fs::write(&named, package_tar("foo", "1.0.0-1", None, &[])).unwrap();

    let output = sandbox.run_install(&[named.to_str().unwrap()], &[]);
    let seen = text(&output);

    assert!(!output.status.success(), "an unsigned named file was accepted:\n{seen}");
    assert!(seen.contains("it is not signed"), "the refusal did not name the cause:\n{seen}");
    assert!(!sandbox.path("root/usr/bin/foo").exists(), "the file was installed:\n{seen}");
    assert!(!sandbox.path("db/local/foo-1.0.0-1").exists(), "an entry was written:\n{seen}");
}

/// A journal left by an unfinished transaction refuses the next one, names `piko report`, and
/// is left as it was. The refusal comes from the library, which a second frontend shares.
#[test]
fn a_leftover_journal_refuses_the_transaction() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    let journal = format!(
        "piko-journal 1\nroot {}\ndbpath {}\nstep 0 remove bar-1.0-1\nbegin\n",
        sandbox.path("root").display(),
        sandbox.path("db").display()
    );
    std::fs::write(sandbox.path("db/piko-journal"), &journal).unwrap();

    let output = sandbox.install("1.0.0-1", &[]);
    let seen = text(&output);

    assert!(!output.status.success(), "the transaction should have been refused:\n{seen}");
    assert!(seen.contains("records an unfinished transaction"), "{seen}");
    assert!(seen.contains(" report --root "), "{seen}");
    assert!(!sandbox.path("root/usr/bin/foo").exists(), "files were written anyway");
    assert!(!sandbox.path("db/db.lck").exists(), "the lock was left behind");
    assert_eq!(
        std::fs::read_to_string(sandbox.path("db/piko-journal")).unwrap(),
        journal,
        "the journal was changed"
    );
}

/// With `--root` and no `--dbpath`, a mark changes the database inside that root, and the report
/// of an unfinished transaction there reads it too. The refusal names the command that does.
#[test]
fn a_mark_and_a_report_read_the_database_of_their_root() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    assert!(sandbox.install("1.0.0-1", &[]).status.success());
    let dbpath = sandbox.path("root/var/lib/pacman");
    std::fs::create_dir_all(dbpath.parent().unwrap()).unwrap();
    std::fs::rename(sandbox.path("db"), &dbpath).unwrap();
    let run = |command: &str, args: &[&str]| {
        let mut piko = piko_command();
        piko.arg(command).arg("--config").arg(sandbox.path("pacman.conf"));
        piko.arg("--root").arg(sandbox.path("root")).args(args);
        piko.stdin(Stdio::null()).output().unwrap()
    };

    let marked = run("mark", &["--asdeps", "foo"]);
    assert!(marked.status.success(), "{}", text(&marked));
    let desc = std::fs::read_to_string(dbpath.join("local/foo-1.0.0-1/desc")).unwrap();
    assert!(desc.contains("%REASON%\n1\n"), "{desc}");

    let journal = format!(
        "piko-journal 1\nroot {}\ndbpath {}\nstep 0 remove bar-1.0-1\nbegin\n",
        sandbox.path("root").display(),
        dbpath.display()
    );
    std::fs::write(dbpath.join("piko-journal"), journal).unwrap();
    let report = format!(
        "piko --config {} report --root {}",
        sandbox.path("pacman.conf").display(),
        sandbox.path("root").canonicalize().unwrap().display()
    );
    for refused in [run("mark", &["--asdeps", "foo"]), run("remove", &["--noconfirm", "foo"])] {
        assert!(!refused.status.success(), "{}", text(&refused));
        assert!(text(&refused).contains(&report), "{}", text(&refused));
    }
    let seen = text(&run("report", &[]));
    assert!(seen.contains("bar-1.0-1"), "{seen}");
}

/// A journal this build cannot read still records a transaction that did not finish. A
/// transaction must refuse over it, exactly as over a readable one, and leave it in place.
/// `piko report` and `piko history` must report it as there, never as absent.
#[test]
fn a_journal_that_cannot_be_read_refuses_the_transaction() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    let journal = "piko-journal 2\nsomething a newer build wrote\n";
    std::fs::write(sandbox.path("db/piko-journal"), journal).unwrap();

    let output = sandbox.install("1.0.0-1", &[]);
    let seen = text(&output);

    assert!(!output.status.success(), "the transaction should have been refused:\n{seen}");
    assert!(seen.contains("cannot be read"), "{seen}");
    assert!(seen.contains(" report --root "), "{seen}");
    assert!(!sandbox.path("root/usr/bin/foo").exists(), "files were written anyway");
    assert!(
        sandbox.path("db/local/foo-1.0.0-1").symlink_metadata().is_err(),
        "an entry was written"
    );
    assert!(!sandbox.path("db/db.lck").exists(), "the lock was left behind");
    assert_eq!(
        std::fs::read_to_string(sandbox.path("db/piko-journal")).unwrap(),
        journal,
        "the journal was changed"
    );

    let report = piko_command()
        .arg("report")
        .arg("--config")
        .arg(sandbox.path("pacman.conf"))
        .arg("--dbpath")
        .arg(sandbox.path("db"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let seen = text(&report);
    assert!(!report.status.success(), "{seen}");
    assert!(!seen.contains("No unfinished transaction"), "{seen}");
    assert!(seen.contains("its journal cannot be read"), "{seen}");
    assert!(seen.contains("format version \"2\""), "{seen}");

    let history = run_history(&sandbox, &[]);
    let seen = text(&history);
    assert!(seen.contains("its journal cannot be read"), "{seen}");
}

/// A transaction refuses to run without a readable pacman.conf, as pacman does. With no config
/// there is no `SigLevel` to hold a package to and no `HoldPkg` to ask about, and the empty
/// fallbacks would install unverified or remove a held package without asking.
#[test]
fn a_transaction_refuses_a_config_it_cannot_read() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    let installed = sandbox.install("1.0.0-1", &[]);
    assert!(installed.status.success(), "{}", text(&installed));
    let missing = sandbox.path("missing.conf");

    for command in ["remove", "install"] {
        let output = piko_command()
            .arg(command)
            .arg("--config")
            .arg(&missing)
            .arg("--root")
            .arg(sandbox.path("root"))
            .arg("--dbpath")
            .arg(sandbox.path("db"))
            .arg("--hookdir")
            .arg(sandbox.path("hooks"))
            .arg("--noconfirm")
            .arg("foo")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let seen = text(&output);

        assert!(!output.status.success(), "{command} ran without a config:\n{seen}");
        assert!(seen.contains("failed to read"), "{command}: {seen}");
        assert!(sandbox.path("root/usr/bin/foo").exists(), "{command} removed a file");
        assert!(sandbox.path("db/local/foo-1.0.0-1").is_dir(), "{command} changed the entry");
        assert!(!sandbox.path("db/db.lck").exists(), "{command} left the lock behind");
    }
}

/// A lookup the local database answers opens no repository, so it needs no configuration.
#[test]
fn an_installed_package_is_shown_without_a_readable_config() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    let installed = sandbox.install("1.0.0-1", &[]);
    assert!(installed.status.success(), "{}", text(&installed));

    for command in ["info", "files"] {
        let output = piko_command()
            .arg(command)
            .arg("--config")
            .arg(sandbox.path("missing.conf"))
            .arg("--dbpath")
            .arg(sandbox.path("db"))
            .arg("foo")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(output.status.success(), "{command}: {}", text(&output));
        assert!(String::from_utf8_lossy(&output.stdout).contains("foo"), "{command}");
    }
}

/// A refresh that cannot read its configuration synchronizes nothing, and records nothing.
#[test]
fn a_refresh_without_a_readable_config_writes_no_log_line() {
    let sandbox = Sandbox::new();
    let log = sandbox.path("refresh.log");

    let output = piko_command()
        .arg("refresh")
        .arg("--config")
        .arg(sandbox.path("missing.conf"))
        .arg("--dbpath")
        .arg(sandbox.path("db"))
        .arg("--logfile")
        .arg(&log)
        .stdin(Stdio::null())
        .output()
        .unwrap();

    assert!(!output.status.success(), "{}", text(&output));
    assert!(text(&output).contains("failed to read"), "{}", text(&output));
    assert!(!log.exists(), "{}", std::fs::read_to_string(&log).unwrap_or_default());
}

/// Without `AbortOnFail`, the same failing hook must not stop anything.
#[test]
fn a_failing_hook_without_abort_on_fail_is_only_a_warning() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    sandbox.write_hook(
        "10-noisy.hook",
        "[Trigger]\nOperation = Install\nType = Package\nTarget = foo\n\n\
         [Action]\nWhen = PreTransaction\nExec = /bin/false\n",
    );

    let output = sandbox.install("1.0.0-1", &[]);
    let seen = text(&output);

    assert!(output.status.success(), "{seen}");
    assert!(seen.contains("10-noisy.hook"), "the failure was not reported at all:\n{seen}");
    assert!(sandbox.path("root/usr/bin/foo").exists());
}

/// A hook whose `Depends` nothing satisfies is skipped, and says so.
#[test]
fn an_unsatisfied_hook_dependency_skips_the_hook() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    sandbox.write_hook(
        "10-needs.hook",
        "[Trigger]\nOperation = Install\nType = Package\nTarget = foo\n\n\
         [Action]\nWhen = PostTransaction\nDepends = definitely-not-installed\n\
         Exec = /bin/false\nAbortOnFail\n",
    );

    let output = sandbox.install("1.0.0-1", &[]);
    let seen = text(&output);

    assert!(output.status.success(), "{seen}");
    assert!(seen.contains("nothing installed satisfies definitely-not-installed"), "{seen}");
}

/// An `AbortOnFail` refusal must name its cause, even when the hook printed nothing.
///
/// A hook that never ran has no output to show. The refusal is then the only place the cause
/// can appear. The report that carries the ordinary warning is not returned when the commit
/// fails.
#[test]
fn an_abort_on_fail_refusal_names_a_cause_the_hook_never_printed() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    sandbox.write_hook(
        "00-abort.hook",
        "[Trigger]\nOperation = Install\nType = Package\nTarget = *\n\n\
         [Action]\nDescription = Creating a snapshot...\nWhen = PreTransaction\n\
         Depends = definitely-not-installed\nExec = /bin/true\nAbortOnFail\n",
    );

    let output = sandbox.install("1.0.0-1", &[]);
    let seen = text(&output);

    assert!(!output.status.success(), "the transaction should have been refused:\n{seen}");
    assert!(seen.contains("AbortOnFail"), "{seen}");
    assert!(
        seen.contains("nothing installed satisfies definitely-not-installed"),
        "the refusal did not say why the hook failed:\n{seen}"
    );
    assert!(!sandbox.path("root/usr/bin/foo").exists(), "files were written anyway");
}

/// A hook whose trigger does not match must not run at all.
#[test]
fn a_hook_for_another_package_does_not_run() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    sandbox.write_hook(
        "10-other.hook",
        "[Trigger]\nOperation = Install\nType = Package\nTarget = something-else\n\n\
         [Action]\nDescription = Should not appear\nWhen = PostTransaction\n\
         Exec = /bin/false\nAbortOnFail\n",
    );

    let output = sandbox.install("1.0.0-1", &[]);
    let seen = text(&output);

    assert!(output.status.success(), "{seen}");
    assert!(!seen.contains("Should not appear"), "an unmatched hook ran:\n{seen}");
}

/// An unparseable hook file refuses the transaction before anything changes. The file can
/// hold a hook that must run first, and libalpm refuses for the same reason (`hook.c:625`).
#[test]
fn a_broken_hook_file_refuses_the_transaction() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    sandbox.write_hook("10-broken.hook", "[Nonsense]\nWhat = ever\n");

    let output = sandbox.install("1.0.0-1", &[]);
    let seen = text(&output);

    assert!(!output.status.success(), "{seen}");
    assert!(seen.contains("10-broken.hook"), "{seen}");
    assert!(seen.contains("nothing was changed"), "{seen}");
    assert!(!sandbox.path("root/usr/bin/foo").exists(), "the package was installed anyway");
}

/// A hook file the transaction itself deletes must not run afterwards.
///
/// This is the whole reason a removal on Arch does not call binaries it just deleted. Arch ships
/// each hook in the same package as the program it runs. 31 of this machine's 46 hooks name an
/// `Exec` their own package owns, and only 8 declare a `Depends`. So `Depends` is not what
/// protects them. libalpm reads the hook directories inside `_alpm_hook_run` (`hook.c:536`),
/// called once before the transaction and once after (`trans.c:202`, `trans.c:238`). So the
/// `PostTransaction` pass simply never finds the file.
///
/// The two halves are asserted together on purpose. Without the `PreTransaction` hook running,
/// the absence of the `PostTransaction` one would prove nothing. A trigger that never matched
/// looks exactly the same.
#[test]
fn a_hook_the_removal_deletes_does_not_run_afterwards() {
    let sandbox = Sandbox::new();
    let hook = |when: &str| {
        format!(
            "[Trigger]\nOperation = Remove\nType = Package\nTarget = foo\n\n\
             [Action]\nWhen = {when}\nExec = /bin/true\n"
        )
    };
    let pre = hook("PreTransaction");
    let post = hook("PostTransaction");
    write_package_with(
        &sandbox.path("cache"),
        "foo",
        "1.0.0-1",
        None,
        &[("hooks/10-pre.hook", pre.as_str()), ("hooks/20-post.hook", post.as_str())],
    );
    sandbox.write_repo(&[("foo", "1.0.0-1", &[])]);

    // The hook directory is inside the root here, matching the real layout. With pacman's own
    // root of `/`, `/usr/share/libalpm/hooks` is both a host path and a path packages write to.
    let hookdir = sandbox.path("root/hooks");
    let piko = |subcommand: &str| {
        let mut command = piko_command();
        command
            .arg(subcommand)
            .arg("--config")
            .arg(sandbox.path("pacman.conf"))
            .arg("--root")
            .arg(sandbox.path("root"))
            .arg("--dbpath")
            .arg(sandbox.path("db"))
            .arg("--hookdir")
            .arg(&hookdir)
            .arg("--noconfirm")
            .stdin(Stdio::null());
        command.arg("foo");
        command.output().unwrap()
    };

    let installed = piko("install");
    assert!(installed.status.success(), "{}", text(&installed));
    assert!(hookdir.join("20-post.hook").exists(), "the fixture shipped no hook");

    let output = piko("remove");
    let seen = text(&output);
    assert!(output.status.success(), "{seen}");

    // Both hooks fail, because `/bin/true` cannot be reached inside this root, so each one
    // that runs names itself in a warning. That is the signal both assertions read.
    assert!(
        seen.contains("10-pre.hook"),
        "the PreTransaction hook did not run, so the trigger proves nothing:\n{seen}"
    );
    assert!(
        !seen.contains("20-post.hook"),
        "a hook whose file the removal deleted ran anyway:\n{seen}"
    );
    assert!(
        !hookdir.join("20-post.hook").exists(),
        "the removal left the hook file behind, so nothing was under test"
    );
}

/// An install of a newer version must leave exactly one entry.
///
/// An upgrade must remove the entry installed under this name, whatever its version.
/// Matching on name *and* version leaves `foo-1.0.0-1` and `foo-2.0.0-1` side by side after an
/// upgrade. The reader then finds two entries for one name and keeps the older one. The database
/// reports a version that is not on disk.
#[test]
fn upgrading_replaces_the_entry_rather_than_adding_one() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    write_package(&sandbox.path("cache"), "2.0.0-1", None);

    assert!(sandbox.install("1.0.0-1", &[]).status.success());
    // No `--overwrite`. A package upgrading itself owns the files it is replacing, and conflict
    // detection recognizes that. Passing it here would hide a regression in exactly that rule.
    let output = sandbox.install("2.0.0-1", &[]);
    assert!(output.status.success(), "{}", text(&output));

    let entries: Vec<String> = std::fs::read_dir(sandbox.path("db/local"))
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("foo-"))
        .collect();
    assert_eq!(entries, ["foo-2.0.0-1"], "the old entry survived the upgrade");
}

/// An upgrade must take the old version's files with it: the fake remove transaction.
///
/// libalpm runs `_alpm_remove_single_package(handle, oldpkg, newpkg, 0, 0)` (`add.c:508`)
/// before extracting. Without that run, a package that drops a file between versions leaves it
/// on disk owned by nobody. The entry that named it has just been replaced.
///
/// The two halves are asserted together on purpose. Deleting the dropped file is only correct
/// if everything both versions ship survives, holding the new content. A removal that ran after
/// extraction instead of before would pass the first assertion and fail the second.
#[test]
fn upgrading_deletes_a_file_the_new_version_drops() {
    let sandbox = Sandbox::new();
    write_package_with(
        &sandbox.path("cache"),
        "foo",
        "1.0.0-1",
        None,
        &[("usr/share/foo/dropped", "1.0.0-1")],
    );
    write_package(&sandbox.path("cache"), "2.0.0-1", None);

    assert!(sandbox.install("1.0.0-1", &[]).status.success());
    assert!(sandbox.path("root/usr/share/foo/dropped").exists(), "the fixture shipped nothing");

    let output = sandbox.install("2.0.0-1", &[]);
    assert!(output.status.success(), "{}", text(&output));

    assert!(
        !sandbox.path("root/usr/share/foo/dropped").exists(),
        "the dropped file was orphaned on disk:\n{}",
        text(&output)
    );
    // The directory the new version does not ship goes with it too, once it is empty.
    assert!(!sandbox.path("root/usr/share/foo").exists(), "the emptied directory stayed");
    // The shared file is still there, with the new content rather than a hole.
    assert_eq!(std::fs::read(sandbox.path("root/usr/bin/foo")).unwrap(), b"2.0.0-1");
    assert!(sandbox.path("root/usr/bin").is_dir(), "a shared directory was destroyed");

    // The entry agrees with the disk: nothing it claims is missing.
    let files = std::fs::read_to_string(sandbox.path("db/local/foo-2.0.0-1/files")).unwrap();
    assert!(!files.contains("dropped"), "{files}");
    for line in files.lines().filter(|line| line.starts_with("usr/")) {
        let path = sandbox.path("root").join(line.trim_end_matches('/'));
        assert!(path.symlink_metadata().is_ok(), "the entry claims a missing {line}");
    }
}

/// `piko install <name>` must resolve through the repository and pull in a dependency. It
/// records the named target as `Explicit` and the pulled-in package as `Depend`. This is what
/// turns `install` from "extract this file" into "`piko plan` as a transaction".
#[test]
fn installing_by_name_pulls_in_its_dependency() {
    let sandbox = Sandbox::new();
    write_package_depending_on(&sandbox.path("cache"), "foo", "1.0.0-1", &["bar"]);
    write_package_with(&sandbox.path("cache"), "bar", "1.0.0-1", None, &[]);
    sandbox.write_repo(&[("foo", "1.0.0-1", &["bar"]), ("bar", "1.0.0-1", &[])]);

    let output = sandbox.run_install(&["foo"], &[]);
    let seen = text(&output);
    assert!(output.status.success(), "{seen}");

    // The plan is shown before anything is committed: both packages, and the step count.
    assert!(seen.contains("install   foo"), "the plan did not list foo:\n{seen}");
    assert!(seen.contains("install   bar"), "the plan did not list bar:\n{seen}");
    assert!(seen.contains("2 to install"), "the plan was not shown before committing:\n{seen}");

    assert!(sandbox.path("root/usr/bin/foo").exists(), "the named target was not installed");
    assert!(sandbox.path("root/usr/bin/bar").exists(), "the dependency was not pulled in");

    let foo_desc = std::fs::read_to_string(sandbox.path("db/local/foo-1.0.0-1/desc")).unwrap();
    assert!(!foo_desc.contains("%REASON%"), "the named target was not explicit:\n{foo_desc}");
    let bar_desc = std::fs::read_to_string(sandbox.path("db/local/bar-1.0.0-1/desc")).unwrap();
    assert!(
        bar_desc.contains("%REASON%\n1"),
        "the dependency was not recorded as one:\n{bar_desc}"
    );
}

/// A force-removed dependency must not make every later transaction plan its dependents away.
///
/// This runs the real binary. `foo` depends on `bar`, `bar` is taken out with `--nodeps`
/// (pacman's `-Rdd`), and something unrelated is installed afterwards. `alpm_checkdeps` raises
/// a dependency of an installed package only when the transaction itself breaks it
/// (`deps.c:369`). So the plan must not touch `foo`, and must not reinstall `bar` to repair
/// the dependency either.
#[test]
fn a_force_removed_dependency_does_not_take_its_dependents_with_it() {
    let sandbox = Sandbox::new();
    write_package_depending_on(&sandbox.path("cache"), "foo", "1.0.0-1", &["bar"]);
    write_package_with(&sandbox.path("cache"), "bar", "1.0.0-1", None, &[]);
    write_package_with(&sandbox.path("cache"), "baz", "1.0.0-1", None, &[]);
    write_package_with(&sandbox.path("cache"), "qux", "1.0.0-1", None, &[]);
    sandbox.write_repo(&[
        ("foo", "1.0.0-1", &["bar"]),
        ("bar", "1.0.0-1", &[]),
        ("baz", "1.0.0-1", &[]),
    ]);
    assert!(sandbox.run_install(&["foo"], &[]).status.success());

    let removed = sandbox.run_remove(&["bar"], &["--nodeps", "--noconfirm"], None);
    assert!(removed.status.success(), "--nodeps did not remove bar:\n{}", text(&removed));
    assert!(!sandbox.path("root/usr/bin/bar").exists(), "bar survived the forced removal");

    // First, with `bar` still in the repository. An available satisfier is not a reason to
    // repair the dependency. pacman leaves it unmet, and so does piko.
    let output = sandbox.run_install(&["baz"], &[]);
    let seen = text(&output);
    assert!(output.status.success(), "{seen}");
    assert!(seen.contains("1 to install"), "the plan was more than the named target:\n{seen}");
    assert!(!sandbox.path("root/usr/bin/bar").exists(), "the broken dependency was repaired");
    assert!(!seen.contains(BROKEN_WARNING), "install was asked about baz, not foo:\n{seen}");

    // Then with `bar` gone from the repository too: no repository can supply the dependency, so the
    // clause would have no satisfier at all.
    sandbox.write_repo(&[("foo", "1.0.0-1", &["bar"]), ("qux", "1.0.0-1", &[])]);
    let output = sandbox.run_install(&["qux"], &[]);
    let seen = text(&output);
    assert!(output.status.success(), "{seen}");

    assert!(!seen.contains("remove    foo"), "foo was planned away over a broken dep:\n{seen}");
    assert!(seen.contains("1 to install"), "the plan was more than the named target:\n{seen}");
    assert!(sandbox.path("db/local/foo-1.0.0-1").exists(), "foo's entry was removed");
    assert!(sandbox.path("root/usr/bin/foo").exists(), "foo's files were removed");
}

/// The line `piko update` prints for a dependency nothing installed answers.
const BROKEN_WARNING: &str = "Warning: foo requires bar, which nothing installed provides";

/// Only `piko update` reports a dependency that was broken before it ran.
///
/// `update` decides something about every installed package, so pre-existing state of an
/// untouched one is its business. `install` and `remove` were asked about their targets. pacman
/// reports this at no point at all, so the choice of command is piko's own.
#[test]
fn only_a_sysupgrade_reports_a_dependency_broken_before_it_ran() {
    let sandbox = Sandbox::new();
    write_package_depending_on(&sandbox.path("cache"), "foo", "1.0.0-1", &["bar"]);
    write_package_with(&sandbox.path("cache"), "bar", "1.0.0-1", None, &[]);
    write_package_with(&sandbox.path("cache"), "baz", "1.0.0-1", None, &[]);
    sandbox.write_repo(&[
        ("foo", "1.0.0-1", &["bar"]),
        ("bar", "1.0.0-1", &[]),
        ("baz", "1.0.0-1", &[]),
    ]);
    assert!(sandbox.run_install(&["foo"], &[]).status.success());
    assert!(sandbox.run_remove(&["bar"], &["--nodeps", "--noconfirm"], None).status.success());

    // `bar` leaves the repository too, so no transaction can answer `foo`'s dependency.
    sandbox.write_repo(&[("foo", "1.0.0-1", &["bar"]), ("baz", "1.0.0-1", &[])]);

    let installing = text(&sandbox.run_install(&["baz"], &[]));
    assert!(!installing.contains(BROKEN_WARNING), "install must stay quiet:\n{installing}");

    let removing = text(&sandbox.run_remove(&["baz"], &["--noconfirm"], None));
    assert!(!removing.contains(BROKEN_WARNING), "remove must stay quiet:\n{removing}");

    // No `Server` is configured in this sandbox, so the refresh a real `update` runs first has
    // nowhere to go.
    let updating = text(&sandbox.run_update(&[], &["--norefresh"]));
    assert!(updating.contains(BROKEN_WARNING), "update must report it:\n{updating}");
}

/// `--asdeps` must apply to the named target too, not only to what it pulls in.
#[test]
fn asdeps_downgrades_the_named_target_as_well() {
    let sandbox = Sandbox::new();
    write_package_with(&sandbox.path("cache"), "foo", "1.0.0-1", None, &[]);
    sandbox.write_repo(&[("foo", "1.0.0-1", &[])]);

    let output = sandbox.run_install(&["foo"], &["--asdeps"]);
    assert!(output.status.success(), "{}", text(&output));

    let desc = std::fs::read_to_string(sandbox.path("db/local/foo-1.0.0-1/desc")).unwrap();
    assert!(desc.contains("%REASON%\n1"), "--asdeps did not apply to the named target:\n{desc}");
}

/// Without `--noconfirm`, `install` must show the plan and wait for an answer. Declining it
/// must leave the system exactly as it was, and fail, as pacman does.
#[test]
fn declining_the_install_prompt_changes_nothing() {
    let sandbox = Sandbox::new();
    write_package_with(&sandbox.path("cache"), "foo", "1.0.0-1", None, &[]);
    sandbox.write_repo(&[("foo", "1.0.0-1", &[])]);

    let mut child = piko_command()
        .arg("install")
        .arg("--config")
        .arg(sandbox.path("pacman.conf"))
        .arg("--root")
        .arg(sandbox.path("root"))
        .arg("--dbpath")
        .arg(sandbox.path("db"))
        .arg("foo")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(&mut child.stdin.take().unwrap(), b"n\n").unwrap();
    let output = child.wait_with_output().unwrap();
    let seen = text(&output);

    assert_eq!(output.status.code(), Some(1), "{seen}");
    assert!(seen.contains("install   foo"), "the plan was not shown before asking:\n{seen}");
    assert!(seen.contains("Proceed with installation?"), "no prompt was shown:\n{seen}");
    assert!(!sandbox.path("root/usr/bin/foo").exists(), "the package was installed anyway");
    assert!(
        std::fs::read_dir(sandbox.path("db/local")).unwrap().count() == 1,
        "an entry was written despite declining"
    );
}

/// `remove` shows the same kind of plan `install` does, and a declined answer removes nothing.
#[test]
fn declining_the_remove_prompt_changes_nothing() {
    let sandbox = Sandbox::new();
    write_package_with(&sandbox.path("cache"), "foo", "1.0.0-1", None, &[]);
    assert!(sandbox.install("1.0.0-1", &[]).status.success());

    let mut child = piko_command()
        .arg("remove")
        .arg("--config")
        .arg(sandbox.path("pacman.conf"))
        .arg("--root")
        .arg(sandbox.path("root"))
        .arg("--dbpath")
        .arg(sandbox.path("db"))
        .arg("foo")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(&mut child.stdin.take().unwrap(), b"n\n").unwrap();
    let output = child.wait_with_output().unwrap();
    let seen = text(&output);

    assert_eq!(output.status.code(), Some(1), "{seen}");
    assert!(seen.contains("remove    foo"), "the plan was not shown before asking:\n{seen}");
    assert!(seen.contains("Do you want to remove these packages?"), "no prompt was shown:\n{seen}");
    assert!(sandbox.path("root/usr/bin/foo").exists(), "the package was removed anyway");
}

/// `HoldPkg` stops an unattended removal, because its prompt defaults to no.
///
/// This is the one place `--noconfirm` does not mean "assume yes". pacman's `question` returns
/// its preset under `noconfirm` (`util.c:1737`), and the `HoldPkg` guard uses `noyes`, whose
/// preset is 0 (`remove.c:143`). A script that removes a held package by accident is exactly
/// what the directive exists to prevent. So the flag must not be an escape hatch from it.
#[test]
fn holdpkg_refuses_an_unattended_removal() {
    let sandbox = Sandbox::new();
    write_package_with(&sandbox.path("cache"), "foo", "1.0.0-1", None, &[]);
    assert!(sandbox.install("1.0.0-1", &[]).status.success());
    sandbox.set_hold_pkg("foo");

    let output = sandbox.run_remove(&["foo"], &["--noconfirm"], None);
    let seen = text(&output);

    assert!(!output.status.success(), "a held package was removed unattended:\n{seen}");
    assert!(
        seen.contains("foo is protected by the HoldPkg directive"),
        "the refusal did not name the held package:\n{seen}"
    );
    assert!(
        sandbox.path("root/usr/bin/foo").exists(),
        "the package was removed despite the refusal"
    );
}

/// `HoldPkg` is a prompt, not a veto: an explicit `y` goes through.
///
/// The answer is `y\ny\n` because two questions come in a row. First the guard's, then the
/// ordinary "Do you want to remove these packages?". Their order is asserted rather than
/// assumed. pacman warns and asks about `HoldPkg` before displaying the target list
/// (`remove.c:133-145`, above `display_targets`). So the warning is not buried under a plan.
#[test]
fn holdpkg_asks_and_an_explicit_yes_removes_the_package() {
    let sandbox = Sandbox::new();
    write_package_with(&sandbox.path("cache"), "foo", "1.0.0-1", None, &[]);
    assert!(sandbox.install("1.0.0-1", &[]).status.success());
    sandbox.set_hold_pkg("foo");

    let output = sandbox.run_remove(&["foo"], &[], Some("y\ny\n"));
    let seen = text(&output);

    assert!(output.status.success(), "{seen}");
    assert!(
        seen.contains("HoldPkg was found in target list"),
        "no HoldPkg question was asked:\n{seen}"
    );
    let guard = seen.find("HoldPkg was found in target list").unwrap();
    let plan = seen.find("remove    foo").unwrap();
    assert!(guard < plan, "the guard was asked after the plan was shown:\n{seen}");
    assert!(
        !sandbox.path("root/usr/bin/foo").exists(),
        "an accepted removal did not happen:\n{seen}"
    );
}

/// A bare Enter at the guard answers no, unlike every other prompt piko shows.
///
/// The two presets are the whole difference between pacman's `yesno` and `noyes`. A shared
/// prompt helper that ignored the default would pass the accept case above and still be wrong
/// here.
#[test]
fn holdpkg_defaults_to_no_on_a_bare_enter() {
    let sandbox = Sandbox::new();
    write_package_with(&sandbox.path("cache"), "foo", "1.0.0-1", None, &[]);
    assert!(sandbox.install("1.0.0-1", &[]).status.success());
    sandbox.set_hold_pkg("foo");

    let output = sandbox.run_remove(&["foo"], &[], Some("\n"));
    let seen = text(&output);

    assert!(!output.status.success(), "an empty answer accepted:\n{seen}");
    assert!(sandbox.path("root/usr/bin/foo").exists(), "the package was removed on a bare Enter");
}

/// A `HoldPkg` list that does not cover the target changes nothing.
///
/// The guard must stay silent, not merely harmless. An extra question on every unrelated
/// removal would train users to answer it without reading.
#[test]
fn holdpkg_is_silent_for_a_package_it_does_not_name() {
    let sandbox = Sandbox::new();
    write_package_with(&sandbox.path("cache"), "foo", "1.0.0-1", None, &[]);
    assert!(sandbox.install("1.0.0-1", &[]).status.success());
    sandbox.set_hold_pkg("glibc pacman");

    let output = sandbox.run_remove(&["foo"], &["--noconfirm"], None);
    let seen = text(&output);

    assert!(output.status.success(), "{seen}");
    assert!(
        !seen.contains("HoldPkg"),
        "the guard spoke up for a package it does not hold:\n{seen}"
    );
    assert!(!sandbox.path("root/usr/bin/foo").exists(), "the removal did not happen:\n{seen}");
}

/// `--nodeps` is not an exemption. pacman's guard sits in `pacman_remove` above everything the
/// flags select, so `-Rdd` is checked exactly like `-Rcs`.
///
/// Worth its own test because the `--nodeps` path in `cmd::txn` skips the planner entirely and
/// builds its name list separately. That is the one place the guard could have been left out
/// without any other test noticing.
#[test]
fn holdpkg_applies_to_the_nodeps_path_too() {
    let sandbox = Sandbox::new();
    write_package_with(&sandbox.path("cache"), "foo", "1.0.0-1", None, &[]);
    assert!(sandbox.install("1.0.0-1", &[]).status.success());
    sandbox.set_hold_pkg("foo");

    let output = sandbox.run_remove(&["foo"], &["--nodeps", "--noconfirm"], None);
    let seen = text(&output);

    assert!(!output.status.success(), "--nodeps walked past the HoldPkg guard:\n{seen}");
    assert!(
        sandbox.path("root/usr/bin/foo").exists(),
        "the package was removed despite being held"
    );
}

/// `--downgrade` is the only thing that lets `update` move a package backwards.
///
/// Without it, a repository offering an older build than the one installed is not an upgrade,
/// and `update` has nothing to do. That is also what makes this the honest test of the flag.
/// The same sandbox answers differently with and without it. A `--downgrade` that stopped
/// reaching `InstallOptions::sysupgrade` would leave the second half reporting "nothing to do".
/// It would not silently do the right thing anyway.
///
/// Pinned because `install` and `update` share one dispatch helper (`main::sync`), and
/// `sysupgrade` is one of the fields that tell the two subcommands apart.
#[test]
fn update_downgrade_moves_a_package_backwards_and_nothing_else_does() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "2.0.0-1", None);
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    assert!(sandbox.install("2.0.0-1", &[]).status.success());

    // The repository now carries only the older build, as a mirror rolled back would.
    sandbox.write_repo(&[("foo", "1.0.0-1", &[])]);

    let output = sandbox.run_update(&[], &["--norefresh"]);
    let seen = text(&output);
    assert!(output.status.success(), "{seen}");
    assert!(
        seen.contains("Nothing to do"),
        "a plain update downgraded, or failed instead of reporting nothing to do:\n{seen}"
    );

    let output = sandbox.run_update(&[], &["--norefresh", "--downgrade"]);
    let seen = text(&output);
    assert!(output.status.success(), "{seen}");

    let entries: Vec<String> = std::fs::read_dir(sandbox.path("db/local"))
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("foo-"))
        .collect();
    assert_eq!(entries, ["foo-1.0.0-1"], "--downgrade did not downgrade:\n{seen}");
}

/// A system already at the newest available version has nothing to do. `update` must say so,
/// rather than show an empty plan and ask about it.
#[test]
fn update_with_nothing_pending_reports_it() {
    let sandbox = Sandbox::new();
    write_package_with(&sandbox.path("cache"), "foo", "1.0.0-1", None, &[]);
    sandbox.write_repo(&[("foo", "1.0.0-1", &[])]);
    assert!(sandbox.run_install(&["foo"], &[]).status.success());

    let output = sandbox.run_update(&[], &["--norefresh"]);
    let seen = text(&output);
    assert!(output.status.success(), "{seen}");
    assert!(seen.contains("Nothing to do"), "{seen}");
}

/// A cached package whose `.PKGINFO` does not declare what its repository `desc` says is
/// refused before anything is written, as pacman refuses it. Here the `desc` says `foo` needs
/// `bar`, and the archive declares no dependency.
#[test]
fn a_package_that_contradicts_its_repository_entry_is_refused() {
    let sandbox = Sandbox::new();
    write_package_with(&sandbox.path("cache"), "foo", "1.0.0-1", None, &[]);
    write_package_with(&sandbox.path("cache"), "bar", "1.0.0-1", None, &[]);
    sandbox.write_repo(&[("foo", "1.0.0-1", &["bar"]), ("bar", "1.0.0-1", &[])]);

    let output = sandbox.run_install(&["foo"], &[]);
    let seen = text(&output);

    assert!(!output.status.success(), "the install should have been refused:\n{seen}");
    assert!(seen.contains("does not match the plan for foo 1.0.0-1: depend differ"), "{seen}");
    assert!(
        !sandbox.path("cache/foo-1.0.0-1-x86_64.pkg.tar").exists(),
        "the refused file stayed in the cache:\n{seen}"
    );
    assert!(!sandbox.path("root/usr/bin/foo").exists(), "files were written anyway");
    assert!(!sandbox.path("root/usr/bin/bar").exists(), "files were written anyway");
}

/// A cached package whose bytes are not the ones its repository publishes in `%SHA256SUM%` is
/// refused and removed from the cache, although its name, version and `.PKGINFO` all match.
/// The sandbox checks no signature, as `SigLevel = Never`: pacman compares the checksum
/// anyway.
#[test]
fn a_package_whose_checksum_differs_from_its_repository_is_refused() {
    let sandbox = Sandbox::new();
    write_package_with(&sandbox.path("cache"), "foo", "1.0.0-1", None, &[]);
    sandbox.write_repo(&[("foo", "1.0.0-1", &[])]);
    // Same package, other payload: what a damaged download or a substituted build looks like.
    write_package_with(&sandbox.path("cache"), "foo", "1.0.0-1", None, &[("usr/share/x", "y")]);

    let output = sandbox.run_install(&["foo"], &[]);
    let seen = text(&output);

    assert!(!output.status.success(), "the install should have been refused:\n{seen}");
    assert!(seen.contains("but the repository database publishes"), "{seen}");
    assert!(
        !sandbox.path("cache/foo-1.0.0-1-x86_64.pkg.tar").exists(),
        "the refused file stayed in the cache:\n{seen}"
    );
    assert!(!sandbox.path("root/usr/bin/foo").exists(), "files were written anyway");
}

/// `--downloadonly` compares the checksum as an install does, and removes the file it refuses.
#[test]
fn download_only_refuses_a_package_whose_checksum_differs() {
    let sandbox = Sandbox::new();
    write_package_with(&sandbox.path("cache"), "foo", "1.0.0-1", None, &[]);
    sandbox.write_repo(&[("foo", "1.0.0-1", &[])]);
    write_package_with(&sandbox.path("cache"), "foo", "1.0.0-1", None, &[("usr/share/x", "y")]);

    let output = sandbox.run_install(&["foo"], &["--downloadonly"]);
    let seen = text(&output);

    assert!(!output.status.success(), "the download should have been refused:\n{seen}");
    assert!(seen.contains("but the repository database publishes"), "{seen}");
    assert!(
        !sandbox.path("cache/foo-1.0.0-1-x86_64.pkg.tar").exists(),
        "the refused file stayed in the cache:\n{seen}"
    );
}

/// `update` must apply a `%REPLACES%` pair: install the replacement and remove what it
/// replaces, both shown in the plan before anything happens.
#[test]
fn update_applies_a_replaces_pair() {
    let sandbox = Sandbox::new();
    write_package_with(&sandbox.path("cache"), "old", "1.0.0-1", None, &[]);
    sandbox.write_repo(&[("old", "1.0.0-1", &[])]);
    assert!(sandbox.run_install(&["old"], &[]).status.success());

    // The repository no longer offers `old` at all, only `new`, which replaces it.
    write_package_with_relations(&sandbox.path("cache"), "new", "1.0.0-1", &["old"], &[]);
    sandbox.write_repo_with_relations(&[("new", "1.0.0-1", &[], &["old"], &[])]);

    let output = sandbox.run_update(&[], &["--norefresh"]);
    let seen = text(&output);
    assert!(output.status.success(), "{seen}");

    assert!(seen.contains("install   new"), "the replacement was not planned:\n{seen}");
    assert!(seen.contains("remove    old"), "the replaced package was not planned:\n{seen}");

    assert!(sandbox.path("root/usr/bin/new").exists(), "the replacement was not installed");
    assert!(!sandbox.path("root/usr/bin/old").exists(), "the replaced package survived");
    assert!(
        sandbox.path("db/local/old-1.0.0-1").symlink_metadata().is_err(),
        "the old entry survived"
    );
}

/// `update` must take away a package the new version of something else conflicts with. This is
/// the same relax-and-retry the solver already applies to `install`, now exercised through a
/// real upgrade rather than a fresh install.
#[test]
fn update_removes_a_conflicting_package() {
    let sandbox = Sandbox::new();
    write_package_with(&sandbox.path("cache"), "bar", "1.0.0-1", None, &[]);
    sandbox.write_repo(&[("bar", "1.0.0-1", &[])]);
    assert!(sandbox.run_install(&["bar"], &[]).status.success());

    write_package_with(&sandbox.path("cache"), "foo", "1.0.0-1", None, &[]);
    sandbox.write_repo(&[("foo", "1.0.0-1", &[])]);
    assert!(sandbox.run_install(&["foo"], &[]).status.success());

    // The next `foo` version conflicts with the already-installed `bar`.
    write_package_with_relations(&sandbox.path("cache"), "foo", "2.0.0-1", &[], &["bar"]);
    sandbox.write_repo_with_relations(&[("foo", "2.0.0-1", &[], &[], &["bar"])]);

    let output = sandbox.run_update(&[], &["--norefresh"]);
    let seen = text(&output);
    assert!(output.status.success(), "{seen}");

    assert!(seen.contains("upgrade   foo"), "the upgrade was not planned:\n{seen}");
    assert!(seen.contains("remove    bar"), "the conflicting package was not planned:\n{seen}");

    assert_eq!(std::fs::read(sandbox.path("root/usr/bin/foo")).unwrap(), b"2.0.0-1");
    assert!(!sandbox.path("root/usr/bin/bar").exists(), "the conflicting package survived");
    assert!(
        sandbox.path("db/local/bar-1.0.0-1").symlink_metadata().is_err(),
        "the old entry survived"
    );
}

/// `update` refreshes every configured repository before planning, `pacman -Syu`. The sandbox's
/// `[test]` repository is never written to disk directly, since nothing calls
/// [`Sandbox::write_repo`]. So the only way `db/sync/test.db` can exist afterwards is if
/// `update` downloaded it itself.
#[test]
fn update_refreshes_repositories_by_default() {
    let body = piko_db::fixture::gzip_tar(&[(
        "foo-1.0.0-1/desc",
        repo_desc("foo", "1.0.0-1", &[], &Published::of(b"")).as_bytes(),
    )]);
    let sandbox = Sandbox::with_server(&serve_once(body));

    let output = sandbox.run_update(&[], &[]);
    let seen = text(&output);
    assert!(output.status.success(), "{seen}");
    assert!(seen.contains("Nothing to do"), "{seen}");
    assert!(
        sandbox.path("db/sync/test.db").exists(),
        "update did not refresh the database:\n{seen}"
    );
    assert!(!sandbox.path("db/db.lck").exists(), "the lock was left behind");
}

/// A mirror on this machine is asked directly, whatever proxy the environment names. A proxy on
/// another machine would look for the mirror on its own loopback.
#[test]
fn a_loopback_mirror_is_asked_without_the_proxy() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dead = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let body = piko_db::fixture::gzip_tar(&[(
        "foo-1.0.0-1/desc",
        repo_desc("foo", "1.0.0-1", &[], &Published::of(b"")).as_bytes(),
    )]);
    let sandbox = Sandbox::with_server(&serve_once(body));

    let output = piko_command()
        .arg("refresh")
        .arg("--config")
        .arg(sandbox.path("pacman.conf"))
        .arg("--dbpath")
        .arg(sandbox.path("db"))
        .env("ALL_PROXY", &dead)
        .env("http_proxy", &dead)
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .stdin(Stdio::null())
        .output()
        .unwrap();

    assert!(output.status.success(), "{}", text(&output));
    assert!(sandbox.path("db/sync/test.db").exists(), "{}", text(&output));
}

/// The refresh takes `db.lck`, as libalpm's `alpm_db_update` does, so a held lock stops it
/// before any download. `Server` points at a port with nothing listening. So a refresh that
/// ignored the lock would fail on the connection instead, with a different message.
#[test]
fn update_refuses_to_refresh_while_the_database_is_locked() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);

    let sandbox = Sandbox::with_server(&format!("http://127.0.0.1:{port}"));
    std::fs::write(sandbox.path("db/db.lck"), b"").unwrap();

    let output = sandbox.run_update(&[], &[]);
    let seen = text(&output);
    assert!(!output.status.success(), "the refresh ran under a held lock:\n{seen}");
    assert!(seen.contains("unable to lock the database"), "{seen}");
    assert!(!sandbox.path("db/sync/test.db").exists(), "a database was downloaded:\n{seen}");
    assert!(sandbox.path("db/db.lck").exists(), "the other process's lock was removed");
}

/// `--norefresh` skips the pre-plan refresh entirely, `pacman -Su`. `Server` points at a port
/// with nothing listening, so any connection attempt fails immediately. Success here is direct
/// proof that no attempt was made.
#[test]
fn update_norefresh_skips_the_database_refresh() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);

    let sandbox = Sandbox::with_server(&format!("http://127.0.0.1:{port}"));
    sandbox.write_repo(&[("foo", "1.0.0-1", &[])]);

    let output = sandbox.run_update(&[], &["--norefresh"]);
    let seen = text(&output);
    assert!(output.status.success(), "{seen}");
    assert!(seen.contains("Nothing to do"), "{seen}");
}

/// An update that cannot open the database of a repository does not answer that the system is up
/// to date: it stops, and says what repairs the database. A preview answers the same.
#[test]
fn an_update_refuses_a_database_it_cannot_open() {
    let sandbox = Sandbox::new();
    let plan = || {
        let mut command = piko_command();
        command.args(["plan", "-u", "--config"]).arg(sandbox.path("pacman.conf"));
        command.arg("--dbpath").arg(sandbox.path("db")).output().unwrap()
    };
    for damaged in [None, Some(b"garbage")] {
        if let Some(bytes) = damaged {
            std::fs::write(sandbox.path("db/sync/test.db"), bytes).unwrap();
        }
        for output in [sandbox.run_update(&[], &["--norefresh"]), plan()] {
            let seen = text(&output);
            assert!(!output.status.success(), "{seen}");
            assert!(!seen.contains("Nothing to do"), "{seen}");
            assert!(seen.contains("the database of repository test cannot be used"), "{seen}");
            assert!(seen.contains("Run `piko refresh`"), "{seen}");
        }
    }
}

/// A package file takes nothing from a repository, so it installs before the first refresh.
#[test]
fn a_package_file_installs_before_the_first_refresh() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("root"), "1.0.0-1", None);
    let file = sandbox.path("root/foo-1.0.0-1-x86_64.pkg.tar");

    let output = sandbox.run_install(&[file.to_str().unwrap()], &[]);

    let seen = text(&output);
    assert!(output.status.success(), "{seen}");
    assert!(seen.contains("the database of repository test cannot be used"), "{seen}");
    assert!(sandbox.path("root/usr/bin/foo").exists(), "{seen}");
}

/// Serves `body` for exactly one HTTP GET request, then stops.
///
/// As `piko-net`'s own `conditional.rs`/`package.rs` test harnesses: the crudest server that
/// works. That is all a package download from a repository's `Server` needs here.
///
/// The response says `Connection: close`, as every response of `serve_many` does. Without it,
/// HTTP/1.1 lets the client keep the connection for its next request, which this server never
/// reads. The client then gets a reset rather than a refused connection, and only on a loaded
/// machine.
fn serve_once(body: Vec<u8>) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            use std::io::{Read as _, Write as _};
            let mut discard = [0_u8; 4096];
            let _ = stream.read(&mut discard);
            let header = format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(&body);
            let _ = stream.flush();
        }
    });
    format!("http://127.0.0.1:{port}")
}

/// Serves every `.pkg.tar` request from `bodies` (keyed by file name), each on its own thread,
/// and answers a `.sig` with `404`.
///
/// `serve_once` cannot be used for a parallel test: it answers one connection and stops, so
/// several workers dialling at once would hang. Returns the base URL and a count of the
/// requests actually served.
fn serve_many(bodies: std::collections::HashMap<String, Vec<u8>>) -> (String, Arc<AtomicUsize>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let served = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&served);
    let bodies = Arc::new(bodies);

    std::thread::spawn(move || {
        while let Ok((mut stream, _)) = listener.accept() {
            let bodies = Arc::clone(&bodies);
            let counter = Arc::clone(&counter);
            std::thread::spawn(move || {
                use std::io::{BufRead as _, BufReader, Write as _};
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                let _ = reader.read_line(&mut first);
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                }
                let path = first
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .trim_start_matches('/')
                    .to_owned();
                match bodies.get(&path) {
                    Some(body) => {
                        counter.fetch_add(1, Ordering::SeqCst);
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(body);
                    }
                    None => {
                        let _ = stream
                            .write_all(b"HTTP/1.1 404 Not Found\r\nConnection: close\r\nContent-Length: 0\r\n\r\n");
                    }
                }
                let _ = stream.flush();
            });
        }
    });
    (format!("http://127.0.0.1:{port}"), served)
}

/// `-w` with `ParallelDownloads > 1` fetches every package exactly once and verifies each one.
///
/// Three packages, so more than one worker has something to do. The run has two halves: one
/// `prefetch` phase, then a per-package loop that locates and checks each file. Both halves
/// must cover all three packages. The request count pins the fetch. The "Verifying signatures"
/// row pins the check.
#[test]
fn download_only_fetches_and_verifies_every_package_in_parallel() {
    let names = ["foo", "bar", "baz"];
    let bodies: std::collections::HashMap<String, Vec<u8>> = names
        .iter()
        .map(|name| {
            (format!("{name}-1.0.0-1-x86_64.pkg.tar"), package_tar(name, "1.0.0-1", None, &[]))
        })
        .collect();
    let (url, served) = serve_many(bodies);

    let sandbox = Sandbox::with_server(&url);
    sandbox.set_parallel_downloads(5);
    let repo: Vec<(&str, &str, &[&str])> =
        names.iter().map(|name| (*name, "1.0.0-1", &[] as &[&str])).collect();
    sandbox.write_repo(&repo);

    let output = sandbox.run_install(&names, &["--downloadonly"]);
    let seen = text(&output);
    assert!(output.status.success(), "{seen}");

    for name in names {
        assert!(
            sandbox.path(&format!("cache/{name}-1.0.0-1-x86_64.pkg.tar")).exists(),
            "{name} did not land in the cache:\n{seen}"
        );
    }
    assert!(seen.contains("Downloading packages"), "no download phase was shown:\n{seen}");
    assert!(seen.contains("Verifying signatures"), "no verification phase was shown:\n{seen}");
    assert_eq!(served.load(Ordering::SeqCst), names.len(), "not every package was fetched");
}

/// A package that is not in the cache is downloaded from the repository's `Server` before it
/// is installed. This is the whole point of [`piko_txn::DownloadingSource`].
#[test]
fn installing_a_package_not_in_the_cache_downloads_it() {
    let bytes = package_tar("foo", "1.0.0-1", None, &[]);
    let sandbox = Sandbox::with_server(&serve_once(bytes.clone()));
    sandbox.write_repo(&[("foo", "1.0.0-1", &[])]);
    // Deliberately not written into the cache. That is exactly what this test proves.

    let output = sandbox.run_install(&["foo"], &[]);
    let seen = text(&output);
    assert!(output.status.success(), "{seen}");

    assert!(
        sandbox.path("root/usr/bin/foo").exists(),
        "the downloaded package was not installed:\n{seen}"
    );
    assert_eq!(
        std::fs::read(sandbox.path("cache/foo-1.0.0-1-x86_64.pkg.tar")).unwrap(),
        bytes,
        "the download did not land in the cache byte-for-byte"
    );
}

/// `--downloadonly` fetches the package into the cache and installs nothing at all. No files
/// under `--root`, no database entry, and no journal or lock touched.
#[test]
fn download_only_downloads_without_installing() {
    let bytes = package_tar("foo", "1.0.0-1", None, &[]);
    let sandbox = Sandbox::with_server(&serve_once(bytes.clone()));
    sandbox.write_repo(&[("foo", "1.0.0-1", &[])]);

    let output = sandbox.run_install(&["foo"], &["--downloadonly"]);
    let seen = text(&output);
    assert!(output.status.success(), "{seen}");
    // `-w` reports the phases it ran, not a per-package summary. The cache holds the result,
    // and the assertions below read it there.
    assert!(seen.contains("Downloading packages"), "no download phase was shown:\n{seen}");
    assert!(seen.contains("Verifying signatures"), "no verification phase was shown:\n{seen}");

    assert_eq!(
        std::fs::read(sandbox.path("cache/foo-1.0.0-1-x86_64.pkg.tar")).unwrap(),
        bytes,
        "the package was not downloaded into the cache"
    );
    assert!(!sandbox.path("root/usr/bin/foo").exists(), "--downloadonly installed the package");
    assert!(
        sandbox.path("db/local/foo-1.0.0-1").symlink_metadata().is_err(),
        "--downloadonly wrote a database entry"
    );
    assert!(
        sandbox.path("db/piko-journal").symlink_metadata().is_err(),
        "--downloadonly left a journal behind"
    );
}

/// `--downloadonly` verifies what it has. An unsigned package under `SigLevel = Required` is
/// refused there, not left in the cache for a later install to complain about.
///
/// libalpm orders it the same way. `check_validity` (`sync.c:1275`) runs before
/// `_alpm_sync_load` returns on `ALPM_TRANS_FLAG_DOWNLOADONLY` (`sync.c:1279`). This test pins
/// that ordering.
///
/// The package is pre-cached rather than served, which checks the same thing for the same
/// reason. `check_validity` runs over `_alpm_filecache_find`'s answer, so a file already in the
/// cache is validated exactly like one just fetched. It also keeps a single-shot HTTP fixture
/// out of a test about signatures.
#[test]
fn download_only_refuses_an_unsigned_package() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    sandbox.write_repo(&[("foo", "1.0.0-1", &[])]);
    sandbox.require_signatures();

    let output = sandbox.run_install(&["foo"], &["--downloadonly"]);
    let seen = text(&output);
    assert!(
        !output.status.success(),
        "--downloadonly accepted an unsigned package under SigLevel = Required:\n{seen}"
    );
    assert!(
        seen.contains("it is not signed"),
        "the refusal did not name the missing signature as the reason:\n{seen}"
    );
    assert!(
        !sandbox.path("root/usr/bin/foo").exists(),
        "the refused package was installed anyway:\n{seen}"
    );
    assert!(
        sandbox.path("cache/foo-1.0.0-1-x86_64.pkg.tar").exists(),
        "an unsigned package was removed from the cache:\n{seen}"
    );
}

/// A package whose signature is read and refused is removed from the cache with its `.sig`, as
/// pacman's `prompt_to_delete` removes it. Here the key that signed it is not in the keyring,
/// and the refusal says what to do, with `--downloadonly` too.
#[test]
fn a_package_whose_signature_is_refused_is_removed_from_the_cache() {
    let stranger = gpg_home();
    for extra in [&[][..], &["--downloadonly"]] {
        let sandbox = Sandbox::new();
        write_package(&sandbox.path("cache"), "1.0.0-1", None);
        sandbox.write_repo(&[("foo", "1.0.0-1", &[])]);
        sandbox.require_signatures();
        let package = sandbox.path("cache/foo-1.0.0-1-x86_64.pkg.tar");
        let signature = sandbox.path("cache/foo-1.0.0-1-x86_64.pkg.tar.sig");
        let signed = Command::new("gpg")
            .arg("--homedir")
            .arg(stranger.path())
            .args(["--batch", "--pinentry-mode", "loopback", "--passphrase", ""])
            .arg("--output")
            .arg(&signature)
            .arg("--detach-sign")
            .arg(&package)
            .output()
            .unwrap();
        assert!(signed.status.success(), "{}", String::from_utf8_lossy(&signed.stderr));

        let output = sandbox.run_install(&["foo"], extra);
        let seen = text(&output);

        assert!(!output.status.success(), "the install should have been refused:\n{seen}");
        assert!(seen.contains("not in the keyring"), "{seen}");
        assert!(seen.contains("(repository test): the signing key"), "{seen}");
        assert!(seen.contains("such as archlinux-keyring"), "no remedy was printed:\n{seen}");
        assert!(seen.contains("`piko key lsign-key`"), "no remedy was printed:\n{seen}");
        assert!(!package.exists(), "the refused file stayed in the cache:\n{seen}");
        assert!(!signature.exists(), "its .sig stayed in the cache:\n{seen}");
        assert!(!sandbox.path("root/usr/bin/foo").exists(), "files were written anyway");
    }
}

/// A GnuPG home with one generated signing key.
fn gpg_home() -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt as _;
    let home = tempfile::tempdir().unwrap();
    std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let output = Command::new("gpg")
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

/// `--root /` skips the `chroot(2)` call, as libalpm does, to run with fewer capabilities. The
/// working directory still has to end up at `/`. A scriptlet is free to use a path relative to
/// the root. gstreamer's real `post_upgrade` does exactly that, running `setcap` on
/// `usr/lib/gstreamer-1.0/gst-ptp-helper` with no leading slash.
///
/// No privilege is needed to exercise this. With `root == "/"` the helper never calls `chroot`
/// at all. So this runs as an ordinary process, launched from a directory that is deliberately
/// not `/`. It only checks what directory the command sees. It writes nothing, and touches no
/// path other than `/bin/sh`.
#[test]
fn root_slash_skips_the_chroot_but_not_the_chdir() {
    let elsewhere = tempfile::tempdir().unwrap();
    let output = piko_command()
        .args(["__exec-in-root", "/", "/bin/sh", "-c", "pwd"])
        .current_dir(elsewhere.path())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let seen = text(&output);
    assert!(output.status.success(), "{seen}");
    assert_eq!(seen.trim(), "/", "the command did not see / as its working directory:\n{seen}");
}

/// A scriptlet or a hook leads a session of its own. A Ctrl+C on the terminal then reaches piko
/// alone, and the step that runs can finish before the transaction stops.
#[test]
fn a_command_in_the_root_leads_a_session_of_its_own() {
    let output = piko_command()
        .args([
            "__exec-in-root",
            "/",
            "/bin/sh",
            "-c",
            "read -r line < /proc/self/stat; echo $line",
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let seen = text(&output);
    assert!(output.status.success(), "{seen}");
    // `pid (comm) state ppid pgrp session tty_nr …`, and the shell's name holds no space.
    let fields: Vec<&str> = seen.split_whitespace().collect();
    let [pid, _, _, _, group, session, terminal, ..] = fields.as_slice() else {
        panic!("unexpected /proc/self/stat: {seen}");
    };
    assert_eq!((group, session), (pid, pid), "{seen}");
    assert_eq!(*terminal, "0", "the command still has a terminal: {seen}");
}

/// `piko report` names the hooks that the completed steps call for and that never ran, and ends
/// with the command that runs them. Without it, a new kernel has no initramfs and nothing says
/// so.
#[test]
fn a_report_names_the_hooks_that_did_not_run() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    let installed = sandbox.install("1.0.0-1", &[]);
    assert!(installed.status.success(), "{}", text(&installed));
    let hooks = sandbox.path("root/usr/share/libalpm/hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    std::fs::write(
        hooks.join("90-foo.hook"),
        "[Trigger]\nType = Package\nOperation = Upgrade\nTarget = foo\n\n\
         [Action]\nWhen = PostTransaction\nExec = /bin/true\n",
    )
    .unwrap();
    std::fs::write(
        sandbox.path("db/piko-journal"),
        format!(
            "piko-journal 1\nroot {}\ndbpath {}\n\
             step 0 install foo-1.0.0-1-x86_64.pkg.tar\nreason 0 explicit\nbegin\ndone 0\n",
            sandbox.path("root").display(),
            sandbox.path("db").display()
        ),
    )
    .unwrap();

    let report = piko_command()
        .arg("report")
        .arg("--config")
        .arg(sandbox.path("pacman.conf"))
        .arg("--dbpath")
        .arg(sandbox.path("db"))
        .stdin(Stdio::null())
        .output()
        .unwrap();

    let seen = text(&report);
    assert!(report.status.success(), "{seen}");
    assert!(seen.contains("These hooks run after the last step"), "{seen}");
    assert!(seen.contains("  90-foo.hook"), "{seen}");
    let commands: Vec<&str> = seen.lines().filter(|line| line.contains("  piko ")).collect();
    assert!(matches!(commands.as_slice(), [only] if only.ends_with(" --asexplicit foo")), "{seen}");
}

/// An interrupted install is finished with the file it was installing. By name, a repository that
/// holds another version would leave the files of the cut one with no owner. A package that the
/// repository still offers goes by name, so a damaged file is downloaded again.
#[test]
fn a_report_names_the_file_that_a_repository_does_not_offer() {
    let sandbox = Sandbox::new();
    let cache = sandbox.path("cache");
    write_package_with(&cache, "foo", "1.0.0-1", None, &[("usr/share/only-old", "1.0.0")]);
    write_package_with(&cache, "foo", "2.0.0-1", None, &[]);
    write_package_with(&cache, "bar", "1.0.0-1", None, &[]);
    sandbox.write_repo(&[("foo", "2.0.0-1", &[]), ("bar", "1.0.0-1", &[])]);
    assert!(sandbox.run_install(&["foo"], &[]).status.success());
    // What a kill leaves: a file already in place, and another one that waited to take its own.
    let share = sandbox.path("root/usr/share");
    std::fs::create_dir_all(&share).unwrap();
    std::fs::write(share.join("only-old"), "cut").unwrap();
    std::fs::write(share.join(".only-old.piko-new"), "cut").unwrap();
    let journal = sandbox.path("db/piko-journal");
    std::fs::write(
        &journal,
        format!(
            "piko-journal 1\nroot {}\ndbpath {}\n\
             step 0 install foo-1.0.0-1-x86_64.pkg.tar\nreason 0 explicit\n\
             step 1 install bar-1.0.0-1-x86_64.pkg.tar\nreason 1 depend\nbegin\n",
            sandbox.path("root").display(),
            sandbox.path("db").display()
        ),
    )
    .unwrap();

    let report = piko_command()
        .args(["report", "--config"])
        .arg(sandbox.path("pacman.conf"))
        .arg("--dbpath")
        .arg(sandbox.path("db"))
        .stdin(Stdio::null())
        .output()
        .unwrap();

    let seen = text(&report);
    let commands: Vec<&str> = seen.lines().filter(|line| line.contains("  piko ")).collect();
    let file = cache.join("foo-1.0.0-1-x86_64.pkg.tar").display().to_string();
    let [cut, unstarted] = commands.as_slice() else { panic!("{seen}") };
    assert!(cut.ends_with(&format!(" --asexplicit --overwrite '*' {file}")), "{seen}");
    assert!(unstarted.ends_with(" --asdeps bar"), "{seen}");

    std::fs::remove_file(journal).unwrap();
    let finished = sandbox.run_install(&[&file], &["--asexplicit", "--overwrite", "*"]);
    assert!(finished.status.success(), "{}", text(&finished));
    assert!(sandbox.path("db/local/foo-1.0.0-1").exists());
    assert_eq!(std::fs::read_to_string(share.join("only-old")).unwrap(), "1.0.0");
    assert!(!share.join(".only-old.piko-new").exists());
}

/// The whole sequence, with a working chroot.
///
/// `#[ignore]`d because it needs unprivileged user and mount namespaces, plus a `/bin/sh` and
/// its loader copied into the throwaway root. Each piko command runs through [`PRIVATE_ROOT`],
/// which gives it `CAP_SYS_CHROOT` and a `/` that its own user owns. The test sets this up
/// itself. Run it with:
///
/// ```text
/// cargo test -p piko --test side_effects chrooted -- --ignored --nocapture
/// ```
#[test]
#[ignore = "requires unprivileged user and mount namespaces, and a copyable /bin/sh"]
fn chrooted_scriptlets_and_hooks_really_run() {
    let sandbox = Sandbox::new();
    if !populate_shell(&sandbox.path("root")) {
        eprintln!("skipping: could not assemble a minimal /bin/sh in the test root");
        return;
    }
    write_package_as_root(&sandbox.path("cache"), "1.0.0-1", Some(SCRIPT));
    write_package_as_root(&sandbox.path("cache"), "2.0.0-1", Some(SCRIPT));
    sandbox.write_hook(
        "50-hello.hook",
        "[Trigger]\nOperation = Install\nOperation = Upgrade\nType = Package\nTarget = foo\n\n\
         [Action]\nDescription = Saying hello...\nWhen = PostTransaction\n\
         Exec = /bin/sh -c 'echo HOOK_RAN; echo \"HOOK_PATH=$PATH\"; \
         echo \"HOOK_LEAK=${PIKO_TEST_LEAK:-unset}\"'\n",
    );
    // The loop ends only at the end of its input, so this also checks that the input is closed.
    sandbox.write_hook(
        "60-targets.hook",
        "[Trigger]\nOperation = Install\nType = Package\nTarget = foo\n\n\
         [Action]\nWhen = PostTransaction\nNeedsTargets\n\
         Exec = /bin/sh -c 'while read -r name; do echo \"TARGET=$name\"; done; echo TARGETS_END'\n",
    );

    let probe = Command::new("unshare")
        .args(["--user", "--map-root-user", "--mount", "true"])
        .stdin(Stdio::null())
        .output();
    if !probe.is_ok_and(|probe| probe.status.success()) {
        eprintln!("skipping: unprivileged user and mount namespaces are unavailable here");
        return;
    }
    let mount_point = tempfile::tempdir().unwrap();
    let unshared = |args: &[&std::ffi::OsStr]| {
        Command::new("unshare")
            .args(["--user", "--map-root-user", "--mount", "--", "/bin/sh", "-c", PRIVATE_ROOT])
            .arg("private-root")
            .arg(mount_point.path())
            .arg(sandbox.path(""))
            .arg(PIKO)
            .args(args)
            .env("LC_ALL", "C")
            // A variable of whoever started piko. The hook must not see it.
            .env("PIKO_TEST_LEAK", "leaked")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let common: Vec<std::ffi::OsString> = vec![
        "--config".into(),
        sandbox.path("pacman.conf").into(),
        "--root".into(),
        sandbox.path("root").into(),
        "--dbpath".into(),
        sandbox.path("db").into(),
        "--hookdir".into(),
        sandbox.path("hooks").into(),
    ];
    let with = |first: &str, rest: &[&str]| -> Vec<std::ffi::OsString> {
        let mut all: Vec<std::ffi::OsString> = vec![first.into()];
        all.extend(common.iter().cloned());
        all.extend(rest.iter().map(Into::into));
        all
    };
    let run = |args: Vec<std::ffi::OsString>| {
        let borrowed: Vec<&std::ffi::OsStr> = args.iter().map(AsRef::as_ref).collect();
        unshared(&borrowed)
    };

    sandbox.write_repo(&[("foo", "1.0.0-1", &[])]);
    let output = run(with("install", &["--noconfirm", "foo"]));
    let seen = text(&output);
    assert!(output.status.success(), "{seen}");
    assert!(
        seen.contains("Running post install script"),
        "the announcement line is missing:\n{seen}"
    );
    assert!(seen.contains("POST_INSTALL 1.0.0-1"), "post_install did not run:\n{seen}");
    assert!(seen.contains("HOOK_RAN"), "the hook did not run:\n{seen}");
    assert!(
        seen.contains("HOOK_PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin"),
        "the hook did not get the fixed PATH:\n{seen}"
    );
    assert!(seen.contains("HOOK_LEAK=unset"), "the hook inherited piko's environment:\n{seen}");
    assert!(seen.contains("Saying hello..."), "the description was not shown:\n{seen}");
    assert!(
        seen.contains("TARGET=foo") && seen.contains("TARGETS_END"),
        "the hook did not read its targets:\n{seen}"
    );
    assert!(
        !seen.contains("50-hello.hook"),
        "the hook's file name leaked into the display:\n{seen}"
    );

    // The staging directory is cleaned up: `<root>/tmp` survives, nothing inside it does.
    let leftovers: Vec<String> = std::fs::read_dir(sandbox.path("root/tmp"))
        .map(|reader| {
            reader
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    assert!(leftovers.is_empty(), "the scriptlet left {leftovers:?} behind");

    // The upgrade pair: the repository now offers 2.0.0-1 instead.
    sandbox.write_repo(&[("foo", "2.0.0-1", &[])]);
    let output = run(with("install", &["--noconfirm", "foo"]));
    let seen = text(&output);
    assert!(output.status.success(), "{seen}");
    assert!(
        seen.contains("Running post upgrade script"),
        "the announcement line is missing:\n{seen}"
    );
    assert!(
        seen.contains("POST_UPGRADE 2.0.0-1 1.0.0-1"),
        "post_upgrade did not get both versions:\n{seen}"
    );
    assert!(!seen.contains("POST_INSTALL"), "post_install ran for an upgrade:\n{seen}");

    // And the removal side.
    let output = run(with("remove", &["--noconfirm", "foo"]));
    let seen = text(&output);
    assert!(output.status.success(), "{seen}");
    assert!(
        seen.contains("Running pre remove script"),
        "the announcement line is missing:\n{seen}"
    );
    assert!(seen.contains("PRE_REMOVE 2.0.0-1"), "pre_remove did not run:\n{seen}");
}

/// A shell script that runs piko with a `/` its own user owns.
///
/// Its arguments are an empty mount point, the sandbox directory, the piko binary, and then
/// piko's arguments. Start it as uid 0 of new user and mount namespaces.
///
/// `unshare --user --map-root-user` alone is not sufficient. The outer root has no mapping in
/// the new user namespace, so the host's `/` shows as owned by the overflow uid 65534. piko tests
/// every directory from `/` on the way to the configuration file, the hook directory and the
/// cache, and refuses all three because another user owns `/`.
///
/// So the script mounts a tmpfs, which the namespace's uid 0 owns. It binds into the tmpfs the
/// host directories the binary needs to run (`/usr`, `/etc`, `/dev`, `/proc`), the sandbox at
/// its own path, and the piko binary as read-only. Then `pivot_root` makes the tmpfs `/`, and
/// the host's `/` is detached, so piko can reach no host path that the script did not bind.
const PRIVATE_ROOT: &str = r#"
set -eu
new=$1 sandbox=$2 piko=$3
shift 3
mount -t tmpfs -o mode=0755 piko-test-root "$new"
for dir in usr etc dev proc; do
  mkdir "$new/$dir"
  mount --rbind "/$dir" "$new/$dir"
done
ln -s usr/bin "$new/bin"
ln -s usr/bin "$new/sbin"
ln -s usr/lib "$new/lib"
ln -s usr/lib "$new/lib64"
mkdir -p "$new$sandbox" "$new$(dirname "$piko")"
mount --bind "$sandbox" "$new$sandbox"
touch "$new$piko"
mount --bind -o ro "$piko" "$new$piko"
cd "$new"
mkdir old
pivot_root . old
cd /
umount -l /old
rmdir /old
exec "$piko" "$@"
"#;

/// Copies `/bin/sh` and the libraries it needs into `root`, so a chroot can exec it.
fn populate_shell(root: &Path) -> bool {
    let Ok(output) = Command::new("ldd").arg("/bin/sh").output() else {
        return false;
    };
    if !output.status.success() {
        return false;
    }

    if std::fs::create_dir_all(root.join("bin")).is_err()
        || std::fs::create_dir_all(root.join("usr/lib")).is_err()
        || std::fs::copy("/bin/sh", root.join("bin/sh")).is_err()
    {
        return false;
    }
    // `/lib` and `/lib64` are where the loader is looked for; on Arch both are symlinks.
    for link in ["lib", "lib64"] {
        let _ = std::os::unix::fs::symlink("usr/lib", root.join(link));
    }

    for token in String::from_utf8_lossy(&output.stdout).split_whitespace() {
        if !token.starts_with('/') || !token.contains(".so") {
            continue;
        }
        let source = Path::new(token);
        let Some(name) = source.file_name() else {
            continue;
        };
        let _ = std::fs::copy(source, root.join("usr/lib").join(name));
    }
    root.join("bin/sh").exists()
}

// ---------------------------------------------------------------------------
// The transaction records: `pacman.log` and `<dbpath>/piko-history`.
//
// Every sandbox writes a `LogFile` into its own temporary directory. So these read the same two
// files a real run writes, and never touch `/var/log/pacman.log`.
// ---------------------------------------------------------------------------

fn run_history(sandbox: &Sandbox, extra: &[&str]) -> Output {
    piko_command()
        .arg("history")
        .arg("--config")
        .arg(sandbox.path("pacman.conf"))
        .arg("--dbpath")
        .arg(sandbox.path("db"))
        .args(extra)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// The line a `piko install` writes before it does anything, matching pacman's own
/// `Running '…'`. It is the only evidence in the log of *what was asked for*, as opposed to
/// what happened.
#[test]
fn the_command_line_reaches_the_log_before_anything_is_planned() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    drop(sandbox.install("1.0.0-1", &[]));

    let log = sandbox.log();
    let running = log.find("[PIKO] Running '").unwrap_or_else(|| panic!("{log}"));
    assert!(log[running..].lines().next().unwrap().contains(" install "), "{log}");
    let started = log.find("[PIKO] transaction started").unwrap_or_else(|| panic!("{log}"));
    assert!(running < started, "the command line must come first:\n{log}");
}

/// A transaction a `PreTransaction` hook refuses has still started. It must be recorded as a
/// failure, not left looking like a run that never happened. That is the state the journal is
/// deleted for, and the log is what remains to say so.
#[test]
fn a_refused_transaction_is_recorded_as_failed() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    sandbox.write_hook(
        "10-abort.hook",
        "[Trigger]\nOperation = Install\nType = Package\nTarget = foo\n\n\
         [Action]\nWhen = PreTransaction\nExec = /bin/false\nAbortOnFail\n",
    );

    let output = sandbox.install("1.0.0-1", &[]);
    assert!(!output.status.success(), "{}", text(&output));

    let log = sandbox.log();
    assert!(log.contains("[PIKO] transaction started (id "), "{log}");
    assert!(log.contains("[PIKO] transaction failed"), "{log}");
    assert!(!log.contains("installed foo"), "a refused transaction reported an install:\n{log}");

    let history = sandbox.history();
    assert!(history.contains("end failed "), "{history}");
    assert!(!history.contains("installed foo"), "{history}");
}

/// The log the user configured is the only file written. A run must not fall back to
/// `/var/log/pacman.log`, and must not invent a location of its own.
#[test]
fn nothing_is_written_outside_the_configured_log() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    drop(sandbox.install("1.0.0-1", &[]));

    assert!(sandbox.path("pacman.log").is_file(), "the configured log was not written");
    assert!(!sandbox.path("root/var/log/pacman.log").exists(), "a second log appeared");
}

/// A `LogFile` whose directory does not exist is a warning, not a failure. libalpm raises
/// `ALPM_ERR_BADPERMS` here, and piko does not. The history store beside the database is the
/// record that must not be lost, and refusing would break bootstrapping a fresh root.
#[test]
fn an_unwritable_log_warns_and_the_transaction_still_runs() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    sandbox.write_repo(&[("foo", "1.0.0-1", &[])]);

    let output = sandbox.run_install(
        &["foo"],
        &["--logfile", &sandbox.path("no/such/directory/pacman.log").display().to_string()],
    );
    let seen = text(&output);

    assert!(seen.contains("cannot write the transaction log"), "no warning was printed:\n{seen}");
    assert!(output.status.success(), "the log stopped the transaction:\n{seen}");
    assert!(!seen.contains("no transactions"), "{seen}");
    assert!(sandbox.path("db/local/foo-1.0.0-1/desc").is_file(), "the install did not land");
}

/// `piko history` reads the shared log, so pacman's own transactions show up beside piko's.
/// Nothing here writes through piko: the point is that the log is the interface.
#[test]
fn history_reports_a_transaction_pacman_wrote() {
    let sandbox = Sandbox::new();
    std::fs::write(
        sandbox.path("pacman.log"),
        "[2026-09-03T16:19:47+0200] [PACMAN] Running 'pacman -Syu'\n\
         [2026-09-03T16:19:48+0200] [ALPM] transaction started\n\
         [2026-09-03T16:19:49+0200] [ALPM] upgraded linux (6.1-1 -> 6.2-1)\n\
         [2026-09-03T16:19:50+0200] [ALPM] transaction completed\n",
    )
    .unwrap();

    let output = run_history(&sandbox, &[]);
    let seen = text(&output);

    assert!(output.status.success(), "{seen}");
    assert!(seen.contains("[ALPM]"), "the tool that acted was not named:\n{seen}");
    assert!(seen.contains("pacman -Syu"), "{seen}");
    assert!(seen.contains("upgraded"), "{seen}");
    assert!(seen.contains("linux"), "{seen}");
}

/// `--package` keeps only the transactions that touched a package, and `--quiet` drops the
/// per-package detail while keeping one line per transaction.
#[test]
fn history_filters_by_package_and_shortens_with_quiet() {
    let sandbox = Sandbox::new();
    std::fs::write(
        sandbox.path("pacman.log"),
        "[2026-09-03T16:19:48+0200] [ALPM] transaction started\n\
         [2026-09-03T16:19:49+0200] [ALPM] installed linux (6.2-1)\n\
         [2026-09-03T16:19:50+0200] [ALPM] transaction completed\n\
         [2026-09-04T16:19:48+0200] [ALPM] transaction started\n\
         [2026-09-04T16:19:49+0200] [ALPM] installed vim (9.1-1)\n\
         [2026-09-04T16:19:50+0200] [ALPM] transaction completed\n",
    )
    .unwrap();

    let all = text(&run_history(&sandbox, &[]));
    assert!(all.contains("2 transactions"), "{all}");

    let filtered = text(&run_history(&sandbox, &["--package", "vim"]));
    assert!(filtered.contains("1 transaction"), "{filtered}");
    assert!(!filtered.contains("linux"), "{filtered}");

    // A detail line is indented and carries its kind's icon. `--quiet` is one line per
    // transaction, so no such line may appear.
    let quiet = text(&run_history(&sandbox, &["--package", "vim", "--quiet"]));
    assert!(!quiet.contains("  + installed"), "detail survived --quiet:\n{quiet}");
    assert_eq!(quiet.lines().filter(|line| line.contains("vim")).count(), 1, "{quiet}");
}

/// The detail lines carry the icon and the past-tense verb `piko plan` and `piko history`
/// share. So an install, a removal and an upgrade are told apart by shape, not only by a word.
#[test]
fn history_marks_each_kind_with_its_own_icon() {
    let sandbox = Sandbox::new();
    std::fs::write(
        sandbox.path("pacman.log"),
        "[2026-09-03T16:19:48+0200] [ALPM] transaction started\n\
         [2026-09-03T16:19:49+0200] [ALPM] installed vim (9.1-1)\n\
         [2026-09-03T16:19:49+0200] [ALPM] removed nano (8.0-1)\n\
         [2026-09-03T16:19:49+0200] [ALPM] upgraded linux (6.1-1 -> 6.2-1)\n\
         [2026-09-03T16:19:49+0200] [ALPM] downgraded mesa (25.0-1 -> 24.9-1)\n\
         [2026-09-03T16:19:49+0200] [ALPM] reinstalled glibc (2.44-1)\n\
         [2026-09-03T16:19:50+0200] [ALPM] transaction completed\n",
    )
    .unwrap();

    let seen = text(&run_history(&sandbox, &[]));
    for expected in ["+ installed", "- removed", "↑ upgraded", "↓ downgraded", "↻ reinstalled"]
    {
        assert!(seen.contains(expected), "missing {expected}:\n{seen}");
    }
}

/// The duplication this rendering exists to remove. Take a transaction with one action and no
/// recorded command line. It prints that action in the header only. Nothing repeats it below.
#[test]
fn a_single_action_is_reported_exactly_once() {
    let sandbox = Sandbox::new();
    std::fs::write(
        sandbox.path("pacman.log"),
        "[2026-09-03T16:19:48+0200] [ALPM] transaction started\n\
         [2026-09-03T16:19:49+0200] [ALPM] installed vim (9.1-1)\n\
         [2026-09-03T16:19:50+0200] [ALPM] transaction completed\n",
    )
    .unwrap();

    let seen = text(&run_history(&sandbox, &[]));
    assert_eq!(seen.lines().filter(|line| line.contains("vim")).count(), 1, "{seen}");
}

/// The package count says how big a transaction was, which the detail below already shows. So
/// it appears only where that detail is hidden or narrowed.
#[test]
fn the_package_count_appears_only_where_the_detail_does_not() {
    let sandbox = Sandbox::new();
    std::fs::write(
        sandbox.path("pacman.log"),
        "[2026-09-03T16:19:47+0200] [PACMAN] Running 'pacman -Syu'\n\
         [2026-09-03T16:19:48+0200] [ALPM] transaction started\n\
         [2026-09-03T16:19:49+0200] [ALPM] installed vim (9.1-1)\n\
         [2026-09-03T16:19:49+0200] [ALPM] installed nano (8.0-1)\n\
         [2026-09-03T16:19:50+0200] [ALPM] transaction completed\n",
    )
    .unwrap();

    let full = text(&run_history(&sandbox, &[]));
    assert!(!full.contains("(2 packages)"), "the count doubled the detail:\n{full}");

    let quiet = text(&run_history(&sandbox, &["--quiet"]));
    assert!(quiet.contains("(2 packages)"), "{quiet}");

    let filtered = text(&run_history(&sandbox, &["--package", "vim"]));
    assert!(filtered.contains("(2 packages)"), "{filtered}");
}

/// The command line goes on its own line and is never shortened. It is the record of what was
/// actually typed, and a history that abbreviates it has to be double-checked elsewhere.
#[test]
fn the_command_line_is_printed_whole_on_its_own_line() {
    let sandbox = Sandbox::new();
    let long = "pacman --upgrade --noconfirm -- \
                /home/guillaume/.cache/paru/clone/claude-code/claude-code-2.1.259-1-x86_64.pkg.tar.zst";
    std::fs::write(
        sandbox.path("pacman.log"),
        format!(
            "[2026-09-03T16:19:47+0200] [PACMAN] Running '{long}'\n\
             [2026-09-03T16:19:48+0200] [ALPM] transaction started\n\
             [2026-09-03T16:19:49+0200] [ALPM] upgraded claude-code (2.1.250-1 -> 2.1.259-1)\n\
             [2026-09-03T16:19:50+0200] [ALPM] transaction completed\n"
        ),
    )
    .unwrap();

    let seen = text(&run_history(&sandbox, &[]));
    let command_line =
        seen.lines().find(|line| line.contains("claude-code-2.1.259")).expect("the command line");
    assert_eq!(command_line.trim(), long, "the command line was altered:\n{seen}");
    // Its own line: the header above it carries the timestamp, and does not carry this.
    assert!(!command_line.contains("2026-09-03T16:19:47"), "{seen}");
}

/// `--since` and `--until` cut the list by start time.
#[test]
fn history_filters_by_date() {
    let sandbox = Sandbox::new();
    std::fs::write(
        sandbox.path("pacman.log"),
        "[2026-09-03T16:19:48+0000] [ALPM] transaction started\n\
         [2026-09-03T16:19:49+0000] [ALPM] installed linux (6.2-1)\n\
         [2026-09-03T16:19:50+0000] [ALPM] transaction completed\n\
         [2026-09-05T16:19:48+0000] [ALPM] transaction started\n\
         [2026-09-05T16:19:49+0000] [ALPM] installed vim (9.1-1)\n\
         [2026-09-05T16:19:50+0000] [ALPM] transaction completed\n",
    )
    .unwrap();

    let since = text(&run_history(&sandbox, &["--since", "2026-09-04"]));
    assert!(since.contains("vim") && !since.contains("linux"), "{since}");

    let until = text(&run_history(&sandbox, &["--until", "2026-09-04"]));
    assert!(until.contains("linux") && !until.contains("vim"), "{until}");

    // A bare date names the whole day at both ends, so the day a transaction ran is a range
    // that contains it. Read as two midnights, this returns nothing at all.
    let one_day = text(&run_history(&sandbox, &["--since", "2026-09-05", "--until", "2026-09-05"]));
    assert!(one_day.contains("vim"), "a single-day range excluded its own day:\n{one_day}");
    assert!(!one_day.contains("linux"), "{one_day}");
}

/// `-n` keeps the newest transactions, and `--all` overrides it.
#[test]
fn history_keeps_the_newest_and_all_overrides_it() {
    let sandbox = Sandbox::new();
    let mut log = String::new();
    for day in 1..=5 {
        log.push_str(&format!(
            "[2026-09-0{day}T10:00:00+0000] [ALPM] transaction started\n\
             [2026-09-0{day}T10:00:01+0000] [ALPM] installed p{day} (1-1)\n\
             [2026-09-0{day}T10:00:02+0000] [ALPM] transaction completed\n"
        ));
    }
    std::fs::write(sandbox.path("pacman.log"), log).unwrap();

    let last_two = text(&run_history(&sandbox, &["-n", "2"]));
    assert!(last_two.contains("2 transactions"), "{last_two}");
    assert!(last_two.contains("p5") && last_two.contains("p4"), "{last_two}");
    assert!(!last_two.contains("p1"), "{last_two}");

    let all = text(&run_history(&sandbox, &["-n", "2", "--all"]));
    assert!(all.contains("5 transactions"), "{all}");
}

/// An empty history says so, and names what it read. "Nothing happened" and "piko looked in
/// the wrong place" are different answers, and a user cannot tell them apart otherwise.
#[test]
fn an_empty_history_names_the_files_it_read() {
    let sandbox = Sandbox::new();
    let seen = text(&run_history(&sandbox, &[]));
    assert!(seen.contains("No transactions recorded"), "{seen}");
    assert!(seen.contains("pacman.log"), "{seen}");
    assert!(seen.contains("piko-history"), "{seen}");
}

/// A time `--since` cannot read is refused by name, rather than silently ignored.
#[test]
fn an_unreadable_since_is_refused() {
    let sandbox = Sandbox::new();
    let output = run_history(&sandbox, &["--since", "last tuesday"]);
    assert!(!output.status.success());
    assert!(text(&output).contains("last tuesday"), "{}", text(&output));
}

/// A history run must never write. It is a report, and the two files it reads are the record
/// of what actually happened.
#[test]
fn history_writes_nothing() {
    let sandbox = Sandbox::new();
    std::fs::write(
        sandbox.path("pacman.log"),
        "[2026-09-03T16:19:48+0200] [ALPM] transaction started\n\
         [2026-09-03T16:19:50+0200] [ALPM] transaction completed\n",
    )
    .unwrap();
    let before = std::fs::read_to_string(sandbox.path("pacman.log")).unwrap();

    drop(run_history(&sandbox, &[]));

    assert_eq!(std::fs::read_to_string(sandbox.path("pacman.log")).unwrap(), before);
    assert!(!sandbox.path("db/piko-history").exists(), "history wrote a store");
    assert!(!sandbox.path("db/db.lck").exists(), "history took the lock");
}

/// The whole record of a completed install, in both files.
#[test]
fn a_completed_install_is_recorded_in_both_records() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    let output = sandbox.install("1.0.0-1", &[]);
    assert!(output.status.success(), "{}", text(&output));

    let log = sandbox.log();
    let started = log.find("[PIKO] transaction started").expect("a start line");
    let installed = log.find("[PIKO] installed foo (1.0.0-1)").expect("an install line");
    let completed = log.find("[PIKO] transaction completed").expect("an end line");
    assert!(started < installed && installed < completed, "out of order:\n{log}");

    let history = sandbox.history();
    assert!(history.contains("installed foo 1.0.0-1"), "{history}");
    assert!(history.contains("end completed "), "{history}");
    assert!(history.contains("command "), "{history}");

    // The journal is gone; the history is what remains.
    assert!(!sandbox.path("db/piko-journal").exists(), "a journal was left behind");

    let seen = text(&run_history(&sandbox, &[]));
    assert!(seen.contains("installed") && seen.contains("foo"), "{seen}");
    assert!(seen.contains("1 transaction"), "{seen}");
}

/// The verb must come from a version comparison. An upgrade and a downgrade of the same
/// package are told apart by direction, not by which ran second.
#[test]
fn an_upgrade_and_a_downgrade_are_named_by_direction() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    write_package(&sandbox.path("cache"), "1.1.0-1", None);
    assert!(sandbox.install("1.0.0-1", &[]).status.success());

    sandbox.write_repo(&[("foo", "1.1.0-1", &[])]);
    assert!(sandbox.run_update(&["foo"], &["--norefresh"]).status.success());
    assert!(sandbox.log().contains("upgraded foo (1.0.0-1 -> 1.1.0-1)"), "{}", sandbox.log());

    sandbox.write_repo(&[("foo", "1.0.0-1", &[])]);
    assert!(sandbox.run_update(&["foo"], &["--norefresh", "--downgrade"]).status.success());
    assert!(sandbox.log().contains("downgraded foo (1.1.0-1 -> 1.0.0-1)"), "{}", sandbox.log());
}

/// A removal is recorded with the version that went away, which nothing else on the system
/// records once the entry is gone.
#[test]
fn a_removal_is_recorded_with_the_version_that_went() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    assert!(sandbox.install("1.0.0-1", &[]).status.success());
    assert!(sandbox.run_remove(&["foo"], &["--noconfirm"], None).status.success());

    assert!(sandbox.log().contains("removed foo (1.0.0-1)"), "{}", sandbox.log());
    assert!(sandbox.history().contains("removed foo 1.0.0-1"), "{}", sandbox.history());
}

// --- Glob targets ---------------------------------------------------------------------------
//
// A pattern is a rewrite of the target list. So these check three things: that the rewrite
// happened, that its cause was printed, and that nothing else about the transaction changed.

/// The whole claim, end to end: `app-*` installs exactly the packages whose names it matches,
/// and says which they were.
#[test]
fn a_glob_install_target_expands_to_every_matching_repository_package() {
    let sandbox = Sandbox::new();
    for name in ["app-a", "app-b", "other"] {
        write_package_with(&sandbox.path("cache"), name, "1.0.0-1", None, &[]);
    }
    sandbox.write_repo(&[
        ("app-a", "1.0.0-1", &[][..]),
        ("app-b", "1.0.0-1", &[][..]),
        ("other", "1.0.0-1", &[][..]),
    ]);

    let output = sandbox.run_install(&["app-*"], &[]);
    let seen = text(&output);

    assert!(output.status.success(), "{seen}");
    assert!(
        seen.contains("Note: app-* matched 2 packages"),
        "the expansion was not reported:\n{seen}"
    );
    assert!(sandbox.path("db/local/app-a-1.0.0-1").is_dir(), "{seen}");
    assert!(sandbox.path("db/local/app-b-1.0.0-1").is_dir(), "{seen}");
    assert!(
        !sandbox.path("db/local/other-1.0.0-1").exists(),
        "a package the pattern does not match was installed:\n{seen}"
    );
}

/// A pattern that selects nothing is a refused transaction, not an empty successful one.
#[test]
fn a_glob_install_target_that_matches_nothing_installs_nothing() {
    let sandbox = Sandbox::new();
    sandbox.write_repo(&[("app-a", "1.0.0-1", &[][..])]);

    let output = sandbox.run_install(&["zzz-*"], &[]);
    let seen = text(&output);

    assert!(!output.status.success(), "an unmatched pattern succeeded:\n{seen}");
    assert!(seen.contains("no package or group matching zzz-*"), "{seen}");
    assert!(!sandbox.path("db/local/app-a-1.0.0-1").exists(), "{seen}");
}

/// A pattern carrying a version requirement has two honest readings, so it is refused rather
/// than guessed at.
#[test]
fn a_versioned_glob_target_is_refused() {
    let sandbox = Sandbox::new();
    sandbox.write_repo(&[("app-a", "1.0.0-1", &[][..])]);

    let output = sandbox.run_install(&["app-*>=1.0"], &[]);
    let seen = text(&output);

    assert!(!output.status.success(), "{seen}");
    assert!(seen.contains("glob pattern with a version requirement"), "{seen}");
}

/// `classify`'s path rule fires before the pattern rule, and a `Name` cannot hold a `/`. So a
/// path-shaped target stays a file target even when it carries a metacharacter.
#[test]
fn a_glob_is_never_taken_for_a_file_target() {
    let sandbox = Sandbox::new();
    sandbox.write_repo(&[("app-a", "1.0.0-1", &[][..])]);

    let output = sandbox.run_install(&["./app-*.pkg.tar.zst"], &[]);
    let seen = text(&output);

    assert!(!output.status.success(), "{seen}");
    assert!(
        !seen.contains("matched") && !seen.contains("no package or group matching"),
        "a path was read as a pattern:\n{seen}"
    );
}

#[test]
fn a_glob_remove_target_removes_every_matching_installed_package() {
    let sandbox = Sandbox::new();
    for name in ["app-a", "app-b", "other"] {
        write_package_with(&sandbox.path("cache"), name, "1.0.0-1", None, &[]);
    }
    sandbox.write_repo(&[
        ("app-a", "1.0.0-1", &[][..]),
        ("app-b", "1.0.0-1", &[][..]),
        ("other", "1.0.0-1", &[][..]),
    ]);
    assert!(sandbox.run_install(&["app-a", "app-b", "other"], &[]).status.success());

    let output = sandbox.run_remove(&["app-*"], &["--noconfirm"], None);
    let seen = text(&output);

    assert!(output.status.success(), "{seen}");
    assert!(seen.contains("Note: app-* matched 2 packages"), "{seen}");
    assert!(!sandbox.path("db/local/app-a-1.0.0-1").exists(), "{seen}");
    assert!(!sandbox.path("db/local/app-b-1.0.0-1").exists(), "{seen}");
    assert!(sandbox.path("db/local/other-1.0.0-1").is_dir(), "{seen}");
}

/// `HoldPkg` is the guard a glob removal needs. It runs over the *solved* removal set rather
/// than the names typed, and `--noconfirm` answers no to it. That is why an unattended pattern
/// needs no second guard.
#[test]
fn a_glob_remove_target_is_still_subject_to_hold_pkg() {
    let sandbox = Sandbox::new();
    for name in ["app-a", "app-b"] {
        write_package_with(&sandbox.path("cache"), name, "1.0.0-1", None, &[]);
    }
    sandbox.write_repo(&[("app-a", "1.0.0-1", &[][..]), ("app-b", "1.0.0-1", &[][..])]);
    assert!(sandbox.run_install(&["app-a", "app-b"], &[]).status.success());
    sandbox.set_hold_pkg("app-a");

    let output = sandbox.run_remove(&["app-*"], &["--noconfirm"], None);
    let seen = text(&output);

    assert!(!output.status.success(), "a held package was removed by a pattern:\n{seen}");
    assert!(seen.contains("app-a is protected by the HoldPkg directive"), "{seen}");
    assert!(sandbox.path("db/local/app-a-1.0.0-1").is_dir(), "{seen}");
    assert!(sandbox.path("db/local/app-b-1.0.0-1").is_dir(), "{seen}");
}

/// The `--nodeps` path expands too, and against package names only. It resolves a target with
/// `LocalDatabase::get_str` alone, and takes no group name.
#[test]
fn a_glob_remove_target_works_on_the_nodeps_path() {
    let sandbox = Sandbox::new();
    for name in ["app-a", "app-b"] {
        write_package_with(&sandbox.path("cache"), name, "1.0.0-1", None, &[]);
    }
    sandbox.write_repo(&[("app-a", "1.0.0-1", &[][..]), ("app-b", "1.0.0-1", &[][..])]);
    assert!(sandbox.run_install(&["app-a", "app-b"], &[]).status.success());

    let output = sandbox.run_remove(&["app-*"], &["--noconfirm", "--nodeps"], None);
    let seen = text(&output);

    assert!(output.status.success(), "{seen}");
    assert!(!sandbox.path("db/local/app-a-1.0.0-1").exists(), "{seen}");
    assert!(!sandbox.path("db/local/app-b-1.0.0-1").exists(), "{seen}");
}

/// A package named twice on the `--nodeps` path is removed once, and the transaction ends
/// clean: a later transaction is not refused for a journal left behind.
#[test]
fn a_nodeps_target_named_twice_is_removed_once() {
    let sandbox = Sandbox::new();
    for name in ["app-a", "app-b"] {
        write_package_with(&sandbox.path("cache"), name, "1.0.0-1", None, &[]);
    }
    sandbox.write_repo(&[("app-a", "1.0.0-1", &[][..]), ("app-b", "1.0.0-1", &[][..])]);
    assert!(sandbox.run_install(&["app-a", "app-b"], &[]).status.success());

    let output =
        sandbox.run_remove(&["app-a", "app-*", "app-a"], &["--noconfirm", "--nodeps"], None);
    let seen = text(&output);

    assert!(output.status.success(), "{seen}");
    assert!(!sandbox.path("db/local/app-a-1.0.0-1").exists(), "{seen}");
    assert!(!sandbox.path("db/local/app-b-1.0.0-1").exists(), "{seen}");
    let again = sandbox.run_install(&["app-a"], &[]);
    assert!(again.status.success(), "{}", text(&again));
}

/// `piko owns` names a package piko itself installed, through the real binary.
///
/// The library tests cover the resolution rules. This covers the wiring: the argument parsing,
/// the `RootDir` resolution a subcommand with no `--root` flag depends on, and the line format.
#[test]
fn owns_names_the_package_that_installed_a_file() {
    let sandbox = Sandbox::new();
    sandbox.set_root_dir();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    let seen = text(&sandbox.install("1.0.0-1", &[]));
    assert!(sandbox.path("root/usr/bin/foo").exists(), "{seen}");

    let installed = sandbox.path("root/usr/bin/foo");
    let target = installed.to_str().unwrap();

    let output = sandbox.run_owns(&[target], &[]);
    let seen = text(&output);
    assert!(output.status.success(), "{seen}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        format!("{target} is owned by foo 1.0.0-1")
    );

    // `--quiet` drops the path and the version, as `pacman -Qoq` does.
    let quiet = sandbox.run_owns(&[target], &["--quiet"]);
    assert!(quiet.status.success(), "{}", text(&quiet));
    assert_eq!(String::from_utf8_lossy(&quiet.stdout).trim(), "foo");

    // A directory the package owns names it too, and the answer carries the trailing slash.
    let directory = sandbox.path("root/usr/bin").to_str().unwrap().to_owned();
    let dir_output = sandbox.run_owns(&[&directory], &["--quiet"]);
    assert!(dir_output.status.success(), "{}", text(&dir_output));
    assert_eq!(String::from_utf8_lossy(&dir_output.stdout).trim(), "foo");
}

/// An unowned path is reported and fails, and it does not stop the paths beside it.
#[test]
fn owns_continues_past_a_path_nothing_owns() {
    let sandbox = Sandbox::new();
    sandbox.set_root_dir();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    let seen = text(&sandbox.install("1.0.0-1", &[]));
    assert!(sandbox.path("root/usr/bin/foo").exists(), "{seen}");

    let owned = sandbox.path("root/usr/bin/foo").to_str().unwrap().to_owned();
    let stray = sandbox.path("root/usr/bin/stray").to_str().unwrap().to_owned();
    std::fs::write(&stray, b"").unwrap();

    let output = sandbox.run_owns(&[&stray, &owned], &["--quiet"]);
    let seen = text(&output);
    assert!(!output.status.success(), "an unowned path must fail the run: {seen}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "foo",
        "the owned path was still answered: {seen}"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(&format!("No package owns {stray}")),
        "{seen}"
    );
}

/// A file list that cannot be read is named once, when its package can own one of the paths. The
/// owner of another path is still answered, with no warning.
#[test]
fn owns_names_an_unreadable_file_list_when_it_can_hold_the_path() {
    let sandbox = Sandbox::new();
    sandbox.set_root_dir();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    let seen = text(&sandbox.install("1.0.0-1", &[]));
    let owned = sandbox.path("root/usr/bin/foo").to_str().unwrap().to_owned();
    assert!(Path::new(&owned).exists(), "{seen}");
    write_unreadable_entry(&sandbox, "bad", "files");

    let output = sandbox.run_owns(&[&owned], &["--quiet"]);
    assert!(output.status.success(), "{}", text(&output));
    assert!(output.stderr.is_empty(), "the answer does not depend on bad: {}", text(&output));

    let stray = sandbox.path("root/usr/bin/stray").to_str().unwrap().to_owned();
    let output = sandbox.run_owns(&[&stray, &stray, &owned], &["--quiet"]);
    assert!(!output.status.success(), "{}", text(&output));
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "foo");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(stderr.matches("the file list of bad cannot be read").count(), 1, "{stderr}");
    assert!(stderr.contains("bad-1.0.0-1/files"), "the cause is named: {stderr}");
}

/// One `desc` that cannot be read costs `piko info` that package alone. The others are shown, and
/// a warning says once that their dependents can be incomplete.
#[test]
fn info_shows_the_other_packages_when_one_cannot_be_read() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    let seen = text(&sandbox.install("1.0.0-1", &[]));
    assert!(sandbox.path("root/usr/bin/foo").exists(), "{seen}");
    write_unreadable_entry(&sandbox, "bad", "desc");
    let info = |names: &[&str]| sandbox.run_read(&["info", "--installed"], names);

    let output = info(&["foo", "foo"]);
    assert!(output.status.success(), "{}", text(&output));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(stdout.matches("Required By").count(), 2, "{stdout}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(stderr.matches("the metadata of bad cannot be read").count(), 1, "{stderr}");
    assert!(!stderr.contains("cannot plan"), "{stderr}");

    let output = info(&["bad", "foo"]);
    assert!(!output.status.success(), "{}", text(&output));
    assert!(String::from_utf8_lossy(&output.stdout).contains("Required By"), "{}", text(&output));
}

/// A report over the whole installed set refuses when one package cannot be read: an orphan list
/// that misses a dependent invites a wrong removal. It names the package, and no plan.
#[test]
fn a_report_that_needs_every_package_refuses_without_naming_a_plan() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    let seen = text(&sandbox.install("1.0.0-1", &[]));
    assert!(sandbox.path("root/usr/bin/foo").exists(), "{seen}");
    write_unreadable_entry(&sandbox, "bad", "desc");

    for (command, names) in [(&["why"][..], &["foo"][..]), (&["list", "--orphans"], &[])] {
        let output = sandbox.run_read(command, names);
        assert!(!output.status.success(), "{command:?}: {}", text(&output));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("failed to read the installed package bad"), "{stderr}");
        assert!(!stderr.contains("cannot plan"), "{command:?}: {stderr}");
    }
}

/// An upgrade that leaves a `.pacnew` says so once the transaction is over, and `piko merge`
/// then finds the same file.
///
/// The transaction reports and stops. Resolving a configuration file is an irreversible act
/// with no safe default, so it is never asked for here.
#[test]
fn an_upgrade_that_leaves_a_pacnew_says_so_after_the_transaction() {
    let sandbox = Sandbox::new();
    sandbox.install_with_backup("1.0.0-1", "shipped by version one");
    std::fs::write(sandbox.path("root/etc/foo.conf"), b"edited by the user").unwrap();

    let output = sandbox.install_with_backup("2.0.0-1", "shipped by version two");
    let printed = text(&output);

    assert!(printed.contains("Configuration files need attention"), "{printed}");
    assert!(printed.contains("foo.conf.pacnew"), "{printed}");
    assert!(printed.contains("Run 'piko merge' to resolve them."), "{printed}");
    assert!(!printed.contains("(V)iew"), "{printed}");
    assert!(!printed.contains("Resolve them now"), "{printed}");

    assert_eq!(std::fs::read(sandbox.path("root/etc/foo.conf")).unwrap(), b"edited by the user");
    let listed = text(&sandbox.run_merge(&["--output"], None));
    assert!(listed.contains("etc/foo.conf.pacnew"), "{listed}");
}

/// `pacman.log` names a `.pacnew` by its absolute path, as libalpm joins the root before it writes
/// the warning. `piko-history` keeps the root-relative form: its block names the root on a line
/// of its own.
#[test]
fn a_pacnew_is_logged_by_its_absolute_path_and_stored_by_its_relative_one() {
    let sandbox = Sandbox::new();
    sandbox.install_with_backup("1.0.0-1", "shipped by version one");
    std::fs::write(sandbox.path("root/etc/foo.conf"), b"edited by the user").unwrap();
    sandbox.install_with_backup("2.0.0-1", "shipped by version two");

    let conf = std::fs::canonicalize(sandbox.path("root")).unwrap().join("etc/foo.conf");
    let warning = format!("warning: {} installed as {}.pacnew", conf.display(), conf.display());
    let log = sandbox.log();
    assert!(log.contains(&warning), "{log}");
    let history = sandbox.history();
    assert!(history.lines().any(|line| line == "pacnew etc/foo.conf.pacnew"), "{history}");
}

/// `--output` is the non-interactive mode. It lists and changes nothing.
#[test]
fn merge_output_lists_a_pacnew_and_changes_nothing() {
    let sandbox = Sandbox::new();
    sandbox.install_with_backup("1.0.0-1", "shipped by version one");
    std::fs::write(sandbox.path("root/etc/foo.conf"), b"edited by the user").unwrap();
    sandbox.install_with_backup("2.0.0-1", "shipped by version two");

    let output = sandbox.run_merge(&["--output"], None);

    assert!(output.status.success(), "{}", text(&output));
    assert!(text(&output).contains("etc/foo.conf.pacnew"), "{}", text(&output));
    assert!(sandbox.path("root/etc/foo.conf.pacnew").exists());
    assert_eq!(std::fs::read(sandbox.path("root/etc/foo.conf")).unwrap(), b"edited by the user");
}

/// A pair that cannot be read stays unresolved, so the run fails: a script that reads the exit code
/// would take it for a merge that is done.
#[test]
fn merge_fails_over_a_pair_it_cannot_read() {
    let sandbox = Sandbox::new();
    sandbox.install_with_backup("1.0.0-1", "shipped by version one");
    std::fs::write(sandbox.path("root/etc/foo.conf"), b"edited by the user").unwrap();
    sandbox.install_with_backup("2.0.0-1", "shipped by version two");
    let pacnew = sandbox.path("root/etc/foo.conf.pacnew");
    // A symlink is unreadable for root too, unlike a file with no permission bits.
    let outside = sandbox.path("outside.conf");
    std::fs::rename(&pacnew, &outside).unwrap();
    std::os::unix::fs::symlink(&outside, &pacnew).unwrap();

    let output = sandbox.run_merge(&[], None);

    assert!(!output.status.success(), "{}", text(&output));
    assert!(text(&output).contains("etc/foo.conf.pacnew"), "{}", text(&output));
    assert!(pacnew.exists());
}

/// A path `--output` prints selects its pair again, under a root that is not `/`. A path that
/// names no pending file is an error, not a silent success.
#[test]
fn merge_takes_the_path_output_prints_and_refuses_one_that_names_nothing() {
    let sandbox = Sandbox::new();
    sandbox.install_with_backup("1.0.0-1", "shipped by version one");
    std::fs::write(sandbox.path("root/etc/foo.conf"), b"edited by the user").unwrap();
    sandbox.install_with_backup("2.0.0-1", "shipped by version two");

    let listed = sandbox.run_merge(&["--output"], None);
    let printed = String::from_utf8(listed.stdout).unwrap();
    let printed = printed.trim();
    assert!(printed.ends_with("/root/etc/foo.conf.pacnew"), "{printed}");

    for spelling in [printed, "/etc/foo.conf.pacnew", "etc/foo.conf"] {
        let output = sandbox.run_merge(&[spelling], Some("r\n"));
        assert!(output.status.success(), "{spelling}: {}", text(&output));
        assert!(!sandbox.path("root/etc/foo.conf.pacnew").exists(), "{spelling}");
        std::fs::write(sandbox.path("root/etc/foo.conf.pacnew"), b"shipped by version two")
            .unwrap();
    }

    let output = sandbox.run_merge(&["/etc/absent.conf"], Some("r\n"));
    assert!(!output.status.success(), "{}", text(&output));
    assert!(text(&output).contains("/etc/absent.conf names no pending file"), "{}", text(&output));
    assert!(sandbox.path("root/etc/foo.conf.pacnew").exists());
}

/// A pending file holding the target's bytes carries nothing, so it goes without a question.
/// Stdin is closed, which proves no question was asked.
#[test]
fn merge_removes_a_pacnew_identical_to_the_installed_file_without_asking() {
    let sandbox = Sandbox::new();
    sandbox.install_with_backup("1.0.0-1", "shipped by version one");
    std::fs::write(sandbox.path("root/etc/foo.conf"), b"edited by the user").unwrap();
    sandbox.install_with_backup("2.0.0-1", "shipped by version two");
    // Make the two agree behind piko's back.
    std::fs::write(sandbox.path("root/etc/foo.conf"), b"shipped by version two").unwrap();

    let output = sandbox.run_merge(&[], None);

    assert!(output.status.success(), "{}", text(&output));
    assert!(!sandbox.path("root/etc/foo.conf.pacnew").exists());
    assert_eq!(
        std::fs::read(sandbox.path("root/etc/foo.conf")).unwrap(),
        b"shipped by version two"
    );
}

/// A closed stdin quits rather than skipping every file. "Everything skipped" and "everything
/// resolved" would otherwise exit the same way.
#[test]
fn merge_quits_on_a_closed_stdin_rather_than_skipping_everything() {
    let sandbox = Sandbox::new();
    sandbox.install_with_backup("1.0.0-1", "shipped by version one");
    std::fs::write(sandbox.path("root/etc/foo.conf"), b"edited by the user").unwrap();
    sandbox.install_with_backup("2.0.0-1", "shipped by version two");

    let output = sandbox.run_merge(&[], None);

    assert!(output.status.success(), "{}", text(&output));
    assert!(sandbox.path("root/etc/foo.conf.pacnew").exists());
    assert_eq!(std::fs::read(sandbox.path("root/etc/foo.conf")).unwrap(), b"edited by the user");
}

/// `(C)hoose` merges against the cached build in piko itself: a change of each side is taken,
/// and a pair with no conflict asks only whether to keep the result.
#[test]
fn merge_choose_takes_the_change_of_each_side_against_the_cached_base() {
    let sandbox = Sandbox::new();
    sandbox.install_with_backup("1.0.0-1", "a\nb\nc\n");
    std::fs::write(sandbox.path("root/etc/foo.conf"), b"A\nb\nc\n").unwrap();
    sandbox.install_with_backup("2.0.0-1", "a\nb\nC\n");

    let output = sandbox.run_merge(&[], Some("c\ny\n"));

    assert!(output.status.success(), "{}", text(&output));
    assert!(text(&output).contains("Conflicts: 0."), "{}", text(&output));
    assert!(!sandbox.path("root/etc/foo.conf.pacnew").exists());
    assert_eq!(std::fs::read(sandbox.path("root/etc/foo.conf")).unwrap(), b"A\nb\nC\n");
}

/// A `.pacnew` that waited for a second upgrade still merges against the version the user edited.
/// The build before the installed one already holds the first change of the package, so against it
/// that change would read as one the user undid.
#[test]
fn merge_after_two_upgrades_keeps_the_change_of_each() {
    let sandbox = Sandbox::new();
    sandbox.install_with_backup("1.0.0-1", "a = 1\nb\nc\nd\n");
    std::fs::write(sandbox.path("root/etc/foo.conf"), b"a = 1\nb\nc\nmine\n").unwrap();
    sandbox.install_with_backup("2.0.0-1", "a = 2\nb\nc\nd\n");
    sandbox.install_with_backup("3.0.0-1", "a = 2\nb\nc\nd\n");

    let output = sandbox.run_merge(&[], Some("c\ny\n"));

    assert!(output.status.success(), "{}", text(&output));
    assert!(text(&output).contains("Conflicts: 0."), "{}", text(&output));
    assert_eq!(std::fs::read(sandbox.path("root/etc/foo.conf")).unwrap(), b"a = 2\nb\nc\nmine\n");
}

/// The installed file can change while the user reviews the merge. The merge is not written over that
/// change, and the menu comes back: the next merge starts from the file as it is.
#[test]
fn merge_of_a_file_that_changed_during_the_review_is_not_kept() {
    let sandbox = Sandbox::new();
    sandbox.install_with_backup("1.0.0-1", "a\nb\nc\n");
    let target = sandbox.path("root/etc/foo.conf");
    std::fs::write(&target, b"A\nb\nc\n").unwrap();
    sandbox.install_with_backup("2.0.0-1", "a\nb\nC\n");
    // The first review adds a line to the installed file.
    let diffprog = format!("sh -c 'grep -q new {0} || echo new >> {0}'", target.display());

    let output = sandbox.run_merge_reviewed_by(&diffprog, &[], Some("c\ny\nq\n"));
    let seen = text(&output);
    assert!(
        seen.contains("etc/foo.conf changed during the merge, so nothing was written"),
        "{seen}"
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"A\nb\nc\nnew\n");
    assert!(sandbox.path("root/etc/foo.conf.pacnew").exists());

    let output = sandbox.run_merge_reviewed_by(&diffprog, &[], Some("c\nk\ny\n"));
    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(std::fs::read(&target).unwrap(), b"A\nb\nc\nnew\n");
    assert!(!sandbox.path("root/etc/foo.conf.pacnew").exists());
}

/// Without the record of the transaction, nothing says which version the user edited, and no build
/// is taken in its place.
#[test]
fn merge_without_a_history_takes_no_build_as_the_base() {
    let sandbox = Sandbox::new();
    sandbox.install_with_backup("1.0.0-1", "a\nb\nc\n");
    std::fs::write(sandbox.path("root/etc/foo.conf"), b"A\nb\nc\n").unwrap();
    sandbox.install_with_backup("2.0.0-1", "a\nb\nC\n");
    std::fs::remove_file(sandbox.path("db/piko-history")).unwrap();
    std::fs::remove_file(sandbox.path("pacman.log")).unwrap();

    let seen = text(&sandbox.run_merge(&[], Some("c\nq\nq\n")));

    assert!(seen.contains("The history does not say which version of conf"), "{seen}");
    assert!(seen.contains("each difference is a conflict. Conflicts: 2."), "{seen}");
}

/// A line both sides changed is a conflict, shown with the three versions of its lines, and
/// the side typed for it is the one kept.
#[test]
fn merge_choose_asks_a_side_for_a_conflict() {
    let sandbox = Sandbox::new();
    sandbox.install_with_backup("1.0.0-1", "key = one\n");
    std::fs::write(sandbox.path("root/etc/foo.conf"), b"key = mine\n").unwrap();
    sandbox.install_with_backup("2.0.0-1", "key = two\n");

    let output = sandbox.run_merge(&[], Some("c\nt\ny\n"));

    let seen = text(&output);
    assert!(output.status.success(), "{seen}");
    assert!(seen.contains("Conflict 1 of 1, at line 1 of"), "{seen}");
    for side in ["key = mine", "key = one", "key = two"] {
        assert!(seen.contains(side), "{side}: {seen}");
    }
    assert!(!sandbox.path("root/etc/foo.conf.pacnew").exists());
    assert_eq!(std::fs::read(sandbox.path("root/etc/foo.conf")).unwrap(), b"key = two\n");
}

/// A conflict is shown between the lines the two files share around it, which name its section.
#[test]
fn merge_choose_shows_the_lines_around_a_conflict() {
    let sandbox = Sandbox::new();
    sandbox.install_with_backup("1.0.0-1", "[server]\n# how many\nkey = one\n[client]\n");
    std::fs::write(
        sandbox.path("root/etc/foo.conf"),
        b"[server]\n# how many\nkey = mine\n[client]\n",
    )
    .unwrap();
    sandbox.install_with_backup("2.0.0-1", "[server]\n# how many\nkey = two\n[client]\n");

    let seen = text(&sandbox.run_merge(&[], Some("c\nq\nq\n")));

    let before =
        "  Lines before:\n    [server]\n    # how many\n  Installed file:\n    key = mine\n";
    assert!(seen.contains(before), "{seen}");
    assert!(seen.contains("    key = two\n  Lines after:\n    [client]\n"), "{seen}");
}

/// With no cached build, `(M)erge` has no base for `$MERGEPROG`, so the pair is merged in piko
/// and each difference is a conflict.
#[test]
fn merge_without_a_base_asks_a_side_for_each_difference() {
    let sandbox = Sandbox::new();
    sandbox.install_with_backup("1.0.0-1", "a\nb\nc\n");
    std::fs::write(sandbox.path("root/etc/foo.conf"), b"A\nb\nc\n").unwrap();
    sandbox.install_with_backup("2.0.0-1", "a\nb\nC\n");
    std::fs::remove_file(sandbox.path("cache/conf-1.0.0-1-x86_64.pkg.tar")).unwrap();

    let output = sandbox.run_merge(&[], Some("m\nk\nt\ny\n"));

    let seen = text(&output);
    assert!(output.status.success(), "{seen}");
    assert!(seen.contains("each difference is a conflict. Conflicts: 2."), "{seen}");
    assert!(!sandbox.path("root/etc/foo.conf.pacnew").exists());
    assert_eq!(std::fs::read(sandbox.path("root/etc/foo.conf")).unwrap(), b"A\nb\nC\n");
}

/// Quitting at a conflict drops the merge and asks the menu again; nothing is written.
#[test]
fn merge_choose_quit_at_a_conflict_changes_nothing() {
    let sandbox = Sandbox::new();
    sandbox.install_with_backup("1.0.0-1", "key = one\n");
    std::fs::write(sandbox.path("root/etc/foo.conf"), b"key = mine\n").unwrap();
    sandbox.install_with_backup("2.0.0-1", "key = two\n");

    let output = sandbox.run_merge(&[], Some("c\nq\nq\n"));

    assert!(output.status.success(), "{}", text(&output));
    assert!(sandbox.path("root/etc/foo.conf.pacnew").exists());
    assert_eq!(std::fs::read(sandbox.path("root/etc/foo.conf")).unwrap(), b"key = mine\n");
}

#[test]
fn merge_overwrite_moves_the_pacnew_into_place() {
    let sandbox = Sandbox::new();
    sandbox.install_with_backup("1.0.0-1", "shipped by version one");
    std::fs::write(sandbox.path("root/etc/foo.conf"), b"edited by the user").unwrap();
    sandbox.install_with_backup("2.0.0-1", "shipped by version two");

    let output = sandbox.run_merge(&[], Some("o\n"));

    assert!(output.status.success(), "{}", text(&output));
    assert!(!sandbox.path("root/etc/foo.conf.pacnew").exists());
    assert_eq!(
        std::fs::read(sandbox.path("root/etc/foo.conf")).unwrap(),
        b"shipped by version two"
    );
}

/// The accounts of a system are in no package. The menu offers neither a merge nor the package's
/// file, and their letters are refused.
#[test]
fn merge_never_replaces_a_protected_file() {
    let sandbox = Sandbox::new();
    let install = |version: &str, shipped: &str| {
        std::fs::write(
            sandbox.path(&format!("cache/accounts-{version}-x86_64.pkg.tar")),
            package_tar_with_backups(
                "accounts",
                version,
                &[("etc/passwd", shipped)],
                &["etc/passwd"],
            ),
        )
        .unwrap();
        sandbox.write_repo(&[("accounts", version, &[])]);
        let output = sandbox.run_install(&["accounts"], &[]);
        assert!(output.status.success(), "{}", text(&output));
    };
    let mine = b"root:x:0:0::/root:/bin/bash\nalice:x:1000:1000::/home/alice:/bin/bash\n";
    install("1.0.0-1", "root:x:0:0::/root:/bin/bash\n");
    std::fs::write(sandbox.path("root/etc/passwd"), mine).unwrap();
    install("2.0.0-1", "root:x:0:0::/root:/usr/bin/bash\n");

    let printed = text(&sandbox.run_merge(&[], Some("o\nm\nc\nq\n")));
    assert!(printed.contains("piko never replaces it"), "{printed}");
    assert!(printed.contains("(V)iew") && !printed.contains("(O)verwrite"), "{printed}");
    assert!(sandbox.path("root/etc/passwd.pacnew").exists(), "{printed}");
    assert_eq!(std::fs::read(sandbox.path("root/etc/passwd")).unwrap(), mine);

    let output = sandbox.run_merge(&[], Some("r\n"));
    assert!(output.status.success(), "{}", text(&output));
    assert!(!sandbox.path("root/etc/passwd.pacnew").exists());
    assert_eq!(std::fs::read(sandbox.path("root/etc/passwd")).unwrap(), mine);
}

#[test]
fn merge_remove_deletes_only_the_pacnew() {
    let sandbox = Sandbox::new();
    sandbox.install_with_backup("1.0.0-1", "shipped by version one");
    std::fs::write(sandbox.path("root/etc/foo.conf"), b"edited by the user").unwrap();
    sandbox.install_with_backup("2.0.0-1", "shipped by version two");

    let output = sandbox.run_merge(&[], Some("r\n"));

    assert!(output.status.success(), "{}", text(&output));
    assert!(!sandbox.path("root/etc/foo.conf.pacnew").exists());
    assert_eq!(std::fs::read(sandbox.path("root/etc/foo.conf")).unwrap(), b"edited by the user");
}

/// A numbered `.pacsave` has no current version to merge against, so it is named and left
/// alone. `pacdiff` warns about these once at the end too.
#[test]
fn a_numbered_pacsave_is_reported_and_never_offered() {
    let sandbox = Sandbox::new();
    sandbox.install_with_backup("1.0.0-1", "shipped by version one");
    std::fs::write(sandbox.path("root/etc/foo.conf.pacsave.1"), b"an older save").unwrap();

    let output = sandbox.run_merge(&[], Some("q\n"));

    let printed = text(&output);
    assert!(printed.contains("foo.conf.pacsave.1"), "{printed}");
    assert!(printed.contains("no current version to merge against"), "{printed}");
    assert!(!printed.contains("(V)iew"), "{printed}");
    assert_eq!(
        std::fs::read(sandbox.path("root/etc/foo.conf.pacsave.1")).unwrap(),
        b"an older save"
    );
}

/// A second removal must not write over the first save. Both are the user's own edits.
#[test]
fn a_second_removal_rotates_the_first_pacsave() {
    let sandbox = Sandbox::new();

    for edit in [b"first edit".as_slice(), b"second edit"] {
        sandbox.install_with_backup("1.0.0-1", "shipped by the package");
        std::fs::write(sandbox.path("root/etc/foo.conf"), edit).unwrap();
        let output = sandbox.run_remove(&["conf"], &["--noconfirm"], None);
        assert!(output.status.success(), "{}", text(&output));
    }

    assert_eq!(std::fs::read(sandbox.path("root/etc/foo.conf.pacsave")).unwrap(), b"second edit");
    assert_eq!(std::fs::read(sandbox.path("root/etc/foo.conf.pacsave.1")).unwrap(), b"first edit");
}

/// The recap names what this transaction wrote, and nothing else. A `.pacnew` left by an
/// earlier transaction belongs to `piko merge`.
#[test]
fn the_recap_names_only_what_this_transaction_wrote() {
    let sandbox = Sandbox::new();

    // An older pending file, from a package this transaction never touches.
    std::fs::write(
        sandbox.path("cache/other-1.0.0-1-x86_64.pkg.tar"),
        package_tar_with_backups(
            "other",
            "1.0.0-1",
            &[("etc/other.conf", "shipped")],
            &["etc/other.conf"],
        ),
    )
    .unwrap();
    sandbox.write_repo(&[("other", "1.0.0-1", &[])]);
    assert!(sandbox.run_install(&["other"], &[]).status.success());
    std::fs::write(sandbox.path("root/etc/other.conf"), b"edited long ago").unwrap();
    std::fs::write(sandbox.path("root/etc/other.conf.pacnew"), b"from an old upgrade").unwrap();

    // Now a transaction that leaves one of its own.
    sandbox.install_with_backup("1.0.0-1", "shipped by version one");
    std::fs::write(sandbox.path("root/etc/foo.conf"), b"edited by the user").unwrap();
    let printed = text(&sandbox.install_with_backup("2.0.0-1", "shipped by version two"));

    assert!(printed.contains("foo.conf.pacnew"), "{printed}");
    assert!(!printed.contains("other.conf.pacnew"), "{printed}");

    // `piko merge` on its own still lists both.
    let listed = text(&sandbox.run_merge(&["--output"], None));
    assert!(listed.contains("etc/foo.conf.pacnew"), "{listed}");
    assert!(listed.contains("etc/other.conf.pacnew"), "{listed}");
}

/// A path names a pair however it is spelled, and the rest of the list is left alone.
#[test]
fn merge_resolves_only_the_path_it_was_given() {
    let sandbox = Sandbox::new();
    sandbox.install_with_backup("1.0.0-1", "shipped by version one");
    std::fs::write(sandbox.path("root/etc/foo.conf"), b"edited by the user").unwrap();
    sandbox.install_with_backup("2.0.0-1", "shipped by version two");
    std::fs::write(sandbox.path("root/etc/spare.conf.pacnew"), b"not in the selection").unwrap();

    let listed = text(&sandbox.run_merge(&["--output", "/etc/foo.conf"], None));
    assert!(listed.contains("etc/foo.conf.pacnew"), "{listed}");
    assert!(!listed.contains("spare.conf"), "{listed}");

    let output = sandbox.run_merge(&["etc/foo.conf.pacnew"], Some("r\n"));
    assert!(output.status.success(), "{}", text(&output));
    assert!(!sandbox.path("root/etc/foo.conf.pacnew").exists());
}

/// An interactive transaction reports its configuration files and asks nothing about them.
///
/// The prompt this test drives is the install confirmation. Nothing follows it: the recap is
/// the last thing printed, and the run ends with stdin still holding an unread answer.
#[test]
fn an_interactive_transaction_reports_pending_files_without_asking() {
    let sandbox = Sandbox::new();
    sandbox.install_with_backup("1.0.0-1", "shipped by version one");
    std::fs::write(sandbox.path("root/etc/foo.conf"), b"edited by the user").unwrap();

    std::fs::write(
        sandbox.path("cache/conf-2.0.0-1-x86_64.pkg.tar"),
        package_tar_with_backups(
            "conf",
            "2.0.0-1",
            &[("etc/foo.conf", "shipped by version two")],
            &["etc/foo.conf"],
        ),
    )
    .unwrap();
    sandbox.write_repo(&[("conf", "2.0.0-1", &[])]);

    // `y` answers the install confirmation. The second line would answer a follow-up, and is
    // left unread on purpose.
    let mut child = piko_command()
        .arg("install")
        .arg("--config")
        .arg(sandbox.path("pacman.conf"))
        .arg("--root")
        .arg(sandbox.path("root"))
        .arg("--dbpath")
        .arg(sandbox.path("db"))
        .arg("--hookdir")
        .arg(sandbox.path("hooks"))
        .arg("conf")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(&mut child.stdin.take().unwrap(), b"y\nq\n").unwrap();
    let output = child.wait_with_output().unwrap();
    let printed = text(&output);

    assert!(printed.contains("Proceed with installation?"), "{printed}");
    assert!(printed.contains("Configuration files need attention"), "{printed}");
    assert!(printed.contains("Run 'piko merge' to resolve them."), "{printed}");
    assert!(!printed.contains("Resolve them now"), "{printed}");
    assert!(!printed.contains("(V)iew"), "{printed}");

    // Both files are still there, untouched.
    assert_eq!(std::fs::read(sandbox.path("root/etc/foo.conf")).unwrap(), b"edited by the user");
    assert_eq!(
        std::fs::read(sandbox.path("root/etc/foo.conf.pacnew")).unwrap(),
        b"shipped by version two"
    );
}

/// `check-updates` ends with the last refresh, and warns about each repository that refresh
/// could not check. `--quiet` keeps stdout to the names, and still warns on stderr. With
/// `--dbpath`, nothing is downloaded and the user's copies are not touched.
#[test]
fn check_updates_says_when_the_repositories_were_last_refreshed() {
    let sandbox = Sandbox::new();
    sandbox.write_repo(&[("app", "1.0.0-1", &[])]);
    let check = |extra: &[&str]| {
        piko_command()
            .arg("check-updates")
            .arg("--config")
            .arg(sandbox.path("pacman.conf"))
            .arg("--dbpath")
            .arg(sandbox.path("db"))
            .args(extra)
            .env("XDG_CACHE_HOME", sandbox.path("home"))
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let streams = |output: &Output| {
        (
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };

    // Nothing dates a refresh yet, so nothing is said.
    let (stdout, stderr) = streams(&check(&[]));
    assert!(stdout.contains("0 updates available"), "{stdout}{stderr}");
    assert!(!stdout.contains("Last refresh"), "{stdout}");

    std::fs::write(sandbox.path("db/piko-sync"), "test.db = 2026-01-02T03:04:05+0000 failed\n")
        .unwrap();
    let (stdout, stderr) = streams(&check(&[]));
    assert!(stdout.contains("Last refresh: "), "{stdout}");
    assert!(stdout.contains("by piko."), "{stdout}");
    assert!(stderr.contains("The last refresh could not check the test repository."), "{stderr}");

    let (stdout, stderr) = streams(&check(&["--quiet"]));
    assert_eq!(stdout, "");
    assert!(stderr.contains("The last refresh could not check the test repository."), "{stderr}");

    // pamac refreshed since, and may have checked it.
    std::fs::write(
        sandbox.path("pacman.log"),
        "[2026-01-03T00:00:00+0000] [PAMAC] synchronizing package lists\n",
    )
    .unwrap();
    let log = sandbox.path("pacman.log");
    let (stdout, stderr) = streams(&check(&["--logfile", log.to_str().unwrap()]));
    assert!(stdout.contains("by pamac."), "{stdout}");
    assert!(!stderr.contains("could not check"), "{stderr}");

    // The log of the configuration says nothing about another database than its own.
    let (stdout, _) = streams(&check(&[]));
    assert!(stdout.contains("by piko."), "{stdout}");
    let conf = std::fs::read_to_string(sandbox.path("pacman.conf")).unwrap();
    let own = format!("[options]\nDBPath = {}/\n", sandbox.path("db").display());
    std::fs::write(sandbox.path("pacman.conf"), conf.replace("[options]\n", &own)).unwrap();
    let (stdout, _) = streams(&check(&[]));
    assert!(stdout.contains("by pamac."), "{stdout}");

    assert!(!sandbox.path("home").exists(), "a check of named databases has no copy");
}

/// A file conflict ends with the options that release the files it lists and no other, and a
/// run with them goes through.
#[test]
fn a_file_conflict_names_the_options_that_overwrite_it() {
    let sandbox = Sandbox::new();
    write_package_with(
        &sandbox.path("cache"),
        "foo",
        "1.0.0-1",
        None,
        &[("usr/bin/tool", "new"), ("usr/bin/to*l", "new")],
    );
    sandbox.write_repo(&[("foo", "1.0.0-1", &[])]);
    let bin = sandbox.path("root/usr/bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("to*l"), "mine").unwrap();

    let seen = text(&sandbox.run_install(&["foo"], &[]));
    // The full path, escaped for the pattern, then quoted for the shell.
    let full = bin.canonicalize().unwrap().display().to_string();
    let option = format!(r"--overwrite '{full}/to\*l'");
    assert!(seen.lines().any(|line| line.trim() == option), "{seen}");

    let tool = format!("{full}/tool");
    // `usr/bin/tool` matches the pattern `usr/bin/to*l`, and was not listed. Its own conflict
    // is not released.
    std::fs::write(bin.join("tool"), "mine").unwrap();
    let pattern = r"usr/bin/to\*l";
    let output = sandbox.run_install(&["foo"], &["--overwrite", pattern]);
    let seen = text(&output);
    assert!(!output.status.success(), "{seen}");
    assert!(seen.lines().any(|line| line.trim() == format!("--overwrite {tool}")), "{seen}");

    // One pattern from the root, and one in full.
    let both = ["--overwrite", pattern, "--overwrite", &tool];
    let output = sandbox.run_install(&["foo"], &both);
    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(std::fs::read_to_string(bin.join("to*l")).unwrap(), "new");
}

/// A removal an installed package refuses says that `-c` takes that package too, and a removal
/// `-c` cannot help says nothing of it.
#[test]
fn a_refused_removal_offers_the_cascade_only_when_it_can_help() {
    const HINT: &str = "pass -c to remove the dependents too";
    let sandbox = Sandbox::new();
    write_package_with(&sandbox.path("cache"), "lib", "1.0.0-1", None, &[]);
    write_package_with(&sandbox.path("cache"), "app", "1.0.0-1", None, &[]);
    sandbox.write_repo(&[("lib", "1.0.0-1", &[]), ("app", "1.0.0-1", &[])]);
    let installed = sandbox.run_install(&["lib", "app"], &[]);
    assert!(installed.status.success(), "{}", text(&installed));
    let desc = sandbox.path("db/local/app-1.0.0-1/desc");
    let mut body = std::fs::read_to_string(&desc).unwrap();
    body.push_str("\n%DEPENDS%\nlib\n\n");
    std::fs::write(&desc, body).unwrap();

    let refused = sandbox.run_remove(&["lib"], &["--noconfirm"], None);
    assert!(!refused.status.success());
    assert!(text(&refused).contains(HINT), "{}", text(&refused));

    let unknown = sandbox.run_remove(&["nothing"], &["--noconfirm"], None);
    let seen = text(&unknown);
    assert!(seen.contains("no installed package or group named nothing"), "{seen}");
    assert!(!seen.contains(HINT), "{seen}");
}

/// `check` gives the same answer when the system refuses every new thread: the calling thread
/// then checks every package, and the progress row does not tick.
#[test]
fn check_gives_the_same_answer_when_every_thread_is_refused() {
    let sandbox = Sandbox::new();
    sandbox.set_root_dir();
    for name in ["aaa", "bbb", "ccc"] {
        let entry = sandbox.path("db/local").join(format!("{name}-1.0.0-1"));
        std::fs::create_dir_all(entry).unwrap();
    }
    let check = |refused: bool| {
        let mut command = piko_command();
        command.arg("check").arg("--config").arg(sandbox.path("pacman.conf"));
        command.arg("--dbpath").arg(sandbox.path("db")).stdin(Stdio::null());
        if refused {
            // A stack larger than the address space, so that no thread can start.
            command.env("RUST_MIN_STACK", (1_u64 << 62).to_string());
        }
        command.output().unwrap()
    };
    let (usual, refused) = (check(false), check(true));
    assert!(text(&usual).contains("bbb"), "{}", text(&usual));
    assert_eq!(text(&refused), text(&usual));
    assert_eq!(refused.status.code(), usual.status.code());
}

// ---------------------------------------------------------------------------
// `piko undo`.
// ---------------------------------------------------------------------------

impl Sandbox {
    /// Runs `piko undo`, answering its prompt with yes.
    fn run_undo(&self, extra: &[&str]) -> Output {
        piko_command()
            .arg("undo")
            .arg("--config")
            .arg(self.path("pacman.conf"))
            .arg("--root")
            .arg(self.path("root"))
            .arg("--dbpath")
            .arg(self.path("db"))
            .arg("--hookdir")
            .arg(self.path("hooks"))
            .arg("--noconfirm")
            .args(extra)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    fn run_mark(&self, args: &[&str]) -> Output {
        piko_command()
            .arg("mark")
            .arg("--config")
            .arg(self.path("pacman.conf"))
            .arg("--root")
            .arg(self.path("root"))
            .arg("--dbpath")
            .arg(self.path("db"))
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    /// Runs `piko undo`, and answers its prompt with yes once `meanwhile` returned.
    fn undo_while(&self, meanwhile: impl FnOnce()) -> Output {
        self.run_while(&["undo"], meanwhile)
    }

    /// As [`Sandbox::undo_while`], for any transaction. `args` starts with the subcommand.
    fn run_while(&self, args: &[&str], meanwhile: impl FnOnce()) -> Output {
        use std::io::{Read as _, Write as _};

        let mut child = piko_command()
            .args(args)
            .arg("--config")
            .arg(self.path("pacman.conf"))
            .arg("--root")
            .arg(self.path("root"))
            .arg("--dbpath")
            .arg(self.path("db"))
            .arg("--hookdir")
            .arg(self.path("hooks"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut asked = Vec::new();
        let mut stdout = child.stdout.take().unwrap();
        let mut byte = [0_u8; 1];
        while !asked.ends_with(b"[Y/n] ") && stdout.read(&mut byte).unwrap() == 1 {
            asked.extend(byte);
        }
        assert!(asked.ends_with(b"[Y/n] "), "{}", String::from_utf8_lossy(&asked));

        meanwhile();
        child.stdin.take().unwrap().write_all(b"y\n").unwrap();
        std::io::copy(&mut stdout, &mut std::io::sink()).unwrap();
        child.wait_with_output().unwrap()
    }

    /// Installs `name` 1.0.0-1 as a tool that writes to no log of piko. `foo` 1.0.0-1 must be
    /// installed. `date` is the `%INSTALLDATE%`.
    fn install_outside(&self, name: &str, date: &str) {
        let desc = std::fs::read_to_string(self.path("db/local/foo-1.0.0-1/desc")).unwrap();
        let (head, rest) = desc.split_once("%INSTALLDATE%\n").unwrap();
        let (_, tail) = rest.split_once('\n').unwrap();
        let entry = self.path(&format!("db/local/{name}-1.0.0-1"));
        std::fs::create_dir(&entry).unwrap();
        let desc = format!("{head}%INSTALLDATE%\n{date}\n{tail}").replace("foo", name);
        std::fs::write(entry.join("desc"), desc).unwrap();
        std::fs::write(entry.join("files"), "%FILES%\n").unwrap();
    }

    /// Runs `piko undo`, which must succeed.
    fn undone(&self) -> String {
        let output = self.run_undo(&[]);
        assert!(output.status.success(), "{}", text(&output));
        text(&output)
    }

    /// Runs `piko undo`, which must refuse and change nothing.
    fn undo_refused(&self) -> String {
        let before = self.state();
        let output = self.run_undo(&[]);
        assert!(!output.status.success(), "{}", text(&output));
        assert_eq!(self.state(), before, "a refused undo changed the system");
        text(&output)
    }

    /// Every file of the root with its contents, and each installed entry with its install reason.
    ///
    /// The other fields of `desc` differ after a round trip, `%INSTALLDATE%` among them.
    fn state(&self) -> std::collections::BTreeMap<String, String> {
        fn walk(dir: &Path, found: &mut std::collections::BTreeMap<String, String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    found.insert(path.display().to_string(), String::new());
                    walk(&path, found);
                } else {
                    let contents = std::fs::read_to_string(&path).unwrap();
                    found.insert(path.display().to_string(), contents);
                }
            }
        }
        let mut found = std::collections::BTreeMap::new();
        walk(&self.path("root"), &mut found);
        for entry in std::fs::read_dir(self.path("db/local")).unwrap() {
            let path = entry.unwrap().path();
            if let Ok(desc) = std::fs::read_to_string(path.join("desc")) {
                let reason = desc.split("%REASON%\n").nth(1).map_or("0", |rest| &rest[..1]);
                found.insert(path.display().to_string(), reason.to_owned());
            }
        }
        found
    }
}

/// Each undo leads back to the state before one more transaction: the files, the versions and the
/// install reasons. `foo` was a dependency, and `piko install --asexplicit foo` made it explicit.
#[test]
fn successive_undos_lead_back_through_each_state() {
    let sandbox = Sandbox::new();
    let cache = sandbox.path("cache");
    write_package(&cache, "1.0.0-1", None);
    write_package(&cache, "2.0.0-1", None);
    write_package_with(&cache, "bar", "1.0.0-1", None, &[("etc/bar.conf", "x")]);

    let empty = sandbox.state();
    assert!(sandbox.install("1.0.0-1", &["--asdeps"]).status.success());
    let with_foo = sandbox.state();
    assert!(sandbox.install("2.0.0-1", &["--asexplicit"]).status.success());
    let upgraded = sandbox.state();
    sandbox.write_repo(&[("bar", "1.0.0-1", &[])]);
    assert!(sandbox.run_install(&["bar"], &[]).status.success());
    assert_ne!(sandbox.state(), upgraded);

    sandbox.undone();
    assert_eq!(sandbox.state(), upgraded);
    sandbox.undone();
    assert_eq!(sandbox.state(), with_foo);
    sandbox.undone();
    assert_eq!(sandbox.state(), empty);
    assert!(sandbox.undo_refused().contains("no transaction to undo"));

    let seen = text(&run_history(&sandbox, &["--quiet"]));
    assert_eq!(seen.matches("(undone)").count(), 3, "{seen}");
}

/// The upgrade recorded that `foo` was a dependency. The user marked it as explicit since, and an
/// undo that brought the old reason back would let `foo` be removed as an orphan.
#[test]
fn an_undo_keeps_the_reason_of_a_package_marked_since() {
    let sandbox = Sandbox::new();
    let cache = sandbox.path("cache");
    write_package(&cache, "1.0.0-1", None);
    write_package(&cache, "2.0.0-1", None);
    assert!(sandbox.install("1.0.0-1", &["--asdeps"]).status.success());
    assert!(sandbox.install("2.0.0-1", &["--asdeps"]).status.success());

    let marked = sandbox.run_mark(&["--asexplicit", "foo"]);
    assert!(marked.status.success(), "{}", text(&marked));
    assert!(text(&marked).contains("foo: marked as explicitly installed"), "{}", text(&marked));
    let seen = text(&run_history(&sandbox, &["--package", "foo"]));
    assert!(seen.contains("    foo: marked as explicitly installed"), "{seen}");

    sandbox.undone();

    let desc = std::fs::read_to_string(sandbox.path("db/local/foo-1.0.0-1/desc")).unwrap();
    assert!(!desc.contains("%REASON%"), "{desc}");
}

/// `piko install --asexplicit foo` made the dependency explicit and brought no version, so the undo
/// passes over it. The reason it chose must stay, as after `piko mark`.
#[test]
fn an_undo_keeps_the_reason_that_a_reinstall_chose() {
    let sandbox = Sandbox::new();
    let cache = sandbox.path("cache");
    write_package(&cache, "1.0.0-1", None);
    write_package(&cache, "2.0.0-1", None);
    assert!(sandbox.install("1.0.0-1", &["--asdeps"]).status.success());
    assert!(sandbox.install("2.0.0-1", &["--asdeps"]).status.success());
    assert!(sandbox.install("2.0.0-1", &["--asexplicit"]).status.success());
    assert!(sandbox.history().contains("reinstalled foo 2.0.0-1\n"), "{}", sandbox.history());

    sandbox.undone();

    let desc = std::fs::read_to_string(sandbox.path("db/local/foo-1.0.0-1/desc")).unwrap();
    assert!(!desc.contains("%REASON%"), "{desc}");
}

/// The first transaction ran while the clock was in 2099. By date, it is the newest one.
#[test]
fn an_undo_takes_the_last_transaction_when_the_clock_went_back() {
    let sandbox = Sandbox::new();
    let cache = sandbox.path("cache");
    write_package_with(&cache, "old", "1.0.0-1", None, &[("usr/share/old", "x")]);
    write_package_with(&cache, "new", "1.0.0-1", None, &[("usr/share/new", "x")]);
    let empty = sandbox.state();
    sandbox.write_repo(&[("old", "1.0.0-1", &[])]);
    assert!(sandbox.run_install(&["old"], &[]).status.success());
    let date = |text: &str, at: &str| {
        let digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit() || byte == b'-');
        // `YYYY-MM-DDTHH:MM:SS+ZZZZ`, in brackets in the log and alone in the store.
        let words = text.split(' ').map(|word| {
            let bare = word.trim_start_matches('[');
            let is_date = bare.get(..10).is_some_and(digits) && bare.get(10..11) == Some("T");
            if is_date { word.replace(&bare[..4], at) } else { word.to_owned() }
        });
        words.collect::<Vec<_>>().join(" ")
    };
    for file in ["pacman.log", "db/piko-history"] {
        let text = std::fs::read_to_string(sandbox.path(file)).unwrap();
        let later: String = text.lines().map(|line| date(line, "2099") + "\n").collect();
        assert_ne!(later, text);
        std::fs::write(sandbox.path(file), later).unwrap();
    }
    let log = sandbox.log();
    let started = log.lines().find(|line| line.contains("transaction started")).unwrap();
    let started = piko_txn::history::parse_timestamp(&started[1..25]).unwrap();
    let desc = sandbox.path("db/local/old-1.0.0-1/desc");
    let text = std::fs::read_to_string(&desc).unwrap();
    let (head, rest) = text.split_once("%INSTALLDATE%\n").unwrap();
    let (_, tail) = rest.split_once('\n').unwrap();
    std::fs::write(&desc, format!("{head}%INSTALLDATE%\n{started}\n{tail}")).unwrap();
    let with_old = sandbox.state();
    sandbox.write_repo(&[("new", "1.0.0-1", &[])]);
    assert!(sandbox.run_install(&["new"], &[]).status.success());

    sandbox.undone();
    assert_eq!(sandbox.state(), with_old);
    sandbox.undone();
    assert_eq!(sandbox.state(), empty);
}

/// A declined undo changes nothing, and fails as a declined install does. A closed stdin declines.
#[test]
fn declining_the_undo_prompt_changes_nothing() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    assert!(sandbox.install("1.0.0-1", &[]).status.success());
    let before = sandbox.state();

    let output = piko_command()
        .arg("undo")
        .arg("--config")
        .arg(sandbox.path("pacman.conf"))
        .arg("--root")
        .arg(sandbox.path("root"))
        .arg("--dbpath")
        .arg(sandbox.path("db"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let seen = text(&output);

    assert!(seen.contains("[Y/n]"), "no prompt was shown:\n{seen}");
    assert_eq!(output.status.code(), Some(1), "{seen}");
    assert_eq!(sandbox.state(), before);
}

/// Another package manager can run while the user reads the plan. The undo takes the lock after
/// that, and no step of it names the new package.
#[test]
fn a_package_installed_while_the_undo_asks_stops_it() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    assert!(sandbox.install("1.0.0-1", &[]).status.success());

    let output = sandbox.undo_while(|| sandbox.install_outside("baz", "0"));

    assert!(!output.status.success());
    assert!(text(&output).contains("baz changed since the plan"), "{}", text(&output));
    assert!(sandbox.path("db/local/foo-1.0.0-1/desc").is_file());
    assert!(!sandbox.path("db/db.lck").exists());
}

/// The plan holds the reason from before the transaction. Written over the mark, it would let `foo`
/// be removed as an orphan.
#[test]
fn a_package_marked_while_the_undo_asks_stops_it() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    write_package(&sandbox.path("cache"), "2.0.0-1", None);
    assert!(sandbox.install("1.0.0-1", &["--asdeps"]).status.success());
    assert!(sandbox.install("2.0.0-1", &["--asdeps"]).status.success());

    let output = sandbox.undo_while(|| {
        let marked = sandbox.run_mark(&["--asexplicit", "foo"]);
        assert!(marked.status.success(), "{}", text(&marked));
    });

    assert!(!output.status.success());
    let seen = text(&output);
    assert!(seen.contains("the install reason of foo changed since the plan"), "{seen}");
    assert!(!sandbox.path("db/piko-journal").exists());

    sandbox.undone();
    let desc = std::fs::read_to_string(sandbox.path("db/local/foo-1.0.0-1/desc")).unwrap();
    assert!(!desc.contains("%REASON%"), "{desc}");
}

/// Each transaction upgrades `foo`, a dependency, which keeps the reason that the plan read. Written
/// over the mark, it would let `foo` be removed as an orphan.
#[test]
fn a_package_marked_while_an_upgrade_asks_stops_it() {
    let sandbox = Sandbox::new();
    let cache = sandbox.path("cache");
    write_package(&cache, "1.0.0-1", None);
    write_package(&cache, "2.0.0-1", None);
    write_package_depending_on(&cache, "app", "1.0.0-1", &["foo=2.0.0-1"]);
    assert!(sandbox.install("1.0.0-1", &["--asdeps"]).status.success());
    sandbox.write_repo(&[("foo", "2.0.0-1", &[]), ("app", "1.0.0-1", &["foo=2.0.0-1"])]);
    let mark = |reason: &str| {
        let marked = sandbox.run_mark(&[reason, "foo"]);
        assert!(marked.status.success(), "{}", text(&marked));
    };

    for args in [&["update", "--norefresh"][..], &["install", "app"], &["install", "foo"]] {
        let output = sandbox.run_while(args, || mark("--asexplicit"));
        let seen = text(&output);
        assert!(!output.status.success(), "{args:?}: {seen}");
        assert!(seen.contains("the install reason of foo changed since the plan"), "{seen}");
        assert!(sandbox.path("db/local/foo-1.0.0-1/desc").is_file(), "{args:?}");
        assert!(!sandbox.path("db/piko-journal").exists(), "{args:?}");
        mark("--asdeps");
    }

    // With `--asdeps`, the reason of the package decides nothing.
    let output = sandbox.run_while(&["install", "--asdeps", "foo"], || mark("--asexplicit"));
    assert!(output.status.success(), "{}", text(&output));
    let desc = std::fs::read_to_string(sandbox.path("db/local/foo-2.0.0-1/desc")).unwrap();
    assert!(desc.contains("%REASON%\n1\n"), "{desc}");
}

/// A dependency that the user installs by name, or from a file, keeps its reason, as with pacman:
/// marked as explicit, it would never be an orphan again. An explicit package stays explicit too.
#[test]
fn an_installed_package_keeps_its_reason_when_it_is_named() {
    let sandbox = Sandbox::new();
    let cache = sandbox.path("cache");
    write_package(&cache, "1.0.0-1", None);
    write_package(&cache, "2.0.0-1", None);
    let file = cache.join("foo-1.0.0-1-x86_64.pkg.tar").display().to_string();
    let is_dependency = |version: &str| {
        let desc = sandbox.path(&format!("db/local/foo-{version}/desc"));
        std::fs::read_to_string(desc).unwrap().contains("%REASON%\n1\n")
    };

    for (flag, dependency) in [("--asdeps", true), ("--asexplicit", false)] {
        assert!(sandbox.install("1.0.0-1", &[flag]).status.success());
        assert_eq!(is_dependency("1.0.0-1"), dependency, "{flag}");

        assert!(sandbox.install("1.0.0-1", &[]).status.success());
        assert_eq!(is_dependency("1.0.0-1"), dependency, "{flag}: a reinstall");
        assert!(sandbox.install("2.0.0-1", &[]).status.success());
        assert_eq!(is_dependency("2.0.0-1"), dependency, "{flag}: an upgrade");
        assert!(sandbox.run_install(&[&file], &[]).status.success());
        assert_eq!(is_dependency("1.0.0-1"), dependency, "{flag}: a downgrade from a file");
    }
}

/// The sweep of `-s` takes `foo` because it is a dependency. Without `-s`, no reason decides what is
/// removed, so a mark stops nothing.
#[test]
fn a_package_marked_while_a_sweep_asks_stops_it() {
    let sandbox = Sandbox::new();
    let cache = sandbox.path("cache");
    write_package(&cache, "1.0.0-1", None);
    write_package_depending_on(&cache, "app", "1.0.0-1", &["foo"]);
    sandbox.write_repo(&[("foo", "1.0.0-1", &[]), ("app", "1.0.0-1", &["foo"])]);
    assert!(sandbox.run_install(&["app"], &[]).status.success());
    let mark = |reason: &str, name: &str| {
        let marked = sandbox.run_mark(&[reason, name]);
        assert!(marked.status.success(), "{}", text(&marked));
    };

    let output = sandbox.run_while(&["remove", "-s", "app"], || mark("--asexplicit", "foo"));
    let seen = text(&output);
    assert!(!output.status.success(), "{seen}");
    assert!(seen.contains("the install reason of foo changed since the plan"), "{seen}");
    for name in ["app", "foo"] {
        assert!(sandbox.path(&format!("db/local/{name}-1.0.0-1/desc")).is_file(), "{name}");
    }
    assert!(!sandbox.path("db/piko-journal").exists());

    let output = sandbox.run_while(&["remove", "app"], || mark("--asdeps", "app"));
    assert!(output.status.success(), "{}", text(&output));
    assert!(!sandbox.path("db/local/app-1.0.0-1").exists());
    assert!(sandbox.path("db/local/foo-1.0.0-1/desc").is_file());
}

/// `mark` takes exactly one reason, and says which names stopped it.
#[test]
fn a_mark_names_what_it_did_or_why_it_refused() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    assert!(sandbox.install("1.0.0-1", &[]).status.success());
    let before = sandbox.state();

    for args in [&["foo"][..], &["--asdeps", "--asexplicit", "foo"], &["--asdeps"]] {
        assert_eq!(sandbox.run_mark(args).status.code(), Some(2), "{args:?}");
    }
    let refused = sandbox.run_mark(&["--asdeps", "foo", "nosuch", "fo*"]);
    assert!(!refused.status.success());
    assert!(text(&refused).contains("Error: not installed: nosuch, fo*"), "{}", text(&refused));
    assert_eq!(sandbox.state(), before);

    let already = sandbox.run_mark(&["--asexplicit", "foo"]);
    assert!(already.status.success());
    let seen = text(&already);
    assert!(seen.contains("foo: already marked as explicitly installed"), "{seen}");
}

/// A removed package comes back with the reason it had. Its edited configuration stays in the
/// `.pacsave`, which the undo names.
#[test]
fn undoing_a_removal_brings_the_package_back() {
    let sandbox = Sandbox::new();
    assert!(sandbox.install_with_backup("1.0.0-1", "shipped").status.success());
    let conf = sandbox.path("root/etc/foo.conf");
    std::fs::write(&conf, "edited").unwrap();
    assert!(sandbox.run_remove(&["conf"], &["--noconfirm"], None).status.success());
    assert!(!conf.exists());

    let seen = sandbox.undone();

    assert_eq!(std::fs::read_to_string(&conf).unwrap(), "shipped");
    let saved = sandbox.path("root/etc/foo.conf.pacsave");
    assert_eq!(std::fs::read_to_string(&saved).unwrap(), "edited");
    assert!(seen.contains(&saved.display().to_string()), "{seen}");
    assert!(sandbox.path("db/local/conf-1.0.0-1/desc").is_file());
}

/// A history written before the install reasons were recorded still undoes a removal. The package
/// comes back as explicit, and the user is told.
#[test]
fn a_removal_with_no_recorded_reason_comes_back_as_explicit() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    assert!(sandbox.install("1.0.0-1", &["--asdeps"]).status.success());
    assert!(sandbox.run_remove(&["foo"], &["--noconfirm", "--nosave"], None).status.success());
    let old: String = sandbox
        .history()
        .lines()
        .filter(|line| !line.starts_with("former ") && !line.starts_with("destroyed"))
        .map(|line| format!("{line}\n"))
        .collect();
    std::fs::write(sandbox.path("db/piko-history"), old).unwrap();

    let seen = sandbox.undone();

    assert!(seen.contains("come back as explicitly installed: foo\n"), "{seen}");
    assert!(seen.contains("files that the history does not name"), "{seen}");
    let desc = std::fs::read_to_string(sandbox.path("db/local/foo-1.0.0-1/desc")).unwrap();
    assert!(!desc.contains("%REASON%\n1"), "{desc}");
}

/// Every missing version is named at once, and nothing is undone in part.
#[test]
fn an_undo_with_a_version_missing_from_the_cache_is_refused() {
    let sandbox = Sandbox::new();
    let cache = sandbox.path("cache");
    for name in ["foo", "bar"] {
        for version in ["1.0.0-1", "2.0.0-1"] {
            write_package_with(&cache, name, version, None, &[]);
        }
    }
    sandbox.write_repo(&[("foo", "1.0.0-1", &[]), ("bar", "1.0.0-1", &[])]);
    assert!(sandbox.run_install(&["foo", "bar"], &[]).status.success());
    sandbox.write_repo(&[("foo", "2.0.0-1", &[]), ("bar", "2.0.0-1", &[])]);
    assert!(sandbox.run_update(&[], &["--norefresh"]).status.success());
    std::fs::remove_file(cache.join("foo-1.0.0-1-x86_64.pkg.tar")).unwrap();
    std::fs::remove_file(cache.join("bar-1.0.0-1-x86_64.pkg.tar")).unwrap();

    let seen = sandbox.undo_refused();

    assert!(seen.contains("foo-1.0.0-1") && seen.contains("bar-1.0.0-1"), "{seen}");
}

#[test]
fn a_transaction_of_pacman_stops_the_undo() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    assert!(sandbox.install("1.0.0-1", &[]).status.success());
    let log = sandbox.log()
        + "[2099-01-01T00:00:00+0000] [ALPM] transaction started\n\
           [2099-01-01T00:00:00+0000] [ALPM] installed baz (1-1)\n\
           [2099-01-01T00:00:00+0000] [ALPM] transaction completed\n";
    std::fs::write(sandbox.path("pacman.log"), log).unwrap();

    let seen = sandbox.undo_refused();

    assert!(seen.contains("run by another tool"), "{seen}");
}

/// A package installed later by a tool that writes to another log can be built against what the
/// undo takes away.
#[test]
fn a_package_installed_outside_the_history_stops_the_undo() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    assert!(sandbox.install("1.0.0-1", &[]).status.success());
    sandbox.install_outside("baz", "4070908800");

    let seen = sandbox.undo_refused();

    assert!(seen.contains("baz changed after the transaction"), "{seen}");
}

/// The clock of the other tool was behind, or its date cannot be read, or it removed a package,
/// which leaves no date.
#[test]
fn a_change_that_no_date_shows_stops_the_undo() {
    const MISMATCH: &str = "the installed packages do not match the history of the transaction";
    let sandbox = Sandbox::new();
    let cache = sandbox.path("cache");
    write_package_with(&cache, "bar", "1.0.0-1", None, &[("usr/share/bar", "x")]);
    write_package(&cache, "1.0.0-1", None);
    sandbox.write_repo(&[("bar", "1.0.0-1", &[])]);
    assert!(sandbox.run_install(&["bar"], &[]).status.success());
    assert!(sandbox.install("1.0.0-1", &[]).status.success());

    for date in ["978307200", "no date"] {
        sandbox.install_outside("baz", date);
        let seen = sandbox.undo_refused();
        assert!(seen.contains(MISMATCH), "{date}: {seen}");
        std::fs::remove_dir_all(sandbox.path("db/local/baz-1.0.0-1")).unwrap();
    }

    let bar = sandbox.path("db/local/bar-1.0.0-1");
    std::fs::rename(&bar, sandbox.path("bar")).unwrap();
    let seen = sandbox.undo_refused();
    assert!(seen.contains(MISMATCH), "{seen}");

    std::fs::rename(sandbox.path("bar"), &bar).unwrap();
    sandbox.undone();
}

/// The history of an older build does not identify the installed packages, so only a date can show
/// a change.
#[test]
fn an_unreadable_date_stops_the_undo_of_an_older_record() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    assert!(sandbox.install("1.0.0-1", &[]).status.success());
    let history = sandbox.history();
    let older: Vec<&str> = history.lines().filter(|line| !line.starts_with("set-before")).collect();
    assert_ne!(older.len(), history.lines().count());
    std::fs::write(sandbox.path("db/piko-history"), older.join("\n") + "\n").unwrap();
    sandbox.install_outside("baz", "no date");

    let seen = sandbox.undo_refused();
    assert!(seen.contains("the install date of baz cannot be read"), "{seen}");

    std::fs::remove_dir_all(sandbox.path("db/local/baz-1.0.0-1")).unwrap();
    sandbox.undone();
}

/// An install deletes a cached package whose signature is refused, to download it again. The undo
/// has nowhere to download it from.
#[test]
fn a_package_the_undo_refuses_stays_in_the_cache() {
    let sandbox = Sandbox::new();
    let cache = sandbox.path("cache");
    write_package(&cache, "1.0.0-1", None);
    write_package(&cache, "2.0.0-1", None);
    assert!(sandbox.install("1.0.0-1", &[]).status.success());
    assert!(sandbox.install("2.0.0-1", &[]).status.success());
    sandbox.require_signatures();
    let old = cache.join("foo-1.0.0-1-x86_64.pkg.tar");

    let seen = sandbox.undo_refused();
    assert!(seen.contains("it is not signed"), "{seen}");

    std::fs::write(cache.join("foo-1.0.0-1-x86_64.pkg.tar.sig"), b"not a signature").unwrap();
    sandbox.undo_refused();
    assert!(old.is_file(), "the only copy of the old version was deleted");
}

/// `HoldPkg` asks before a removal, and an undo can remove. An unattended run cannot answer.
#[test]
fn an_undo_that_removes_a_held_package_is_refused_unattended() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    assert!(sandbox.install("1.0.0-1", &[]).status.success());
    sandbox.set_hold_pkg("foo");
    assert!(sandbox.undo_refused().contains("HoldPkg"));
}

#[test]
fn the_preview_of_an_undo_names_its_steps_and_changes_nothing() {
    let sandbox = Sandbox::new();
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    write_package(&sandbox.path("cache"), "2.0.0-1", None);
    assert!(sandbox.install("1.0.0-1", &[]).status.success());
    assert!(sandbox.install("2.0.0-1", &[]).status.success());
    sandbox.set_root_dir();
    let before = (sandbox.state(), sandbox.history(), sandbox.log());

    let output = piko_command()
        .args(["plan", "--undo", "--config"])
        .arg(sandbox.path("pacman.conf"))
        .arg("--dbpath")
        .arg(sandbox.path("db"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let seen = text(&output);

    assert!(output.status.success(), "{seen}");
    assert!(seen.contains("downgrade") && seen.contains("1.0.0-1"), "{seen}");
    assert_eq!((sandbox.state(), sandbox.history(), sandbox.log()), before);

    // The progress names the direction that the plan names.
    let seen = sandbox.undone();
    assert!(seen.contains("Downgrading foo") && !seen.contains("Updating foo"), "{seen}");
}

impl Sandbox {
    /// Ships `usr/share/app/data` in `app`, and lists it in the repository.
    fn write_app(&self) {
        let files = [("usr/share/app/data", "packaged")];
        write_package_with(&self.path("cache"), "app", "1.0.0-1", None, &files);
        self.write_repo(&[("app", "1.0.0-1", &[])]);
    }
}

/// No package holds what `--overwrite` replaced, nor the edits that `--nosave` deleted. The undo
/// names each file before it asks.
#[test]
fn an_undo_names_the_files_that_do_not_come_back() {
    let sandbox = Sandbox::new();
    assert!(sandbox.install_with_backup("1.0.0-1", "shipped").status.success());
    let conf = sandbox.path("root/etc/foo.conf");
    std::fs::write(&conf, "edited").unwrap();
    let removed = sandbox.run_remove(&["conf"], &["--noconfirm", "--nosave"], None);
    assert!(removed.status.success(), "{}", text(&removed));
    assert!(sandbox.history().contains("destroyed etc/foo.conf\n"), "{}", sandbox.history());

    let seen = sandbox.undone();
    assert!(seen.contains(&format!("does not come back: {}\n", conf.display())), "{seen}");
    assert_eq!(std::fs::read_to_string(&conf).unwrap(), "shipped");

    let data = sandbox.path("root/usr/share/app/data");
    sandbox.write_app();
    std::fs::create_dir_all(data.parent().unwrap()).unwrap();
    std::fs::write(&data, "mine").unwrap();
    let installed = sandbox.run_install(&["app"], &["--overwrite", "*"]);
    assert!(installed.status.success(), "{}", text(&installed));

    let seen = sandbox.undone();
    assert!(seen.contains(&format!("does not come back: {}\n", data.display())), "{seen}");
    assert!(!data.exists());
}

/// A configuration file merged for the newer version stays as it is, and the previous version can
/// fail to read it. A `.pacnew` that still waits tells that nothing was merged, and the undo writes
/// the one of the previous version over it.
#[test]
fn an_undo_warns_of_a_configuration_file_merged_since() {
    let sandbox = Sandbox::new();
    let conf = sandbox.path("root/etc/foo.conf");
    let warning = format!("can read them: {}\n", conf.display());
    assert!(sandbox.install_with_backup("1.0.0-1", "one").status.success());
    std::fs::write(&conf, "edited").unwrap();
    assert!(sandbox.install_with_backup("2.0.0-1", "two").status.success());

    let waiting = sandbox.undone();
    assert!(!waiting.contains(&warning), "{waiting}");
    assert!(waiting.contains("only the packages change"), "{waiting}");
    let pacnew = sandbox.path("root/etc/foo.conf.pacnew");
    let left = format!(
        "can replace a .pacnew with the one of the previous version: {}\n",
        pacnew.display()
    );
    assert!(waiting.contains(&left), "{waiting}");
    assert_eq!(std::fs::read_to_string(&pacnew).unwrap(), "one");

    std::fs::remove_file(&pacnew).unwrap();
    assert!(sandbox.install_with_backup("2.0.0-1", "two").status.success());
    std::fs::remove_file(&pacnew).unwrap();
    std::fs::write(&conf, "edited for two").unwrap();

    let merged = sandbox.undone();
    assert!(merged.contains(&warning), "{merged}");
    assert_eq!(std::fs::read_to_string(&conf).unwrap(), "edited for two");
}

/// The undo replaces a `.pacnew` that the user took whole, and moves away the file of a package it
/// removes. No previous version reads either one.
#[test]
fn an_undo_does_not_warn_of_a_configuration_file_it_does_not_keep() {
    let sandbox = Sandbox::new();
    let conf = sandbox.path("root/etc/foo.conf");
    let pacnew = sandbox.path("root/etc/foo.conf.pacnew");
    std::fs::create_dir_all(conf.parent().unwrap()).unwrap();
    std::fs::write(&conf, "mine").unwrap();
    assert!(sandbox.install_with_backup("1.0.0-1", "one").status.success());
    std::fs::remove_file(&pacnew).unwrap();
    assert!(sandbox.install_with_backup("2.0.0-1", "two").status.success());
    std::fs::rename(&pacnew, &conf).unwrap();

    let replaced = sandbox.undone();
    assert!(!replaced.contains("can read them"), "{replaced}");
    assert_eq!(std::fs::read_to_string(&conf).unwrap(), "one");

    std::fs::write(&conf, "edited").unwrap();
    let removed = sandbox.undone();
    assert!(!removed.contains("can read them"), "{removed}");
    assert!(!conf.exists());
}

/// Neither letting a package be removed nor leaving one out is an option of an undo, so the refusal
/// offers no such change.
#[test]
fn a_broken_former_state_refuses_the_undo() {
    let sandbox = Sandbox::new();
    write_package_depending_on(&sandbox.path("cache"), "app", "1.0.0-1", &["foo"]);
    write_package(&sandbox.path("cache"), "1.0.0-1", None);
    sandbox.write_repo(&[("app", "1.0.0-1", &["foo"]), ("foo", "1.0.0-1", &[])]);
    assert!(sandbox.run_install(&["app"], &[]).status.success());
    assert!(sandbox.run_remove(&["foo"], &["--nodeps", "--noconfirm"], None).status.success());
    assert!(sandbox.run_install(&["foo"], &[]).status.success());

    let seen = sandbox.undo_refused();

    assert!(seen.contains("does not go back to such a state"), "{seen}");
    assert!(seen.contains("app 1.0.0-1 (installed) requires foo"), "{seen}");
    assert!(!seen.contains("Try:"), "{seen}");
}

/// An undo can overwrite a file too, and an empty `destroyed` line would say that it did not.
#[test]
fn the_history_names_a_file_that_an_undo_overwrites() {
    let sandbox = Sandbox::new();
    let data = sandbox.path("root/usr/share/app/data");
    sandbox.write_app();
    assert!(sandbox.run_install(&["app"], &[]).status.success());
    assert!(sandbox.run_remove(&["app"], &["--noconfirm"], None).status.success());
    std::fs::create_dir_all(data.parent().unwrap()).unwrap();
    std::fs::write(&data, "newer").unwrap();
    assert!(!sandbox.history().contains("destroyed usr/share/app/data"), "{}", sandbox.history());

    let output = sandbox.run_undo(&["--overwrite", "*"]);

    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(std::fs::read_to_string(&data).unwrap(), "packaged");
    assert!(sandbox.history().contains("destroyed usr/share/app/data\n"), "{}", sandbox.history());
}

/// A killed undo writes nothing to the store, and can have completed a step that no record names.
/// Only the log and the journal say that it was an undo. The report must send the user to
/// `piko undo`, never to an install by name, which brings the newer versions back.
#[test]
fn a_killed_undo_is_finished_by_the_commands_of_the_report() {
    let sandbox = Sandbox::new();
    let cache = sandbox.path("cache");
    let install = |version: &str| {
        for name in ["foo", "bar"] {
            let file = format!("usr/share/{name}");
            write_package_with(&cache, name, version, None, &[(&file, version)]);
        }
        sandbox.write_repo(&[("foo", version, &[]), ("bar", version, &[])]);
        assert!(sandbox.run_install(&["foo", "bar"], &[]).status.success());
    };
    install("1.0.0-1");
    let before = sandbox.state();
    install("2.0.0-1");

    let log = std::fs::read_to_string(sandbox.path("pacman.log")).unwrap();
    let id = log.rsplit("(id ").next().unwrap().split(')').next().unwrap().to_owned();
    let store = std::fs::read(sandbox.path("db/piko-history")).unwrap();
    // The records of a complete undo are cut after its start.
    sandbox.undone();
    std::fs::write(sandbox.path("db/piko-history"), store).unwrap();
    let full = std::fs::read_to_string(sandbox.path("pacman.log")).unwrap();
    let line = format!("undoing transaction {id}\n");
    let cut = full.find(&line).unwrap() + line.len();
    std::fs::write(sandbox.path("pacman.log"), &full[..cut]).unwrap();
    std::fs::write(
        sandbox.path("db/piko-journal"),
        format!(
            "piko-journal 1\nroot {}\ndbpath {}\nundoes {id}\n\
             step 0 install foo-1.0.0-1-x86_64.pkg.tar\nreason 0 explicit\n\
             step 1 install bar-1.0.0-1-x86_64.pkg.tar\nreason 1 explicit\nbegin\ndone 0\n",
            sandbox.path("root").display(),
            sandbox.path("db").display()
        ),
    )
    .unwrap();

    let report = piko_command()
        .args(["report", "--config"])
        .arg(sandbox.path("pacman.conf"))
        .arg("--dbpath")
        .arg(sandbox.path("db"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let seen = text(&report);
    let commands: Vec<&str> = seen.lines().filter(|line| line.contains("  piko ")).collect();
    assert!(matches!(commands.as_slice(), [only] if only.contains(" undo --root ")), "{seen}");

    std::fs::remove_file(sandbox.path("db/piko-journal")).unwrap();
    sandbox.undone();
    assert_eq!(sandbox.state(), before);
    let seen = text(&run_history(&sandbox, &["--quiet"]));
    assert_eq!(seen.matches("(undone)").count(), 1, "{seen}");
}
