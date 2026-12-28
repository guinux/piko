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
//! One object, [`MANAGER_PATH`], serves [`MANAGER_INTERFACE`]. Each method that changes the system
//! takes its targets and an `a{sv}` dictionary of options, checks them, asks polkit, and answers
//! with the path of a new transaction object. `Install`, `Remove`, `Upgrade` and `Undo` ask
//! for [`action::PLAN`] alone, which an active session gets with no password, so a caller shows the
//! plan before the user types one. `Commit` asks for the action of the change. `InstallFiles` and
//! the `refresh` option write as root before the plan, so they ask for the change at once, and
//! `Commit` does not ask for it again. A dictionary lets a later version add an option without a
//! new method signature. The service refuses a key it does not know, and a value of another type
//! than the key takes, so a caller never believes an option applied when it did not. Each key is a
//! boolean, apart from `overwrite`, a list of patterns that asks polkit for its own action.
//! [`option`] lists the keys of each method.
//!
//! `InstallFiles` installs package files, as `pacman -U`. The caller opens each file and passes
//! its descriptor, never a path: the service reads what the caller could read, and nothing
//! else. The service copies each file into a directory only root can write before it reads it,
//! so the caller cannot change a file between its check and its install. A file carries no
//! `.sig` this way, so `LocalFileSigLevel` must accept an unsigned package.
//!
//! `Undo` undoes the newest transaction that is not undone, as `piko undo`. It takes no target: a
//! transaction is never skipped. The first `Notice` of its plan says which transaction it undoes,
//! and the others what does not come back.
//!
//! The transaction object serves [`TRANSACTION_INTERFACE`]. Only the caller that created it may
//! call it, and its signals go to that caller alone. Its life has four steps:
//!
//! 1. The caller subscribes to the object's signals, then calls `Start`. Nothing is done before
//!    `Start`, so no signal is sent before the caller listens.
//! 2. The service plans. It sends `Question` for each choice the plan needs, and waits for
//!    `Answer`. It sends `Notice` for what the user should read.
//! 3. It sends `PlanDetails`: each step with its versions, its sizes and why it is in the plan,
//!    and the change of the disk use. A removal with `nodeps` has no details. Then it sends
//!    `Planned`: the steps, the packages `HoldPkg` covers, and the download size. It waits
//!    for `Commit`. A frontend that shows held packages asks the user about them before
//!    it commits, as pacman does. `Commit` asks polkit for the action of the change, and the
//!    user may have to authenticate. A refusal answers [`Error::NotAuthorized`], and a dismissed
//!    authentication dialog [`Error::Dismissed`]. Both leave the transaction at this step: the
//!    caller may call `Commit` again, or `Cancel`.
//! 4. It runs the transaction, with `Progress` on the way, and ends with `Finished`. When file
//!    conflicts refuse the commit, `FileConflicts` names the paths first. When the commit left
//!    `.pacnew` or `.pacsave` files, `PendingLeft` names them first. When it installed
//!    a package the running system keeps in memory, `RestartAdvised` names it first. When services
//!    still run a file it replaced, `ServicesStale` names them first. The object is then removed.
//!
//! A refused plan ends with `Finished` too. When the same request with other options can
//! succeed, `RetryWith` names those options first, for a refused plan and for a refused commit.
//!
//! `Cancel` stops the transaction at any step. A caller that leaves the bus cancels it too. One
//! transaction runs at a time: a second request is answered with [`Error::Busy`]. The service is
//! free again before it sends `Finished`, so a caller can ask for its next transaction at once.
//!
//! The service waits a bounded time for `Start`, each `Answer` and `Commit`, and cancels a
//! transaction whose caller does not answer.
//!
//! Four more methods of the manager need no transaction object. `ListPending` lists the
//! `.pacnew` and `.pacsave` files, `ReadPending` sends the bytes of one pair and of its three-way
//! base, `MergePending` writes the merge of one, and `ResolvePending` removes, moves or rewrites
//! one. The caller computes the difference and the merge itself. `ListPending` asks polkit for
//! [`action::LIST_PENDING`], the other three for [`action::MERGE`].
//!
//! `RestartServices` restarts services that `ServicesStale` named. The service looks at the running
//! programs again, and restarts only those of the names that still run an old version, so a caller
//! cannot restart anything else. It asks polkit for [`action::RESTART_SERVICES`], and is refused
//! while a transaction runs.
//!
//! `ListKeys` lists the keys of the signature keyring, each with where its trust comes from
//! ([`origin`]). It reads public keys only, and asks polkit for [`action::LIST_KEYS`].
//!
//! # The available updates
//!
//! [`updates`] is an interface of its own, on the session bus: the program that checks for
//! updates runs as the user, and publishes what it finds there.
//!
//! # Messages
//!
//! Every sentence the service sends is a [`piko_i18n::Message`]: an identifier of the piko
//! catalog and its arguments. The frontend renders it in the language of its user. On the wire
//! it is a [`WireMessage`]; [`decode_message`] reads it back. A message holds at most
//! [`MAX_NODES`] nodes: [`encode_message`] cuts a longer one, and its last nested message is the
//! text [`CUT`].
//!
//! # Stability
//!
//! [`Error`] is `#[non_exhaustive]`: match it with a wildcard arm. The names, the action IDs and
//! the string values of the modules below are part of the interface. A change to one is a change
//! to the interface, and the interface name then takes a new version number. A frontend treats
//! a string value it does not know as the generic case of its signal.

mod message;
pub mod updates;

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use zbus::{OwnedObjectPath, Type, Variant, proxy};

pub use message::{
    CUT, MAX_NODES, WireArg, WireMessage, WireNode, decode as decode_message,
    encode as encode_message, without_nul,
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

/// The most bytes the path of a pending file can hold, in `ReadPending`, `MergePending` and `ResolvePending`:
/// Linux's `PATH_MAX`.
pub const MAX_PATH_LEN: usize = 4096;

/// The most `ReadPending` calls that run at once. A read sends up to three times
/// [`MAX_PENDING_BYTES`]; one more is [`Error::Busy`].
pub const MAX_READS: usize = 4;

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

/// The most bytes `ReadPending` sends of one file: 8 MiB.
///
/// A configuration file is a few kilobytes. The three files of one answer must fit in one
/// message, and a bus refuses a message past 128 MiB.
pub const MAX_PENDING_BYTES: u64 = 8 << 20;

/// The most entries one `FileConflicts` signal lists. Its `total` counts them all.
pub const MAX_CONFLICTS: usize = 4096;

/// The first word of each command line the service records in the transaction history, as
/// `piko-daemon remove gedit`.
///
/// The service writes the history with the same caller as the `piko` command, so this word is
/// what tells its transactions from those run in a terminal. [`is_service_command`] reads it.
pub const HISTORY_COMMAND: &str = "piko-daemon";

/// Whether `command`, a command line of the transaction history, is one the service recorded.
#[must_use]
pub fn is_service_command(command: &str) -> bool {
    command.split(' ').next() == Some(HISTORY_COMMAND)
}

/// The polkit action IDs, one per kind of change.
///
/// `piko-daemon`'s policy file declares each one, with the authentication it requires.
pub mod action {
    /// Plan an install, a removal, an upgrade or an undo, and show the plan. The policy file grants it to
    /// an active session with no password: the plan reads only what any user may read, and
    /// `Commit` asks for the action of the change. It is still an action, because one
    /// transaction runs at a time, and a user with no session must not hold that place.
    pub const PLAN: &str = "org.manjaro.Piko1.plan";
    /// Install packages, from the repositories.
    pub const INSTALL: &str = "org.manjaro.Piko1.install";
    /// Remove installed packages.
    pub const REMOVE: &str = "org.manjaro.Piko1.remove";
    /// Upgrade every installed package the repositories have moved on from.
    pub const UPGRADE: &str = "org.manjaro.Piko1.upgrade";
    /// Undo the last transaction.
    pub const UNDO: &str = "org.manjaro.Piko1.undo";
    /// Download the repository databases again.
    pub const REFRESH: &str = "org.manjaro.Piko1.refresh";
    /// Write files other packages own, or that no package owns: the `overwrite` option.
    pub const OVERWRITE: &str = "org.manjaro.Piko1.overwrite";
    /// List the `.pacnew` and `.pacsave` files: their paths, their packages, and whether each
    /// differs from its installed file. The policy file grants it to an active session with no
    /// password.
    pub const LIST_PENDING: &str = "org.manjaro.Piko1.list-pending";
    /// Read and resolve the `.pacnew` and `.pacsave` files. Reading one shows a file only root
    /// may read.
    pub const MERGE: &str = "org.manjaro.Piko1.merge";
    /// List the keys of the signature keyring. The keys are public, but the listing runs GnuPG
    /// as root, so a caller with no active session needs an administrator's password. The
    /// policy file grants it to an active session with no password.
    pub const LIST_KEYS: &str = "org.manjaro.Piko1.list-keys";

    /// Restart the services that still run old versions of files a transaction replaced.
    pub const RESTART_SERVICES: &str = "org.manjaro.Piko1.restart-services";

    /// Every action, in the order the policy file declares them.
    pub const ALL: [&str; 11] = [
        PLAN,
        INSTALL,
        REMOVE,
        UPGRADE,
        UNDO,
        REFRESH,
        OVERWRITE,
        LIST_PENDING,
        MERGE,
        LIST_KEYS,
        RESTART_SERVICES,
    ];
}

/// The keys of the `a{sv}` options, by method. Each is a boolean (`b`), false when it is
/// absent, apart from [`option::OVERWRITE`], a list of strings (`as`), empty when it is absent.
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
    /// `-Sy`. The method asks polkit for the action of the change at once. It covers the refresh,
    /// and `Commit` does not ask for it again.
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
    /// `Install`, `InstallFiles`, `Upgrade`, `Undo`: write a file that is already on the disk, or
    /// that another package of the transaction ships, when its path matches one of these glob
    /// patterns, as `--overwrite`. A pattern names the path without its leading `/`, as
    /// `FileConflicts` spells it, or the full path. polkit is asked for the overwrite action too. A
    /// directory on the disk, and a path the extraction cannot reach, are never released.
    pub const OVERWRITE: &str = "overwrite";
    /// `Install`, `InstallFiles`, `Upgrade`: go on when a package of a repository loses a library
    /// it needs, as `--allow-broken-links`. Each one is then a `Notice` of level `warning`. Without
    /// it, the commit is refused, and `RetryWith` names this option.
    pub const ALLOW_BROKEN_LINKS: &str = "allow-broken-links";

    /// The keys of `Install` and `InstallFiles`.
    pub const INSTALL: [&str; 6] =
        [NEEDED, AS_DEPS, AS_EXPLICIT, REFRESH, OVERWRITE, ALLOW_BROKEN_LINKS];
    /// The keys of `Remove`.
    pub const REMOVE: [&str; 4] = [RECURSIVE, CASCADE, NODEPS, NO_SAVE];
    /// The keys of `Upgrade`.
    pub const UPGRADE: [&str; 4] = [REFRESH, DOWNGRADE, OVERWRITE, ALLOW_BROKEN_LINKS];
    /// The keys of `Undo`.
    pub const UNDO: [&str; 1] = [OVERWRITE];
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

/// What a step of `PlanDetails` does to its package.
pub mod change {
    /// A package that is not installed is installed.
    pub const INSTALL: &str = "install";
    /// An installed package is replaced by a newer version.
    pub const UPGRADE: &str = "upgrade";
    /// An installed package is replaced by an older version.
    pub const DOWNGRADE: &str = "downgrade";
    /// An installed package is installed again, at the same version.
    pub const REINSTALL: &str = "reinstall";
    /// An installed package is removed.
    pub const REMOVE: &str = "remove";
}

/// Why a step of `PlanDetails` is in the plan. An empty string is a cause the service could
/// not tell.
pub mod cause {
    /// The caller named the package, or asked for its removal.
    pub const REQUESTED: &str = "requested";
    /// The upgrade found the repositories had moved past the installed version.
    pub const SYSUPGRADE: &str = "sysupgrade";
    /// The package replaces the named installed package (`%REPLACES%`).
    pub const REPLACES: &str = "replaces";
    /// The named package of the plan depends on this one.
    pub const REQUIRED: &str = "required";
    /// The named incoming package replaces this one, which is removed.
    pub const REPLACED: &str = "replaced";
    /// This package conflicts with the named incoming package, and is removed.
    pub const CONFLICTS: &str = "conflicts";
    /// This package needs the named package, which is removed, so it is removed too, as
    /// `-Rc` does.
    pub const CASCADED: &str = "cascaded";
    /// Nothing left installed needs this package any more, as `-Rs` finds.
    pub const UNNEEDED: &str = "unneeded";
    /// The request has no solution while this package stays.
    pub const BLOCKING: &str = "blocking";
}

/// What is in the way of a path of `FileConflicts`.
pub mod blocker {
    /// Another package of the transaction ships the path. The entry names it.
    pub const TARGET: &str = "target";
    /// A file is already on the disk. The entry names the installed package that owns it, or
    /// nothing when no package owns it.
    pub const FILESYSTEM: &str = "filesystem";
    /// A directory on the way is a link or not a directory. The entry names it. `overwrite`
    /// never releases this one.
    pub const UNREACHABLE: &str = "unreachable";
}

/// How a pending file of `ListPending` compares with the installed file it belongs to.
pub mod verdict {
    /// The installed file is not there.
    pub const TARGET_MISSING: &str = "target-missing";
    /// The two files hold the same bytes.
    pub const IDENTICAL: &str = "identical";
    /// The two files differ.
    pub const DIFFERS: &str = "differs";
    /// The two files differ, and the installed one holds data only this system has: its
    /// accounts, its mounts or its encrypted volumes. `ResolvePending` accepts
    /// [`super::resolution::REMOVE`] alone.
    pub const PROTECTED: &str = "protected";
    /// One of the two cannot be read. A problem of `ListPending` says why.
    pub const UNREADABLE: &str = "unreadable";
}

/// What `ResolvePending` does with a pending file.
pub mod resolution {
    /// Delete the pending file, and keep the installed one.
    pub const REMOVE: &str = "remove";
    /// Move the pending file over the installed one.
    pub const OVERWRITE: &str = "overwrite";
    /// Write the merged contents the call carries into the installed file, then delete the
    /// pending file. The service does not know which files the caller merged, so it writes over a
    /// change made since. `MergePending` refuses instead.
    pub const MERGE: &str = "merge";
}

/// Where the trust of a key of `ListKeys` comes from.
pub mod origin {
    /// The keyring's own key, with ultimate ownertrust, which signs the others locally.
    pub const LOCAL: &str = "local";
    /// A master key of a distribution keyring: its `<keyring>-trusted` list names it. The
    /// entry names the keyring.
    pub const VENDOR: &str = "vendor";
    /// A key the local key signed, that no distribution keyring names: one the user added.
    pub const ADDED: &str = "added";
    /// Any other key: a packager key, valid through the master keys, or a key nothing makes
    /// valid.
    pub const OTHER: &str = "other";
}

/// A trust level of `ListKeys`: the validity GnuPG computes for a key, or its ownertrust.
pub mod trust {
    /// No level is known.
    pub const UNKNOWN: &str = "unknown";
    /// No judgement was made.
    pub const UNDEFINED: &str = "undefined";
    /// Never trusted.
    pub const NEVER: &str = "never";
    /// Trusted in part. A package signature needs a fully valid key.
    pub const MARGINAL: &str = "marginal";
    /// Fully trusted.
    pub const FULL: &str = "full";
    /// Trusted absolutely: the keyring's own key.
    pub const ULTIMATE: &str = "ultimate";
}

/// One key of `ListKeys`. On the wire, the struct of its fields in this order:
/// `(sassssssxxbbb)`.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize, Type)]
pub struct KeyEntry {
    /// The fingerprint of its primary key.
    pub fingerprint: String,
    /// Its user IDs, the primary one first.
    pub user_ids: Vec<String>,
    /// Where its trust comes from: one of [`origin`].
    pub origin: String,
    /// The distribution keyring that `origin` names, or an empty string.
    pub keyring: String,
    /// The validity GnuPG computes for it: one of [`trust`].
    pub validity: String,
    /// Its ownertrust: one of [`trust`].
    pub owner_trust: String,
    /// The algorithm of its primary key, such as `ed25519`.
    pub algorithm: String,
    /// When it was created, in seconds since the Unix epoch, or 0 when unknown.
    pub created: i64,
    /// When it expires, in seconds since the Unix epoch, or 0 when unknown or never.
    pub expires: i64,
    /// Whether it is disabled.
    pub disabled: bool,
    /// Whether it is revoked.
    pub revoked: bool,
    /// Whether it has expired.
    pub expired: bool,
}

/// The answer of `ListKeys`: why the keyring cannot be read (an empty message when it can), the
/// keyring directory, its keys, and the problems met while reading the distribution keyrings.
pub type KeyList = (WireMessage, String, Vec<KeyEntry>, Vec<WireMessage>);

/// One step of `PlanDetails`. On the wire, the struct of its fields in this order:
/// `(sssstttss)`.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize, Type)]
pub struct StepEntry {
    /// What the step does: one of [`change`].
    pub change: String,
    /// The package name.
    pub name: String,
    /// The version it installs or removes.
    pub version: String,
    /// The installed version a change replaces, or an empty string.
    pub from: String,
    /// The bytes still to download.
    pub download: u64,
    /// The installed size of the incoming or removed version.
    pub installed_size: u64,
    /// The installed size of the version a change replaces, or 0.
    pub replaced_size: u64,
    /// Why it is in the plan: one of [`cause`], or an empty string when the service cannot tell.
    pub cause: String,
    /// The package `cause` names, or an empty string.
    pub cause_package: String,
}

/// One path of `FileConflicts`. On the wire, the struct of its fields in this order: `(ssss)`.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize, Type)]
pub struct ConflictEntry {
    /// The package that ships the path.
    pub package: String,
    /// The path, without its leading `/`.
    pub path: String,
    /// What is in the way: one of [`blocker`].
    pub blocker: String,
    /// The package or the directory `blocker` names, or an empty string.
    pub other: String,
}

/// One pending file of `ListPending`. On the wire, the struct of its fields in this order:
/// `(ssssss)`.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize, Type)]
pub struct PendingEntry {
    /// Its absolute path.
    pub pacfile: String,
    /// The absolute path of the installed file it belongs to.
    pub target: String,
    /// Its kind: `pacnew`, `pacsave` or `pacsave.N`.
    pub kind: String,
    /// The installed package whose `%BACKUP%` lists the file.
    pub package: String,
    /// That package's version.
    pub version: String,
    /// How the two files compare: one of [`verdict`].
    pub verdict: String,
}

/// The answer of `ReadPending`: why the files cannot be read (an empty message when they can),
/// then whether the installed file is there and its bytes, the pending file's bytes, and
/// whether a base for a three-way merge was found and its bytes.
pub type PendingContents = (WireMessage, bool, Vec<u8>, Vec<u8>, bool, Vec<u8>);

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
    /// Something the user may want to know, and nothing is wrong: a mirror that is behind,
    /// which a refresh passed over for the next one. The transaction goes on.
    pub const NOTE: &str = "note";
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
    /// The package files `InstallFiles` passed are copied, before the plan. The subject is
    /// empty, and the numbers count bytes: those copied so far, and those of every file. Sent at
    /// most ten times a second, and once when the last byte is copied.
    pub const COPY: &str = "copy";
    /// The packages are checked: signatures, checksums and contents. The numbers count
    /// packages.
    pub const VERIFY: &str = "verify";
    /// The packages' files are checked against each other and against the system.
    pub const CONFLICTS: &str = "conflicts";
    /// The installed files are read, to find the packages that need a library the transaction
    /// deletes. Sent only for such a transaction, after [`CONFLICTS`]. When the commit goes on, a
    /// `Notice` of level `warning` names each of these packages. When it is refused, one `Notice` of
    /// level `error` names those that stop working: see
    /// [`ALLOW_BROKEN_LINKS`](super::option::ALLOW_BROKEN_LINKS).
    pub const LINKS: &str = "links";
    /// The disk space is checked.
    pub const DISK_SPACE: &str = "disk-space";
    /// A step is applied. The subject is its package; the numbers count steps.
    pub const COMMIT: &str = "commit";
    /// The files of the packages just installed are written to the disk, which can take seconds.
    /// The subject is empty, the done count is 0, and the total counts these packages. Their
    /// `post_install` and `post_upgrade` functions run next. More [`COMMIT`] signals can follow.
    pub const SYNC: &str = "sync";
    /// The hooks of a phase run, `PreTransaction` or `PostTransaction`. The total counts the
    /// hooks of that phase.
    ///
    /// The phase starts with an empty subject and 0. Then each hook sends one signal as it
    /// starts: its `Description`, or its file name when it has none, and its 0-based index.
    pub const HOOKS: &str = "hooks";
}

/// How a transaction ended: the value of `Finished`.
pub mod outcome {
    /// The transaction was applied.
    pub const COMMITTED: &str = "committed";
    /// The plan has no step. Nothing was done.
    pub const NOTHING_TO_DO: &str = "nothing-to-do";
    /// The caller cancelled, left, or did not answer before the transaction started. No package
    /// changed. A database that was refreshed first is new: its `DatabaseRefreshed` said so.
    pub const DECLINED: &str = "declined";
    /// The transaction was refused before it changed anything: its plan, the lock, its
    /// verification, or its staging. A `Notice` of level `error` says why, apart from a fault
    /// of the service itself, which its journal records.
    pub const REFUSED: &str = "refused";
    /// The commit started, and stopped before its first step. Nothing changed.
    pub const UNCHANGED: &str = "unchanged";
    /// The caller cancelled, and the commit stopped between two steps. The journal names the
    /// steps that ran; `piko report` shows them.
    pub const CANCELLED: &str = "cancelled";
    /// The commit failed part way, or the service failed during the commit. The journal names
    /// the steps that ran; `piko report` says what is left to do.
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
    /// The user dismissed the authentication dialog that polkit opened for this action, so
    /// nothing is authorized. A frontend shows no refusal: the user chose it. The message
    /// names the action.
    Dismissed(String),
    /// The arguments are refused before anything else is done. The message says which one.
    InvalidArguments(String),
    /// Another request holds the service: a transaction, a resolution of a pending file, a restart
    /// of services, or too many listings or reads. Call again once it ends.
    Busy(String),
    /// The transaction is not at the step this method belongs to: `Commit` before `Planned`,
    /// or `Answer` to a question not asked.
    InvalidState(String),
    /// The service exits, and takes nothing more. Call again: the bus then starts a new one.
    Stopping(String),
    /// The service could not do its work, for a fault of its own or of the system. Its journal
    /// says more. The message is for a developer.
    Failed(String),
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

    /// Undoes the newest transaction that is not undone, from the package cache alone.
    fn undo(&self, options: HashMap<&str, Variant<'_>>) -> zbus::Result<OwnedObjectPath>;

    /// Downloads the repository databases again.
    fn refresh(&self, options: HashMap<&str, Variant<'_>>) -> zbus::Result<OwnedObjectPath>;

    /// The `.pacnew` and `.pacsave` files the installed packages left, and the problems met
    /// while looking for them. Asks polkit for [`action::LIST_PENDING`].
    fn list_pending(&self) -> zbus::Result<(Vec<PendingEntry>, Vec<WireMessage>)>;

    /// The installed file `pacfile` belongs to, `pacfile` itself, and the base for a
    /// three-way merge, each within [`MAX_PENDING_BYTES`]. `pacfile` is a path `ListPending`
    /// gave. Asks polkit for the merge action.
    fn read_pending(&self, pacfile: &str) -> zbus::Result<PendingContents>;

    /// Writes `merged` into the installed file `pacfile` belongs to, then deletes `pacfile`.
    /// `target` and `pending` are the bytes of the two files that `ReadPending` gave, and that
    /// `merged` was made from. When one of the two files holds other bytes now, nothing is written,
    /// and the caller reads them again. Each is within [`MAX_PENDING_BYTES`]. Answers with why it
    /// failed, or an empty message. Refused while a transaction runs. Asks polkit for the merge
    /// action.
    fn merge_pending(
        &self,
        pacfile: &str,
        target: &[u8],
        pending: &[u8],
        merged: &[u8],
    ) -> zbus::Result<WireMessage>;

    /// Resolves `pacfile` as `resolution` says ([`resolution`]). `merged` is the contents a
    /// merge writes, within [`MAX_PENDING_BYTES`], and is empty for the other resolutions.
    /// Answers with why it failed, or an empty message. Refused while a transaction runs. Asks
    /// polkit for the merge action.
    fn resolve_pending(
        &self,
        pacfile: &str,
        resolution: &str,
        merged: &[u8],
    ) -> zbus::Result<WireMessage>;

    /// Restarts those of `services` that still run old versions, at most [`MAX_TARGETS`] names that
    /// `ServicesStale` gave. Answers with why it failed, or an empty message, and with each line
    /// that `systemctl` printed, which names the services that did not start again. A name that the
    /// service does not find among the running programs is ignored. Refused while a transaction
    /// runs. Asks polkit for [`action::RESTART_SERVICES`].
    fn restart_services(&self, services: &[&str]) -> zbus::Result<(WireMessage, Vec<String>)>;

    /// The keys of the signature keyring `pacman.conf` names, each with where its trust comes
    /// from. Asks polkit for [`action::LIST_KEYS`].
    fn list_keys(&self) -> zbus::Result<KeyList>;
}

/// The client proxy of [`TRANSACTION_INTERFACE`]. See the crate documentation for the order of
/// its calls and signals.
#[proxy(interface = "org.manjaro.Piko1.Transaction", default_service = "org.manjaro.Piko1")]
pub trait Transaction {
    /// Starts planning. Call it once, after subscribing to the signals.
    fn start(&self) -> zbus::Result<()>;

    /// Answers the question `id` with the indices of the chosen `choices`.
    fn answer(&self, id: u32, choices: &[u32]) -> zbus::Result<()>;

    /// Runs the planned transaction, once polkit allows the change. A refusal is
    /// [`Error::NotAuthorized`], a dismissed authentication dialog [`Error::Dismissed`], and
    /// both leave the plan to commit again or to cancel.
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
    /// function, such as `post_install`. Each line was already sent by [`scriptlet_line`]
    /// as it was printed; this signal says whether the scriptlet succeeded.
    ///
    /// [`scriptlet_line`]: TransactionProxy::receive_scriptlet_line
    #[zbus(signal)]
    fn scriptlet_output(
        &self,
        package: String,
        kind: String,
        succeeded: bool,
        lines: Vec<String>,
    ) -> zbus::Result<()>;

    /// The plan in detail, sent just before [`planned`]. One entry per step
    /// ([`StepEntry`]). `disk_change` is the installed size the plan adds minus what it frees,
    /// in bytes. Not sent for a `nodeps` removal, which solves nothing.
    ///
    /// [`planned`]: TransactionProxy::receive_planned
    #[zbus(signal)]
    fn plan_details(&self, steps: Vec<StepEntry>, disk_change: i64) -> zbus::Result<()>;

    /// The paths that refused the transaction, sent before the error that names them. At most
    /// [`MAX_CONFLICTS`] entries ([`ConflictEntry`]); `total` counts every conflict.
    #[zbus(signal)]
    fn file_conflicts(&self, conflicts: Vec<ConflictEntry>, total: u64) -> zbus::Result<()>;

    /// The `.pacnew` and `.pacsave` files a committed transaction left, absolute, as
    /// `ListPending` names them: the `.pacnew` files first, each in step order. Sent before
    /// [`finished`], and only when the list is not empty.
    ///
    /// [`finished`]: TransactionProxy::receive_finished
    #[zbus(signal)]
    fn pending_left(&self, paths: Vec<String>) -> zbus::Result<()>;

    /// The installed packages that call for a restart, in step order: an update of the running
    /// kernel, CPU microcode, `glibc` or `systemd`. The running system keeps the old version of
    /// each until it restarts. Sent before [`finished`], and only when the list is not empty.
    ///
    /// [`finished`]: TransactionProxy::receive_finished
    #[zbus(signal)]
    fn restart_advised(&self, packages: Vec<String>) -> zbus::Result<()>;

    /// The systemd services that still run a file the transaction replaced, sorted. Each keeps the
    /// old version until it restarts; [`restart_services`] restarts them. Sent before [`finished`],
    /// and only when the list is not empty.
    ///
    /// [`restart_services`]: ManagerProxy::restart_services
    /// [`finished`]: TransactionProxy::receive_finished
    #[zbus(signal)]
    fn services_stale(&self, services: Vec<String>) -> zbus::Result<()>;

    /// The options of [`option`] that can make the same request succeed, sent after the notices
    /// of a refused plan and before [`finished`]. Each is a boolean the caller sets to true
    /// when it asks again. A `Remove` that installed packages refuse names
    /// [`option::CASCADE`]; the plan of the retry lists each package it adds.
    ///
    /// [`finished`]: TransactionProxy::receive_finished
    #[zbus(signal)]
    fn retry_with(&self, options: Vec<String>) -> zbus::Result<()>;

    /// One line a package's scriptlet printed, as it is printed. `kind` is the scriptlet's
    /// function, such as `post_install`. The line has no trailing newline.
    #[zbus(signal)]
    fn scriptlet_line(&self, package: String, kind: String, line: String) -> zbus::Result<()>;

    /// One line a hook printed, as it is printed. `hook` is its file name, such as
    /// `90-mkinitcpio-install.hook`.
    /// The line has no trailing newline.
    #[zbus(signal)]
    fn hook_line(&self, hook: String, line: String) -> zbus::Result<()>;

    /// One database of a refresh is done. `file` is its file name, such as `core.db`, and
    /// `result` one of [`refreshed`]. A `warning` [`notice`] before it says what the refresh of
    /// that database learned that the user must read, such as a server whose newer database was
    /// refused for its signature. A refresh that the caller cancels sends none for a database it
    /// did not reach.
    ///
    /// [`notice`]: TransactionProxy::receive_notice
    #[zbus(signal)]
    fn database_refreshed(&self, file: String, result: String) -> zbus::Result<()>;

    /// The end of the transaction. `outcome` is one of [`outcome`]. Nothing follows it.
    #[zbus(signal)]
    fn finished(&self, outcome: String) -> zbus::Result<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only the first word of a command line says that the service recorded it.
    #[test]
    fn a_service_command_starts_with_the_history_word() {
        assert!(is_service_command("piko-daemon remove gedit"));
        assert!(is_service_command("piko-daemon upgrade"));
        assert!(!is_service_command("piko remove gedit"));
        assert!(!is_service_command("pacman -R piko-daemon"));
        assert!(!is_service_command("piko-daemonx remove gedit"));
    }

    /// Every action ID is under the bus name, so the policy file of one service cannot declare
    /// the action of another.
    #[test]
    fn every_action_is_under_the_bus_name() {
        for action in action::ALL {
            assert!(action.starts_with(&format!("{BUS_NAME}.")), "{action}");
        }
    }

    /// Each struct of the interface has the signature of the tuple it stands for, so a client
    /// built against either reads the other.
    #[test]
    fn each_struct_has_the_signature_of_its_tuple() {
        type Key = (
            String,
            Vec<String>,
            String,
            String,
            String,
            String,
            String,
            i64,
            i64,
            bool,
            bool,
            bool,
        );
        type Step = (String, String, String, String, u64, u64, u64, String, String);
        type Four = (String, String, String, String);
        type Six = (String, String, String, String, String, String);
        assert_eq!(KeyEntry::SIGNATURE, Key::SIGNATURE);
        assert_eq!(StepEntry::SIGNATURE, Step::SIGNATURE);
        assert_eq!(ConflictEntry::SIGNATURE, Four::SIGNATURE);
        assert_eq!(PendingEntry::SIGNATURE, Six::SIGNATURE);
        assert_eq!(KeyEntry::SIGNATURE.to_string(), "(sassssssxxbbb)");
    }

    /// The attributes of the proxies, which a macro needs as literals, name what the constants
    /// name.
    #[test]
    fn the_proxies_name_what_the_constants_name() {
        use zbus::proxy::Defaults;

        fn name(value: &Option<impl ToString>) -> Option<String> {
            value.as_ref().map(ToString::to_string)
        }
        assert_eq!(name(ManagerProxy::INTERFACE), Some(MANAGER_INTERFACE.to_owned()));
        assert_eq!(name(ManagerProxy::DESTINATION), Some(BUS_NAME.to_owned()));
        assert_eq!(name(ManagerProxy::PATH), Some(MANAGER_PATH.to_owned()));
        assert_eq!(name(TransactionProxy::INTERFACE), Some(TRANSACTION_INTERFACE.to_owned()));
        assert_eq!(name(TransactionProxy::DESTINATION), Some(BUS_NAME.to_owned()));
        assert_eq!(name(updates::UpdatesProxy::INTERFACE), Some(updates::INTERFACE.to_owned()));
        assert_eq!(name(updates::UpdatesProxy::DESTINATION), Some(updates::BUS_NAME.to_owned()));
        assert_eq!(name(updates::UpdatesProxy::PATH), Some(updates::PATH.to_owned()));
    }

    /// The error names follow the prefix the documentation states.
    #[test]
    fn an_error_is_named_under_the_prefix() {
        let error = Error::Busy("another transaction runs".to_owned());
        assert_eq!(zbus::DBusError::name(&error).as_str(), format!("{ERROR_PREFIX}.Busy"));
        let error = Error::Dismissed(action::INSTALL.to_owned());
        assert_eq!(zbus::DBusError::name(&error).as_str(), format!("{ERROR_PREFIX}.Dismissed"));
    }
}
