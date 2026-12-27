//! The services that still run old versions of the files a transaction replaced, and their
//! restart.
//!
//! A program keeps the libraries it loaded for as long as it runs. After an update, a service
//! goes on with the old code, security flaws included, until it restarts. libalpm says nothing
//! about this. [`crate::Report::stale`] names the services, and [`restart`] restarts them, so
//! that the user does not have to restart the system.
//!
//! # How a program is found
//!
//! The kernel lists in `/proc/<pid>/maps` the files a process has in memory, and marks one that
//! was deleted or replaced with ` (deleted)`. A process runs an old version when such a file is
//! below `/usr` and is mapped as code. A data file is not enough: a cache or a font is replaced
//! under many programs that work as before. So a service in Python or Perl of which only the
//! scripts changed is not found: an interpreter maps no script.
//!
//! The first `.service` in `/proc/<pid>/cgroup` is the service of the process. A process of a
//! container has another root, and its files are not the ones of this system.
//!
//! # What is never restarted
//!
//! A restart must not end the session of the user or cut the system off from its bus. So these
//! only set [`Stale::others`]: the display manager, the login prompts, the system bus,
//! `systemd-logind`, the service piko runs in, and every program of a session. A service with no
//! unit file on disk is one of them too. `systemd-run` made it, or its package was removed, and
//! systemd cannot start it again.
//!
//! `systemctl show` names two more. A `Type=oneshot` service does one job, such as a backup, and a
//! restart cuts the job and runs it again. systemd refuses to stop a service with
//! `RefuseManualStop=yes`, such as `auditd`. A drop-in can set both, so piko asks systemd and does
//! not read the unit file. A service that systemd does not describe is not restarted.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use piko_db::{Limit, Limits, fs_util};
use piko_i18n::Message;

use crate::error::Result;
use crate::exec::{Command, Outcome, Runner};
use crate::hook::Summary;

/// The program that restarts the services.
const SYSTEMCTL: &str = "/usr/bin/systemctl";

/// The link that names the display manager, relative to the root.
const DISPLAY_MANAGER: &str = "etc/systemd/system/display-manager.service";

/// Where a unit file is, for a service that systemd can start again. `/run/systemd/transient` is
/// left out: a service of `systemd-run` ends with its first stop.
const UNIT_DIRS: [&str; 7] = [
    "etc/systemd/system",
    "run/systemd/system",
    "run/systemd/generator",
    "run/systemd/generator.early",
    "run/systemd/generator.late",
    "usr/local/lib/systemd/system",
    "usr/lib/systemd/system",
];

/// The services that are never restarted. A name that ends with `@` covers each instance.
const NEVER: [&str; 11] = [
    "autovt@",
    "console-getty.service",
    "container-getty@",
    "dbus-broker.service",
    "dbus.service",
    "getty@",
    "kmsconvt@",
    "ly@",
    "piko-daemon.service",
    "serial-getty@",
    "systemd-logind.service",
];

/// The longest name systemd gives a unit.
const MAX_UNIT_NAME: usize = 255;

/// The programs that run old versions of files that were replaced.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub struct Stale {
    /// The services that [`restart`] can restart, sorted, as `systemctl` names them.
    pub services: Vec<String>,
    /// Whether other programs run old versions too. They do until the user closes them, logs out
    /// or restarts the system. [`crate::Report::stale_note`] says so.
    pub others: bool,
}

/// The sentence that says why `outcome`, which [`restart`] returned, is a failure, or `None` when
/// each service restarted. The output of `systemctl` names the services that did not.
#[must_use]
pub fn problem(outcome: &Outcome) -> Option<Message> {
    let failed = !outcome.succeeded();
    failed.then(|| Message::new("txn-services-not-restarted").arg("outcome", outcome.describe()))
}

/// Restarts those of `services` that still run old versions, and returns what `systemctl` did,
/// or `None` when none of them does.
///
/// The running programs are read again, so a name that is not a service to restart is never
/// passed on, whoever sent it. Nothing runs in a `root` other than the one of the running
/// system, and the answer is `None` there. `on_line` is called with each line that `systemctl`
/// prints. The call returns once each service has restarted or failed.
///
/// # Errors
///
/// [`crate::Error::Io`] when `systemctl` cannot be run or waited for. A service that does not
/// start again is an [`Outcome`] that did not succeed.
pub fn restart(
    root: &Path,
    services: &[String],
    on_line: &mut dyn FnMut(&str),
) -> Result<Option<Outcome>> {
    if crate::restart::running(root).is_none() {
        return Ok(None);
    }
    let services = self::chosen(self::scan(root, &|_| true), services);
    if services.is_empty() {
        return Ok(None);
    }
    let answer = self::describe(root, &services)?;
    let services = self::restartable(services, &answer.output);
    if services.is_empty() {
        // `None` says that nothing runs an old version, which a failed question does not show.
        return Ok((!answer.succeeded()).then_some(answer));
    }
    let command = Command::new(SYSTEMCTL).arg("restart").arg("--");
    let command = services.into_iter().fold(command, Command::arg);
    Runner::new(root)?.run(&command, on_line).map(Some)
}

/// The programs that run a file `transaction` replaced or removed, on the running system, whose
/// root is `root`.
pub(crate) fn left_by(transaction: &Summary, root: &Path) -> Stale {
    let Stale { services, others } = self::found(transaction, root);
    if services.is_empty() {
        return Stale { services, others };
    }
    let count = services.len();
    // Without an answer no service is offered: `systemctl` could not restart it either.
    let answer = self::describe(root, &services).map(|answer| answer.output).unwrap_or_default();
    let services = self::restartable(services, &answer);
    Stale { others: others || services.len() < count, services }
}

/// What [`left_by`] finds before it asks systemd about the services.
///
/// Only the files of this transaction count. Otherwise each transaction would ask again about a
/// service that the user chose to leave alone, and the one after an update of `glibc` would name
/// every service. An update of `glibc` or `systemd` itself calls for a restart of the system, and
/// a transaction that installs nothing leaves no new version to run.
fn found(transaction: &Summary, root: &Path) -> Stale {
    let added = &transaction.added;
    if added.is_empty() || crate::restart::concerns_every_program(added) {
        return Stale::default();
    }
    let replaced: HashSet<&str> = (added.iter())
        .filter(|package| package.replaces_installed)
        .map(|package| &package.old_files)
        .chain(transaction.removed.iter().map(|package| &package.files))
        .flatten()
        .map(String::as_str)
        .collect();
    if replaced.is_empty() {
        return Stale::default();
    }
    self::scan(root, &|path| replaced.contains(path))
}

/// Those of the services of `stale` that `asked` names.
fn chosen(stale: Stale, asked: &[String]) -> Vec<String> {
    stale.services.into_iter().filter(|service| asked.contains(service)).collect()
}

/// Asks systemd for the properties of `services` that [`restartable`] reads.
fn describe(root: &Path, services: &[String]) -> Result<Outcome> {
    let command = Command::new(SYSTEMCTL).arg("show").arg("--property=Id,Type,RefuseManualStop");
    let command = services.iter().fold(command.arg("--"), Command::arg);
    Runner::new(root)?.run(&command, &mut |_| {})
}

/// Those of `services` that `answer`, the lines of [`describe`], says a restart does not harm: not
/// a `Type=oneshot` service, and one that systemd agrees to stop.
///
/// systemd separates the services with an empty line, and gives the properties in its own order. It
/// leaves `Type` empty for a unit that it did not load.
fn restartable(services: Vec<String>, answer: &[String]) -> Vec<String> {
    let accepted: HashSet<&str> = answer
        .split(|line| line.is_empty())
        .filter_map(|properties| {
            let value = |name: &str| {
                properties.iter().find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
            };
            let kind = value("Type").filter(|kind| !kind.is_empty())?;
            let accepts = kind != "oneshot" && value("RefuseManualStop") == Some("no");
            value("Id").filter(|_| accepts)
        })
        .collect();
    services.into_iter().filter(|service| accepted.contains(service.as_str())).collect()
}

/// Reads the processes of the system at `root`, and keeps those that run a deleted file below
/// `/usr` for which `counts` is true. It takes the path relative to the root.
///
/// A process that ends during the scan, or that this user cannot read, is left out. So is piko.
fn scan(root: &Path, counts: &dyn Fn(&str) -> bool) -> Stale {
    let proc = root.join("proc");
    let (Ok(entries), Some(system)) = (std::fs::read_dir(&proc), self::identity(root)) else {
        return Stale::default();
    };
    let never = NeverRestarted::read(root);
    let own = std::process::id().to_string();
    let mut services = BTreeSet::new();
    let mut others = false;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().filter(|name| name.bytes().all(|b| b.is_ascii_digit()))
        else {
            continue;
        };
        let process = proc.join(pid);
        if pid == own
            || !self::runs_old_code(&process, counts)
            || self::identity(&process.join("root")) != Some(system)
        {
            continue;
        }
        match self::service_of(&process) {
            Some(service) if !never.holds(&service) && self::has_unit_file(root, &service) => {
                services.insert(service);
            }
            _ => others = true,
        }
    }
    Stale { services: services.into_iter().collect(), others }
}

/// The device and the inode of `path`, which tell whether two paths are one directory.
fn identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt as _;
    std::fs::metadata(path).map(|metadata| (metadata.dev(), metadata.ino())).ok()
}

/// Reads the file `name` of the process whose `/proc` directory is `process`.
fn read(process: &Path, name: &str) -> Option<Vec<u8>> {
    let max = Limits::default().get(Limit::Process);
    fs_util::read_capped(&process.join(name), Limit::Process, max).ok()
}

/// Whether the process whose `/proc` directory is `process` runs a deleted file that `counts`.
fn runs_old_code(process: &Path, counts: &dyn Fn(&str) -> bool) -> bool {
    self::read(process, "maps").is_some_and(|maps| {
        maps.split(|&byte| byte == b'\n').filter_map(self::deleted_code).any(counts)
    })
}

/// The file that one line of `maps` names, relative to the root, when it is deleted, below
/// `/usr`, and mapped as code.
///
/// A line is `<range> <permissions> <offset> <device> <inode> <spaces> <path>`.
fn deleted_code(line: &[u8]) -> Option<&str> {
    let mut fields = std::str::from_utf8(line).ok()?.splitn(6, ' ');
    let permissions = fields.nth(1)?;
    let path = fields.nth(3)?.trim_start().strip_suffix(" (deleted)")?.strip_prefix('/')?;
    (permissions.contains('x') && path.starts_with("usr/")).then_some(path)
}

/// The system service that the process whose `/proc` directory is `process` belongs to.
///
/// `None` for a program of a session, for one that systemd did not start as a service, and for a
/// name that systemd does not give. A user can create groups with any name, but only below
/// `user.slice`.
fn service_of(process: &Path) -> Option<String> {
    let groups = self::read(process, "cgroup")?;
    let groups = std::str::from_utf8(&groups).ok()?;
    let path = groups.lines().find_map(|line| line.strip_prefix("0::/"))?;
    if path.split('/').next() == Some("user.slice") {
        return None;
    }
    let group = path.split('/').find(|group| group.ends_with(".service"))?;
    // systemd puts `_` before a name that the kernel could take for a file of its own.
    let service = group.strip_prefix('_').unwrap_or(group);
    let is_a_unit_name = service.len() <= MAX_UNIT_NAME
        && service.bytes().all(|b| b.is_ascii_alphanumeric() || b":-_.\\@".contains(&b));
    is_a_unit_name.then(|| service.to_owned())
}

/// Whether systemd can start `service` again: its unit file, or the one of its template, is
/// installed. A masked unit is a link to `/dev/null`, which is not a regular file.
fn has_unit_file(root: &Path, service: &str) -> bool {
    let template = service.split_once('@').map(|(name, _)| format!("{name}@.service"));
    let installed = |name: &str| UNIT_DIRS.iter().any(|dir| root.join(dir).join(name).is_file());
    installed(service) || template.is_some_and(|name| installed(&name))
}

/// The services of this system that are never restarted: [`NEVER`], and the two whose name
/// depends on the system.
struct NeverRestarted {
    display_manager: Option<String>,
    /// The service piko runs in.
    own: Option<String>,
}

impl NeverRestarted {
    fn read(root: &Path) -> Self {
        let file_name = |path: PathBuf| Some(path.file_name()?.to_str()?.to_owned());
        Self {
            display_manager: std::fs::read_link(root.join(DISPLAY_MANAGER))
                .ok()
                .and_then(file_name),
            own: self::service_of(&root.join("proc/self")),
        }
    }

    fn holds(&self, service: &str) -> bool {
        let template = service.split_inclusive('@').next().unwrap_or(service);
        NEVER.iter().any(|name| *name == service || *name == template)
            || [&self.display_manager, &self.own].into_iter().flatten().any(|name| name == service)
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;
    use crate::hook::trigger::{Added, Removed};

    const OLD_SSL: &str =
        "7f0000000000-7f0000001000 r-xp 00001000 00:1b 4242      /usr/lib/libssl.so.3 (deleted)\n";

    /// A root with the `/proc` and the unit files of a system.
    struct System(tempfile::TempDir);

    impl System {
        fn new() -> Self {
            let system = Self(tempfile::tempdir().unwrap());
            std::fs::create_dir_all(system.path("proc")).unwrap();
            system
        }

        fn path(&self, path: &str) -> PathBuf {
            self.0.path().join(path)
        }

        fn unit(&self, dir: &str, name: &str) {
            std::fs::create_dir_all(self.path(dir)).unwrap();
            std::fs::write(self.path(dir).join(name), "[Service]\n").unwrap();
        }

        fn process(&self, pid: &str, cgroup: &str, maps: &str) {
            let process = self.path("proc").join(pid);
            std::fs::create_dir_all(&process).unwrap();
            std::fs::write(process.join("cgroup"), format!("0::{cgroup}\n")).unwrap();
            std::fs::write(process.join("maps"), maps).unwrap();
            std::os::unix::fs::symlink(self.0.path(), process.join("root")).unwrap();
        }

        /// A service with a unit file, whose process maps an old library.
        fn service(&self, pid: &str, name: &str) {
            self.unit("usr/lib/systemd/system", name);
            self.process(pid, &format!("/system.slice/{name}"), OLD_SSL);
        }

        fn scan(&self) -> (Vec<String>, bool) {
            let stale = self::scan(self.0.path(), &|_| true);
            (stale.services, stale.others)
        }
    }

    #[test]
    fn a_service_that_runs_a_replaced_library_is_found_once() {
        let system = System::new();
        system.service("4000101", "sshd.service");
        system.process("4000102", "/system.slice/sshd.service/worker", OLD_SSL);
        system.service("4000103", "nginx.service");
        system.unit("usr/lib/systemd/system", "cups.service");
        let current = OLD_SSL.replace(" (deleted)", "");
        system.process("4000104", "/system.slice/cups.service", &current);

        assert_eq!(system.scan(), (vec!["nginx.service".to_owned(), "sshd.service".into()], false));
    }

    #[test]
    fn only_a_deleted_file_below_usr_that_is_mapped_as_code_counts() {
        assert_eq!(deleted_code(OLD_SSL.trim_end().as_bytes()), Some("usr/lib/libssl.so.3"));
        for line in [
            "7f00-7f01 r--p 00000000 00:1b 4242   /usr/lib/locale/locale-archive (deleted)",
            "7f00-7f01 rwxs 00000000 00:01 4242   /memfd:jit (deleted)",
            "7f00-7f01 r-xp 00000000 00:1b 4242   /home/user/bin/tool (deleted)",
            "7f00-7f01 r-xp 00000000 00:1b 4242   /usr/bin/tool",
            "7f00-7f01 r-xp 00000000 00:00 0 ",
            "7f00-7f01",
            "",
        ] {
            assert_eq!(deleted_code(line.as_bytes()), None, "{line}");
        }
    }

    #[test]
    fn a_service_that_holds_a_session_or_the_bus_is_never_restarted() {
        let names = [
            "sddm.service",
            "dbus-broker.service",
            "systemd-logind.service",
            "getty@tty1.service",
            "cockpit.service",
        ];
        for name in names {
            let system = System::new();
            let units = system.path("etc/systemd/system");
            std::fs::create_dir_all(&units).unwrap();
            std::os::unix::fs::symlink(
                "/usr/lib/systemd/system/sddm.service",
                units.join("display-manager.service"),
            )
            .unwrap();
            system.process("self", "/system.slice/cockpit.service", "");
            system.service("4000101", name);

            assert_eq!(system.scan(), (Vec::new(), true), "{name}");
        }
    }

    /// Neither a program of a session nor a group that a user named is a service.
    #[test]
    fn a_program_outside_a_service_is_only_counted() {
        for group in [
            "/user.slice/user-1000.slice/user@1000.service/app.slice/sshd.service",
            "/user.slice/user-1000.slice/session-3.scope",
            "/init.scope",
            "/",
            "/system.slice/ssh d.service",
        ] {
            let system = System::new();
            system.unit("usr/lib/systemd/system", "sshd.service");
            system.process("4000101", group, OLD_SSL);

            assert_eq!(system.scan(), (Vec::new(), true), "{group}");
        }
    }

    #[test]
    fn a_service_that_systemd_cannot_start_again_is_only_counted() {
        let system = System::new();
        system.unit("run/systemd/transient", "run-r1.service");
        system.process("4000101", "/system.slice/run-r1.service", OLD_SSL);
        std::fs::create_dir_all(system.path("etc/systemd/system")).unwrap();
        let masked = system.path("etc/systemd/system/masked.service");
        std::os::unix::fs::symlink("/dev/null", masked).unwrap();
        system.process("4000102", "/system.slice/masked.service", OLD_SSL);

        assert_eq!(system.scan(), (Vec::new(), true));
    }

    /// systemd escapes the group of a unit named like a file of the kernel.
    #[test]
    fn an_instance_and_an_escaped_group_give_the_name_of_their_unit() {
        let system = System::new();
        system.unit("etc/systemd/system", "vpn@.service");
        system.process("4000101", "/system.slice/system-vpn.slice/vpn@home.service", OLD_SSL);
        system.unit("etc/systemd/system", "io.example.service");
        system.process("4000102", "/system.slice/_io.example.service", OLD_SSL);

        let services = vec!["io.example.service".to_owned(), "vpn@home.service".to_owned()];
        assert_eq!(system.scan(), (services, false));
    }

    #[test]
    fn a_process_of_a_container_is_ignored() {
        let system = System::new();
        system.service("4000101", "sshd.service");
        let root = system.path("proc/4000101/root");
        std::fs::remove_file(&root).unwrap();
        std::fs::create_dir(&root).unwrap();

        assert_eq!(system.scan(), (Vec::new(), false));
    }

    #[test]
    fn a_transaction_answers_only_for_the_files_it_replaced() {
        let system = System::new();
        system.service("4000101", "sshd.service");
        let files = |path: &str| vec!["usr/lib/".to_owned(), path.to_owned()];
        let update = |path| Added {
            name: "openssl".to_owned(),
            old_files: files(path),
            replaces_installed: true,
            ..Added::default()
        };
        let removed = Removed { name: "libressl".to_owned(), files: files("usr/lib/libssl.so.3") };
        let left = |added: Vec<Added>, removed: Vec<Removed>| {
            let transaction = Summary { added, removed, ..Summary::default() };
            found(&transaction, system.0.path()).services
        };

        assert_eq!(left(vec![update("usr/lib/libssl.so.3")], vec![]), ["sshd.service"]);
        assert!(left(vec![update("usr/lib/libz.so.1")], vec![]).is_empty());
        assert_eq!(left(vec![Added::default()], vec![removed.clone()]), ["sshd.service"]);
        assert!(left(vec![], vec![removed]).is_empty());
        let glibc = Added { name: "glibc".to_owned(), ..update("usr/lib/libc.so.6") };
        assert!(left(vec![update("usr/lib/libssl.so.3"), glibc], vec![]).is_empty());
    }

    /// The services of another root do not run, whatever its files say.
    #[test]
    fn nothing_is_restarted_for_another_root() {
        let system = System::new();
        system.service("4000101", "sshd.service");
        assert_eq!(system.scan().0, ["sshd.service"]);

        let asked = ["sshd.service".to_owned()];
        assert!(restart(system.0.path(), &asked, &mut |_| {}).unwrap().is_none());
    }

    /// A restart cuts the job of a oneshot service, and systemd refuses the one of `auditd`.
    #[test]
    fn a_oneshot_service_and_one_that_systemd_does_not_stop_are_not_restarted() {
        let answer = "Id=auditd.service\nRefuseManualStop=yes\nType=forking\n\n\
                      Id=backup.service\nRefuseManualStop=no\nType=oneshot\n\n\
                      Id=broken.service\nRefuseManualStop=no\nType=\n\n\
                      Type=notify\nRefuseManualStop=no\nId=nginx.service\n\n\
                      Id=sshd.service\nRefuseManualStop=no\nType=notify-reload";
        let answer: Vec<String> = answer.lines().map(str::to_owned).collect();
        let services = ["auditd", "backup", "broken", "nginx", "sshd", "unknown"]
            .map(|n| format!("{n}.service"));

        let kept = restartable(services.to_vec(), &answer);
        assert_eq!(kept, ["nginx.service", "sshd.service"]);
        let failed = ["Failed to connect to system scope bus: Connection refused".to_owned()];
        assert!(restartable(services.to_vec(), &failed).is_empty());
    }

    /// The names come from a caller, so only the ones of the last scan reach `systemctl`.
    #[test]
    fn only_a_service_that_the_scan_found_is_restarted() {
        let stale =
            Stale { services: vec!["nginx.service".into(), "sshd.service".into()], others: true };
        let asked = ["--force", "sshd.service", "sshd.service", "cups.service"].map(str::to_owned);

        assert_eq!(chosen(stale, &asked), ["sshd.service"]);
    }
}
