//! The D-Bus interface of the piko service.
//!
//! `piko-daemon` serves this interface on the system bus, as root. A frontend that runs as an
//! ordinary user, such as a graphical one, calls it through the proxies here. It never links the
//! commit engine, and it never needs root. polkit decides whether a caller may change the
//! system, one action at a time.
//!
//! This crate holds what both sides must agree on: the bus name, the object paths, the
//! interface names, the polkit action IDs, the errors, the values the signals carry, and the
//! client proxies. Its one piko dependency is `piko-i18n` without its catalog, for
//! [`piko_i18n::Message`]. So a frontend that only talks to the service builds without the
//! commit engine.
//!
//! # The interface
//!
//! One object, [`MANAGER_PATH`], serves [`MANAGER_INTERFACE`]. Each method that changes the
//! system takes its targets and an `a{sv}` dictionary of options, checks them, asks polkit, and
//! answers with the path of a new transaction object. A dictionary lets a later version add an
//! option without a new method signature. The service refuses a key it does not know, and a
//! value that is not a boolean, so a caller never believes an option applied when it did not.
//! [`option`] lists the keys of each method.
//!
//! `InstallFiles` installs package files, as `pacman -U`. The caller opens each file and passes
//! its descriptor, never a path: the service reads what the caller could read, and nothing
//! else. The service copies each file into a directory only root can write before it reads it,
//! so the caller cannot change a file between its check and its install. A file carries no
//! `.sig` this way, so `LocalFileSigLevel` must accept an unsigned package.
//!
//! The transaction object serves [`TRANSACTION_INTERFACE`]. Only the caller that created it may
//! call it, and its signals go to that caller alone. Its life has four steps:
//!
//! 1. The caller subscribes to the object's signals, then calls `Start`. Nothing is done before
//!    `Start`, so no signal is sent before the caller listens.
//! 2. The service plans. It sends `Question` for each choice the plan needs, and waits for
//!    `Answer`. It sends `Notice` for what the user should read.
//! 3. It sends `Planned`: the steps, the packages `HoldPkg` covers, and the download size. It
//!    waits for `Commit`. A frontend that shows held packages asks the user about them before
//!    it commits, as pacman does.
//! 4. It runs the transaction, with `Progress` on the way, and ends with `Finished`. The object
//!    is then removed.
//!
//! `Cancel` stops the transaction at any step. A caller that leaves the bus cancels it too. One
//! transaction runs at a time: a second request is answered with [`Error::Busy`].
//!
//! The service waits a bounded time for `Start`, each `Answer` and `Commit`, and cancels a
//! transaction whose caller does not answer.
//!
//! # Messages
//!
//! Every sentence the service sends is a [`piko_i18n::Message`]: an identifier of the piko
//! catalog and its arguments. The frontend renders it in the language of its user. On the wire
//! it is a [`WireMessage`]; [`decode_message`] reads it back.
//!
//! # Stability
//!
//! [`Error`] is `#[non_exhaustive]`: match it with a wildcard arm. The names, the action IDs and
//! the string values of the modules below are part of the interface. A change to one is a change
//! to the interface, and the interface name then takes a new version number. A frontend treats
//! a string value it does not know as the generic case of its signal.

mod message;

use std::collections::HashMap;

use zbus::{OwnedObjectPath, Variant, proxy};

pub use message::{
    MAX_NODES, WireArg, WireMessage, WireNode, decode as decode_message, encode as encode_message,
};

/// The well-known name the service owns on the system bus.
pub const BUS_NAME: &str = "org.manjaro.Piko1";

/// The path of the object that serves [`MANAGER_INTERFACE`].
pub const MANAGER_PATH: &str = "/org/manjaro/Piko1";

/// The interface of the object at [`MANAGER_PATH`]: one method per kind of transaction.
pub const MANAGER_INTERFACE: &str = "org.manjaro.Piko1.Manager";

/// The path below which each transaction object is served, as `<prefix>/<number>`.
pub const TRANSACTION_PATH_PREFIX: &str = "/org/manjaro/Piko1/Transaction";

/// The interface each transaction object serves.
pub const TRANSACTION_INTERFACE: &str = "org.manjaro.Piko1.Transaction";

/// The prefix of every error name the service answers with, apart from the standard
/// `org.freedesktop.DBus.Error` ones.
pub const ERROR_PREFIX: &str = "org.manjaro.Piko1.Error";

/// The most targets one call can name.
///
/// A bound on what the caller sends, checked before polkit is asked. A request that the service
/// refuses anyway must not make a user type a password first.
pub const MAX_TARGETS: usize = 4096;

/// The most bytes one target can hold.
///
/// A package name is at most a few hundred bytes. A path to a package file can be longer, and
/// `PATH_MAX` is 4096.
pub const MAX_TARGET_LEN: usize = 4096;

/// The most package files one `InstallFiles` call can pass.
///
/// A bus limits the descriptors one message carries. This bound stays well below that limit.
pub const MAX_FILES: usize = 16;

/// The most bytes one package file passed to `InstallFiles` can hold: 16 GiB.
///
/// The service copies each file before it reads it. The bound keeps a caller from filling the
/// disk with one file.
pub const MAX_FILE_SIZE: u64 = 16 << 30;

/// The polkit action IDs, one per kind of change.
///
/// `piko-daemon`'s policy file declares each one, with the authentication it requires.
pub mod action {
    /// Install packages, from the repositories.
    pub const INSTALL: &str = "org.manjaro.Piko1.install";
    /// Remove installed packages.
    pub const REMOVE: &str = "org.manjaro.Piko1.remove";
    /// Upgrade every installed package the repositories have moved on from.
    pub const UPGRADE: &str = "org.manjaro.Piko1.upgrade";
    /// Download the repository databases again.
    pub const REFRESH: &str = "org.manjaro.Piko1.refresh";

    /// Every action, in the order the policy file declares them.
    pub const ALL: [&str; 4] = [INSTALL, REMOVE, UPGRADE, REFRESH];
}

/// The keys of the `a{sv}` options, each a boolean (`b`), by method. Every key is false when it
/// is absent.
pub mod option {
    /// `Install`, `InstallFiles`: drop a named target already at the version that would be
    /// installed, as `--needed`.
    pub const NEEDED: &str = "needed";
    /// `Install`, `InstallFiles`: record every installed package as a dependency, as
    /// `--asdeps`. Refused together with [`AS_EXPLICIT`].
    pub const AS_DEPS: &str = "as-deps";
    /// `Install`, `InstallFiles`: record every installed package as explicitly installed, as
    /// `--asexplicit`.
    pub const AS_EXPLICIT: &str = "as-explicit";
    /// `Install`, `InstallFiles`, `Upgrade`: download the repository databases first, as
    /// `-Sy`. polkit is asked for the refresh action too.
    pub const REFRESH: &str = "refresh";
    /// `Upgrade`: accept a repository version older than the installed one, as `-Suu`.
    pub const DOWNGRADE: &str = "downgrade";
    /// `Remove`: also remove the dependencies nothing needs any more, as `-s`.
    pub const RECURSIVE: &str = "recursive";
    /// `Remove`: also remove the packages that depend on a target, as `-c`.
    pub const CASCADE: &str = "cascade";
    /// `Remove`: remove exactly the packages named, and check no dependency, as `-dd`.
    pub const NODEPS: &str = "nodeps";
    /// `Remove`: create no `.pacsave` file for a modified configuration file, as `-n`.
    pub const NO_SAVE: &str = "no-save";
    /// `Refresh`: download every database whole, even one that is up to date, as `-Syy`.
    pub const FORCE: &str = "force";
    /// `Refresh`: also download each repository's file lists, as `-Fy`.
    pub const FILES: &str = "files";

    /// The keys of `Install` and `InstallFiles`.
    pub const INSTALL: [&str; 4] = [NEEDED, AS_DEPS, AS_EXPLICIT, REFRESH];
    /// The keys of `Remove`.
    pub const REMOVE: [&str; 4] = [RECURSIVE, CASCADE, NODEPS, NO_SAVE];
    /// The keys of `Upgrade`.
    pub const UPGRADE: [&str; 2] = [REFRESH, DOWNGRADE];
    /// The keys of `Refresh`.
    pub const REFRESH_KEYS: [&str; 2] = [FORCE, FILES];
}

/// What happened to one database: the value of `DatabaseRefreshed`.
pub mod refreshed {
    /// A newer database was downloaded and checked, and replaced the one in place.
    pub const UPDATED: &str = "updated";
    /// The database in place is the newest a server has.
    pub const UP_TO_DATE: &str = "up-to-date";
    /// Every server had an older database, and the one in place was kept.
    pub const KEPT: &str = "kept";
    /// The database could not be refreshed. A `Notice` of level `warning` says why.
    pub const FAILED: &str = "failed";
}

/// The kinds of `Question`.
pub mod question {
    /// Which members of a group to install. The subject is the group's name, and each choice
    /// is a member. The answer holds the indices of the members to install, and may be empty.
    /// The default is every member.
    pub const GROUP: &str = "group";
    /// Which package provides a dependency. The subject is the `%DEPENDS%` entry, and each
    /// choice is a provider, in preference order. The answer holds one index. The default is
    /// the first provider, as pacman's.
    pub const PROVIDER: &str = "provider";
}

/// What a step of `Planned` does to its package.
pub mod step {
    /// The package is installed, or replaces its installed version.
    pub const INSTALL: &str = "install";
    /// The installed package is removed.
    pub const REMOVE: &str = "remove";
}

/// The levels of `Notice`.
pub mod level {
    /// Why the transaction stops. `Finished` follows.
    pub const ERROR: &str = "error";
    /// Something the user should read. The transaction goes on.
    pub const WARNING: &str = "warning";
    /// A fact that supports the error before it.
    pub const FACT: &str = "fact";
    /// A change that would leave the refused request solvable.
    pub const REMEDY: &str = "remedy";
}

/// The phases of `Progress`.
pub mod phase {
    /// The packages are downloaded.
    ///
    /// A file sends one signal as it starts, with its name, 0, and its size in bytes, or 0 when
    /// the server did not announce it; and one as it ends, with its name, 1 and 1. Between them,
    /// a signal with an empty subject carries the bytes of every download so far, and the
    /// plan's download size.
    pub const DOWNLOAD: &str = "download";
    /// The packages are checked: signatures, checksums and contents. The numbers count
    /// packages.
    pub const VERIFY: &str = "verify";
    /// The packages' files are checked against each other and against the system.
    pub const CONFLICTS: &str = "conflicts";
    /// The disk space is checked.
    pub const DISK_SPACE: &str = "disk-space";
    /// A step is applied. The subject is its package; the numbers count steps.
    pub const COMMIT: &str = "commit";
    /// The hooks run. The total counts hooks.
    pub const HOOKS: &str = "hooks";
}

/// How a transaction ended: the value of `Finished`.
pub mod outcome {
    /// The transaction was applied.
    pub const COMMITTED: &str = "committed";
    /// The plan has no step. Nothing was done.
    pub const NOTHING_TO_DO: &str = "nothing-to-do";
    /// The caller cancelled, left, or did not answer before the transaction started. Nothing
    /// changed.
    pub const DECLINED: &str = "declined";
    /// The transaction was refused before it changed anything: its plan, the lock, its
    /// verification, or its staging. A `Notice` of level `error` says why.
    pub const REFUSED: &str = "refused";
    /// The commit started, and stopped before its first step. Nothing changed.
    pub const UNCHANGED: &str = "unchanged";
    /// The caller cancelled, and the commit stopped between two steps. The journal names the
    /// steps that ran; `piko report` shows them.
    pub const CANCELLED: &str = "cancelled";
    /// The commit failed part way. The journal names the steps that ran; `piko report` says
    /// what is left to do.
    pub const PART_WAY: &str = "part-way";
    /// A database could not be refreshed: see its `DatabaseRefreshed`. The others were. An
    /// `Install` or `Upgrade` with the `refresh` option stops there, as `pacman -Syu` does.
    pub const INCOMPLETE: &str = "incomplete";
}

/// An error the service answers with.
///
/// Each variant is a D-Bus error named [`ERROR_PREFIX`]`.<Variant>`, with a message in English.
#[derive(Clone, Debug, zbus::DBusError, PartialEq)]
#[zbus(prefix = "org.manjaro.Piko1.Error", impl_display = true)]
#[non_exhaustive]
pub enum Error {
    /// An error of the bus itself, not of the service.
    #[zbus(error)]
    ZBus(zbus::Error),
    /// polkit did not authorize the caller for this action, or the caller does not own the
    /// transaction it called. The message names the action.
    NotAuthorized(String),
    /// The arguments are refused before anything else is done. The message says which one.
    InvalidArguments(String),
    /// The method exists, but this version of the service does not carry it out yet.
    NotImplemented(String),
    /// Another transaction runs. Only one runs at a time.
    Busy(String),
    /// The transaction is not at the step this method belongs to: `Commit` before `Planned`,
    /// or `Answer` to a question not asked.
    InvalidState(String),
}

/// The client proxy of [`MANAGER_INTERFACE`].
///
/// Each method answers with the path of the transaction object, which serves
/// [`TRANSACTION_INTERFACE`].
#[proxy(
    interface = "org.manjaro.Piko1.Manager",
    default_service = "org.manjaro.Piko1",
    default_path = "/org/manjaro/Piko1"
)]
pub trait Manager {
    /// Installs `targets` from the repositories, with their dependencies.
    fn install(
        &self,
        targets: &[&str],
        options: HashMap<&str, Variant<'_>>,
    ) -> zbus::Result<OwnedObjectPath>;

    /// Installs the package files `files` holds, with their dependencies from the
    /// repositories. Each is a descriptor the caller opened for reading.
    fn install_files(
        &self,
        files: &[zbus::Fd<'_>],
        options: HashMap<&str, Variant<'_>>,
    ) -> zbus::Result<OwnedObjectPath>;

    /// Removes the installed packages `targets` names.
    fn remove(
        &self,
        targets: &[&str],
        options: HashMap<&str, Variant<'_>>,
    ) -> zbus::Result<OwnedObjectPath>;

    /// Upgrades every installed package the repositories have moved on from.
    fn upgrade(&self, options: HashMap<&str, Variant<'_>>) -> zbus::Result<OwnedObjectPath>;

    /// Downloads the repository databases again.
    fn refresh(&self, options: HashMap<&str, Variant<'_>>) -> zbus::Result<OwnedObjectPath>;
}

/// The client proxy of [`TRANSACTION_INTERFACE`]. See the crate documentation for the order of
/// its calls and signals.
#[proxy(interface = "org.manjaro.Piko1.Transaction", default_service = "org.manjaro.Piko1")]
pub trait Transaction {
    /// Starts planning. Call it once, after subscribing to the signals.
    fn start(&self) -> zbus::Result<()>;

    /// Answers the question `id` with the indices of the chosen `choices`.
    fn answer(&self, id: u32, choices: &[u32]) -> zbus::Result<()>;

    /// Runs the planned transaction.
    fn commit(&self) -> zbus::Result<()>;

    /// Stops the transaction, at whatever step it is.
    fn cancel(&self) -> zbus::Result<()>;

    /// A choice the plan needs. `kind` is one of [`question`], `subject` is what it is about,
    /// and `defaults` holds the indices taken when the answer is not one of the choices.
    #[zbus(signal)]
    fn question(
        &self,
        id: u32,
        kind: String,
        subject: String,
        choices: Vec<String>,
        defaults: Vec<u32>,
    ) -> zbus::Result<()>;

    /// A sentence for the user. `level` is one of [`level`].
    #[zbus(signal)]
    fn notice(&self, level: String, message: WireMessage) -> zbus::Result<()>;

    /// The plan. Each step is an action of [`step`], a package name and its version. `held`
    /// names the removed packages `HoldPkg` covers. `download_size` is in bytes.
    #[zbus(signal)]
    fn planned(
        &self,
        steps: Vec<(String, String, String)>,
        held: Vec<String>,
        download_size: u64,
    ) -> zbus::Result<()>;

    /// How far the transaction is. `phase` is one of [`phase`].
    #[zbus(signal)]
    fn progress(&self, phase: String, subject: String, done: u64, total: u64) -> zbus::Result<()>;

    /// What a package's scriptlet printed, once the commit is over. `kind` is the scriptlet's
    /// function, such as `post_install`.
    #[zbus(signal)]
    fn scriptlet_output(
        &self,
        package: String,
        kind: String,
        succeeded: bool,
        lines: Vec<String>,
    ) -> zbus::Result<()>;

    /// One database of a refresh is done. `file` is its file name, such as `core.db`, and
    /// `result` one of [`refreshed`].
    #[zbus(signal)]
    fn database_refreshed(&self, file: String, result: String) -> zbus::Result<()>;

    /// The end of the transaction. `outcome` is one of [`outcome`]. Nothing follows it.
    #[zbus(signal)]
    fn finished(&self, outcome: String) -> zbus::Result<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every action ID is under the bus name, so the policy file of one service cannot declare
    /// the action of another.
    #[test]
    fn every_action_is_under_the_bus_name() {
        for action in action::ALL {
            assert!(action.starts_with(&format!("{BUS_NAME}.")), "{action}");
        }
    }

    /// The error names follow the prefix the documentation states.
    #[test]
    fn an_error_is_named_under_the_prefix() {
        let error = Error::NotImplemented("Install".to_owned());
        assert_eq!(
            zbus::DBusError::name(&error).as_str(),
            format!("{ERROR_PREFIX}.NotImplemented")
        );
    }
}
