//! What `pacman.conf` decides about a transaction, read once for every frontend.

use std::path::{Path, PathBuf};

use alpm_types::Architecture;
use piko_db::config::{DEFAULT_CACHE_DIR, PacmanConfig, SigLevel};
use piko_db::resolve::PatternList;

use crate::Patterns;

/// What a pacman-like command line changes in [`Settings::from_config`].
///
/// Each field is one of pacman's own flags, with pacman's rule for it. A frontend with no command
/// line uses `Overrides::default()`, which changes nothing.
#[derive(Clone, Debug, Default)]
pub struct Overrides {
    /// `--root`: the caller named the root, rather than taking `RootDir`.
    ///
    /// The default `LogFile` is then inside that root, as the default `DBPath` is (pacman's
    /// `setdefaults`, `conf.c`). A `LogFile` directive still wins.
    pub root_named: bool,
    /// `--cachedir`: searched before every `CacheDir`.
    ///
    /// These are added in front of the configured list, they do not replace it. pacman does the
    /// same: `pacman -Sc --cachedir /tmp/a --cachedir /tmp/b` over a configured `/tmp/c` reports
    /// all three, in that order.
    pub cache_dirs: Vec<PathBuf>,
    /// `--hookdir`: replaces the system hook directory and every `HookDir`. See
    /// [`crate::hook::directories`].
    pub hook_dirs: Vec<PathBuf>,
    /// `--logfile`: replaces `LogFile`.
    pub log_file: Option<PathBuf>,
}

/// The keyring, and the three `SigLevel` directives a transaction can hold a package to.
///
/// Which directive applies is decided per package, not per transaction, because pacman decides
/// it per package:
///
/// - A package resolved through a repository is held to that repository's own `SigLevel`
///   ([`piko_db::config::RepositoryConfig::effective_sig_level`]), which inherits
///   [`Signing::sig_level`] when the section sets none. [`crate::TransactionPlan::new`] resolves
///   it per candidate. A package from a repository no section configures is refused there, never
///   held to [`Signing::sig_level`] instead, which may check nothing.
/// - A package file named by path is held to `LocalFileSigLevel`.
/// - A package file named by URL is held to `RemoteFileSigLevel`.
///
/// The split between the last two is `pacman -U`'s: `upgrade.c` partitions its targets on
/// `strstr(i->data, "://")`, and loads each half under its own directive. [`crate::classify`]
/// makes the same split.
#[derive(Clone, Debug)]
pub struct Signing {
    /// `GPGDir`: where the keyring is.
    pub gpg_dir: PathBuf,
    /// `SigLevel`: what a repository with no `SigLevel` of its own inherits.
    pub sig_level: SigLevel,
    /// `LocalFileSigLevel`, or `SigLevel` when no directive sets it.
    pub local_file_sig_level: SigLevel,
    /// `RemoteFileSigLevel`, or `SigLevel` when no directive sets it.
    pub remote_file_sig_level: SigLevel,
}

impl Signing {
    /// The policies a package file named as a target is held to: by path, and by URL.
    #[must_use]
    pub fn file_policies(&self) -> crate::file_target::FilePolicies {
        crate::file_target::FilePolicies {
            local: piko_sig::Policy::for_package(self.local_file_sig_level),
            remote: piko_sig::Policy::for_package(self.remote_file_sig_level),
        }
    }

    /// Reads the keyring directory and the three directives from `config`.
    ///
    /// This has no fallback for a configuration that cannot be read. With no configuration
    /// there is no signature policy, and "verify nothing" is not a policy to default to.
    #[must_use]
    pub fn from_config(config: &PacmanConfig) -> Self {
        Self {
            gpg_dir: config.options.gpg_dir.clone(),
            sig_level: config.options.sig_level,
            local_file_sig_level: config.options.effective_local_file_sig_level(),
            remote_file_sig_level: config.options.effective_remote_file_sig_level(),
        }
    }
}

/// What `pacman.conf` decides about a transaction into one root.
///
/// [`Settings::from_config`] reads it. A frontend then changes a field it has a reason to
/// change, as an input struct allows. What the user asks for on a given run, such as
/// `--needed` or `--noscriptlet`, is not here.
#[derive(Clone, Debug)]
pub struct Settings {
    /// Where packages are searched for, in order, and downloaded into: the first usable one.
    /// Never empty.
    pub cache_dirs: Vec<PathBuf>,
    /// The keyring and the signature policies.
    pub signing: Signing,
    /// `Architecture`: what a package file must be built for. Empty checks nothing, as in
    /// libalpm.
    pub architecture: Vec<Architecture>,
    /// `NoExtract` and `NoUpgrade`.
    pub patterns: Patterns,
    /// The directories hooks are read from, in increasing priority.
    pub hook_dirs: Vec<PathBuf>,
    /// `LogFile`: where the transaction is logged, in pacman's line format.
    pub log_file: PathBuf,
    /// `HoldPkg`: the packages a removal must ask about before it takes them away.
    pub hold_pkg: Vec<String>,
    /// `IgnorePkg`: the packages an upgrade leaves alone.
    pub ignore_pkg: Vec<String>,
    /// `IgnoreGroup`: the groups whose members an upgrade leaves alone.
    pub ignore_group: Vec<String>,
    /// `ParallelDownloads`, raw. [`piko_net::Concurrency::new`] clamps it where it is used.
    pub parallel_downloads: u32,
    /// `CheckSpace`: weigh the transaction against free disk space before anything is written.
    pub check_space: bool,
    /// How downloads are confined and bounded.
    pub downloads: piko_net::DownloadSettings,
}

/// The cache directories: `overrides` (`--cachedir`) first, then `configured` (`CacheDir`),
/// else pacman's default.
///
/// `--cachedir` is added in front, it does not replace. pacman does the same:
/// `pacman -Sc --cachedir /tmp/a --cachedir /tmp/b` over a configured `/tmp/c` reports all
/// three, in that order. The order carries the behavior. A package is downloaded into the first
/// usable directory ([`crate::select_download_dir`]), while every directory is searched for a
/// file already there.
///
/// The list is never empty. A package source needs at least one directory: an empty list would
/// report every package missing, with an error naming nowhere it looked.
#[must_use]
pub fn cache_dirs(overrides: &[PathBuf], configured: &[PathBuf]) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = overrides.iter().chain(configured).cloned().collect();
    if dirs.is_empty() {
        dirs.push(PathBuf::from(DEFAULT_CACHE_DIR));
    }
    dirs
}

impl Settings {
    /// The source `plan`'s packages are read from: the cache directories, with every missing
    /// package downloaded into the first usable one, `ParallelDownloads` at a time. See
    /// [`crate::TransactionPlan::source`].
    ///
    /// `cancel` stops a download, and `progress` hears of each one.
    ///
    /// # Errors
    ///
    /// As [`crate::TransactionPlan::source`].
    pub fn package_source(
        &self,
        plan: &crate::TransactionPlan,
        cancel: piko_net::Cancel,
        progress: impl Fn(piko_net::Event) + Send + Sync + 'static,
    ) -> crate::Result<crate::PlanSource> {
        plan.source(
            self.cache_dirs.iter().cloned(),
            cancel,
            piko_net::Concurrency::new(self.parallel_downloads),
            self.check_space,
            self.downloads.clone(),
            progress,
        )
    }

    /// Reads the settings of a transaction into `root` from `config`, with `overrides`
    /// applied.
    ///
    /// Like [`Signing::from_config`], this takes a parsed configuration, and has no fallback
    /// for one that cannot be read. pacman refuses to run a transaction without one.
    #[must_use]
    pub fn from_config(config: &PacmanConfig, root: &Path, overrides: Overrides) -> Self {
        let options = &config.options;

        let cache_dirs = self::cache_dirs(&overrides.cache_dirs, &options.cache_dirs);
        let log_file = match overrides.log_file {
            Some(path) => path,
            None if overrides.root_named => options.log_file_in(root),
            None => options.log_file.clone(),
        };

        Self {
            cache_dirs,
            signing: Signing::from_config(config),
            architecture: options.architecture.clone(),
            patterns: Patterns {
                no_extract: PatternList::new(options.no_extract.clone()),
                no_upgrade: PatternList::new(options.no_upgrade.clone()),
            },
            hook_dirs: crate::hook::directories(root, &options.hook_dirs, &overrides.hook_dirs),
            log_file,
            hold_pkg: options.hold_pkg.clone(),
            ignore_pkg: options.ignore_pkg.clone(),
            ignore_group: options.ignore_group.clone(),
            parallel_downloads: options.parallel_downloads,
            check_space: options.check_space,
            downloads: piko_net::DownloadSettings::from_options(options),
        }
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;

    /// Parses `options` as the `[options]` section of a `pacman.conf`.
    fn parse(options: &str) -> (tempfile::TempDir, PacmanConfig) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pacman.conf");
        std::fs::write(&path, format!("[options]\n{options}")).unwrap();
        let config = PacmanConfig::open(&path).unwrap();
        (dir, config)
    }

    #[test]
    fn a_cache_dir_override_goes_before_the_configured_ones() {
        let (_dir, config) = parse("CacheDir = /tmp/c\n");
        let overrides = Overrides {
            cache_dirs: vec![PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b")],
            ..Overrides::default()
        };

        let settings = Settings::from_config(&config, Path::new("/"), overrides);

        assert_eq!(
            settings.cache_dirs,
            [Path::new("/tmp/a"), Path::new("/tmp/b"), Path::new("/tmp/c")]
        );
    }

    #[test]
    fn the_cache_dir_list_is_never_empty() {
        let (_dir, mut config) = parse("");
        config.options.cache_dirs.clear();

        let settings = Settings::from_config(&config, Path::new("/"), Overrides::default());

        assert_eq!(settings.cache_dirs, [Path::new(DEFAULT_CACHE_DIR)]);
    }

    #[test]
    fn a_hook_dir_override_replaces_every_other_directory() {
        let (_dir, config) = parse("HookDir = /etc/custom-hooks/\n");
        let root = Path::new("/mnt");

        let configured = Settings::from_config(&config, root, Overrides::default());
        assert!(configured.hook_dirs.contains(&PathBuf::from("/etc/custom-hooks/")));
        assert!(configured.hook_dirs.len() > 1, "{:?}", configured.hook_dirs);

        let overrides =
            Overrides { hook_dirs: vec![PathBuf::from("/tmp/hooks")], ..Overrides::default() };
        let replaced = Settings::from_config(&config, root, overrides);
        assert_eq!(replaced.hook_dirs, [Path::new("/tmp/hooks")]);
    }

    /// The configured `HookDir` reaches the list, after the root-joined system directory.
    /// [`crate::hook::directories`] tests the rest of the rule.
    #[test]
    fn a_configured_hookdir_is_not_resolved_inside_the_root() {
        let (_dir, config) = parse("HookDir = /etc/pacman.d/hooks/\n");

        let settings = Settings::from_config(&config, Path::new("/mnt"), Overrides::default());

        assert_eq!(
            settings.hook_dirs,
            [Path::new("/mnt/usr/share/libalpm/hooks"), Path::new("/etc/pacman.d/hooks/")]
        );
    }

    /// The default `LogFile` follows a root the caller named, as pacman's `setdefaults` moves
    /// it. A `LogFile` directive and `--logfile` are not moved.
    #[test]
    fn the_default_log_file_follows_a_named_root() {
        let root = Path::new("/mnt");
        let named = Overrides { root_named: true, ..Overrides::default() };

        let (_dir, config) = parse("");
        let unnamed = Settings::from_config(&config, root, Overrides::default());
        assert_eq!(unnamed.log_file, config.options.log_file);
        let moved = Settings::from_config(&config, root, named.clone());
        assert_eq!(moved.log_file, Path::new("/mnt/var/log/pacman.log"));

        let (_dir, config) = parse("LogFile = /tmp/piko.log\n");
        let directive = Settings::from_config(&config, root, named.clone());
        assert_eq!(directive.log_file, Path::new("/tmp/piko.log"));

        let flag = Overrides { log_file: Some(PathBuf::from("/tmp/flag.log")), ..named };
        assert_eq!(Settings::from_config(&config, root, flag).log_file, Path::new("/tmp/flag.log"));
    }

    /// A configuration that sets neither file directive holds a named file to the global
    /// `SigLevel`. The policy never carries the parser's sentinel, which states no policy.
    #[test]
    fn a_named_file_inherits_the_global_sig_level() {
        let (_dir, config) = parse("SigLevel = Required DatabaseOptional\n");
        let signing = Signing::from_config(&config);
        for level in [signing.local_file_sig_level, signing.remote_file_sig_level] {
            assert_eq!(level, signing.sig_level);
            assert!(level.contains(SigLevel::PACKAGE));
            assert!(!level.contains(SigLevel::USE_DEFAULT));
        }

        let (_dir, config) = parse("SigLevel = Never\nLocalFileSigLevel = Required\n");
        let signing = Signing::from_config(&config);
        assert_ne!(signing.local_file_sig_level, signing.sig_level);
        assert_eq!(signing.remote_file_sig_level, signing.sig_level);
    }

    #[test]
    fn the_path_patterns_and_lists_are_read() {
        let (_dir, config) = parse(
            "NoExtract = usr/share/doc/*\nNoUpgrade = etc/fstab\nHoldPkg = pacman glibc\n\
             IgnorePkg = linux\nIgnoreGroup = gnome\nParallelDownloads = 7\nCheckSpace\n",
        );

        let settings = Settings::from_config(&config, Path::new("/"), Overrides::default());

        assert!(settings.patterns.no_extract.matches("usr/share/doc/foo"));
        assert!(settings.patterns.no_upgrade.matches("etc/fstab"));
        assert_eq!(settings.hold_pkg, ["pacman", "glibc"]);
        assert_eq!(settings.ignore_pkg, ["linux"]);
        assert_eq!(settings.ignore_group, ["gnome"]);
        assert_eq!(settings.parallel_downloads, 7);
        assert!(settings.check_space);
    }
}
