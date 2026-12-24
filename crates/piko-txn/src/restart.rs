//! Which installed packages call for a restart, and which ones the system needs to start.
//!
//! A running system keeps some code in memory until it restarts: the kernel, the CPU
//! microcode loaded at boot, the C library every process maps, and the init system that is
//! process 1. A transaction that replaces one of them changes the files, and the system goes on
//! running the old copy. libalpm and pacman say nothing about this. piko names the packages, so
//! that each frontend can advise a restart with the same rule.
//!
//! The same files decide whether the system starts again. So the commit flushes such a package as
//! soon as it is extracted, see [`needed_to_start`].

use std::path::{Component, Path};

use crate::hook::trigger::Added;

/// The packages that call for a restart by their name: the C library and the init system.
///
/// These two are known by name because no file of theirs tells them apart from a package that
/// only adds a library or a unit.
const BY_NAME: [&str; 2] = ["glibc", "systemd"];

/// The packages of `added` that call for a restart, in step order, each once.
///
/// `running` is the release of the running kernel, as `uname -r` gives it, when the transaction
/// changes the running system. It is `None` for another root: nothing that runs there is
/// running now, so nothing calls for a restart.
///
/// A package calls for a restart only when it replaces an installed version, because the
/// running system has nothing of a package it did not have. Then it calls for one when it is
/// `glibc` or `systemd`, when the version it replaces holds the image of the running kernel
/// (`usr/lib/modules/<running>/vmlinuz`), or when that version holds CPU microcode
/// (`boot/<vendor>-ucode.img`). A kernel is found by its image, not by its name, because a
/// distribution can name its kernels freely (`linux-lts`, `linux612`). An update of a kernel
/// that does not run calls for none.
pub(crate) fn advised(added: &[Added], running: Option<&str>) -> Vec<String> {
    let Some(running) = running else {
        return Vec::new();
    };
    let mut names: Vec<String> = Vec::new();
    for package in added {
        if package.replaces_installed
            && !names.contains(&package.name)
            && (BY_NAME.contains(&package.name.as_str())
                || package.old_files.iter().any(|path| in_memory(Path::new(path), running)))
        {
            names.push(package.name.clone());
        }
    }
    names
}

/// The release of the running kernel, when `root` is the running system's root: `/`, by any
/// spelling. `None` for another root, and for a release that is not UTF-8.
///
/// Inside a `chroot`, `/` is not the root of process 1, and the answer is `None`. A user that is
/// not root cannot read the root of process 1; `/` then counts as the running system's.
pub(crate) fn running(root: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt as _;

    let canonical = std::fs::canonicalize(root).ok()?;
    if canonical != Path::new("/") {
        return None;
    }
    let identity = |path: &str| std::fs::metadata(path).map(|root| (root.dev(), root.ino())).ok();
    if let Some(first) = identity("/proc/1/root/")
        && identity("/") != Some(first)
    {
        return None;
    }
    rustix::system::uname().release().to_str().ok().map(str::to_owned)
}

/// Whether `added` replaces the C library or the init system. Then every running program is an old
/// version, and only a restart of the system ends them all.
pub(crate) fn concerns_every_program(added: &[Added]) -> bool {
    let is_one = |package: &Added| BY_NAME.contains(&package.name.as_str());
    added.iter().any(|package| package.replaces_installed && is_one(package))
}

/// Whether `package` replaces a package that a system needs to start: `glibc`, `systemd`, a
/// kernel or CPU microcode.
///
/// Wider than [`advised`]: every kernel counts, and so does every root. A system can start on a
/// kernel that does not run now, and a repair from another system changes a root that has to start
/// later. A fresh install does not count, because the system started without it.
pub(crate) fn needed_to_start(package: &Added) -> bool {
    package.replaces_installed
        && (BY_NAME.contains(&package.name.as_str())
            || package.old_files.iter().any(|path| BootFile::of(Path::new(path)).is_some()))
}

/// Whether `path`, relative to the root, is a file the running system read when it started: the
/// image of the `running` kernel, or CPU microcode.
fn in_memory(path: &Path, running: &str) -> bool {
    match BootFile::of(path) {
        Some(BootFile::Kernel(release)) => release == running,
        Some(BootFile::Microcode) => true,
        None => false,
    }
}

/// A file that the boot loads into memory.
enum BootFile<'a> {
    /// The image of the kernel of this release.
    Kernel(&'a str),
    /// CPU microcode.
    Microcode,
}

impl<'a> BootFile<'a> {
    /// What `path`, relative to the root, is for the boot.
    fn of(path: &'a Path) -> Option<Self> {
        let parts: Vec<&str> = path
            .components()
            .filter_map(|component| match component {
                Component::Normal(part) => part.to_str(),
                _ => None,
            })
            .collect();
        match parts.as_slice() {
            ["usr", "lib", "modules", release, "vmlinuz"] => Some(Self::Kernel(release)),
            ["boot", file] if file.ends_with("-ucode.img") => Some(Self::Microcode),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUNNING: &str = "6.12.1-1-MANJARO";

    fn added(name: &str, old_files: &[&str]) -> Added {
        Added {
            name: name.to_owned(),
            old_files: old_files.iter().map(|path| (*path).to_owned()).collect(),
            replaces_installed: true,
            ..Added::default()
        }
    }

    #[test]
    fn an_update_of_the_running_kernel_microcode_glibc_and_systemd_advises_a_restart() {
        let added = [
            added("nano", &["usr/", "usr/bin/", "usr/bin/nano"]),
            added("linux612", &["usr/lib/modules/6.12.1-1-MANJARO/vmlinuz"]),
            added("intel-ucode", &["boot/", "boot/intel-ucode.img"]),
            added("glibc", &["usr/lib/libc.so.6"]),
            added("systemd", &["usr/lib/systemd/systemd"]),
            added("linux612-headers", &["usr/lib/modules/6.12.1-1-MANJARO/build/"]),
        ];

        assert_eq!(advised(&added, Some(RUNNING)), ["linux612", "intel-ucode", "glibc", "systemd"]);
    }

    #[test]
    fn a_fresh_install_and_a_kernel_that_does_not_run_advise_no_restart() {
        let fresh = Added {
            name: "linux-lts".to_owned(),
            files: vec!["usr/lib/modules/6.6.60-1-lts/vmlinuz".to_owned()],
            ..Added::default()
        };
        let other_kernel = added("linux-lts", &["usr/lib/modules/6.6.59-1-lts/vmlinuz"]);
        let fresh_glibc = Added { name: "glibc".to_owned(), ..Added::default() };

        assert!(advised(&[fresh, other_kernel, fresh_glibc], Some(RUNNING)).is_empty());
    }

    /// Every kernel counts, the running one or not, and a fresh install never does.
    #[test]
    fn a_replaced_kernel_microcode_glibc_or_systemd_is_needed_to_start() {
        for package in [
            added("linux515", &["usr/lib/modules/5.15.0-1-MANJARO/vmlinuz"]),
            added("intel-ucode", &["boot/", "boot/intel-ucode.img"]),
            added("glibc", &["usr/lib/libc.so.6"]),
            added("systemd", &["usr/lib/systemd/systemd"]),
        ] {
            assert!(needed_to_start(&package), "{}", package.name);
        }
        assert!(!needed_to_start(&added("bash", &["usr/bin/bash"])));
        let fresh = Added { name: "glibc".to_owned(), ..Added::default() };
        assert!(!needed_to_start(&fresh));
    }

    #[test]
    fn another_root_advises_no_restart() {
        assert!(advised(&[added("glibc", &["usr/lib/libc.so.6"])], None).is_empty());
    }

    #[test]
    fn only_a_kernel_image_at_its_place_counts() {
        assert!(in_memory(Path::new("usr/lib/modules/6.12.1-1-MANJARO/vmlinuz"), RUNNING));
        assert!(!in_memory(Path::new("usr/lib/modules/6.12.1-1-MANJARO/kernel/vmlinuz"), RUNNING));
        assert!(!in_memory(Path::new("usr/share/doc/vmlinuz"), RUNNING));
        assert!(!in_memory(Path::new("boot/grub/intel-ucode.img"), RUNNING));
    }
}
