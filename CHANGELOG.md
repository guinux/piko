# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added

- `piko check-updates --norefresh` compares with the databases already on disk and downloads
  nothing. It reads the databases of the last check when they are newer than those of the system,
  as `piko-gui` does, and names their repositories after the summary.
- `piko_txn::PackageSource::prefetch_with` announces each package that is on hand while others are
  downloaded, and `piko_net::Refresher::fetch_packages_with` does it for a batch. A source that
  does not implement the first one works as before.
- `piko_txn::session::UpdateCheck` has `refresh_with`, which takes a freshness policy and an
  observer of the downloads, `last_refresh`, and `usable`.

### Changed

- `piko check-updates` now refreshes the databases before it compares, into `~/.cache/piko/updates`.
  It needs no root and never changes the databases of the system. A script that must not use the
  network needs `--norefresh`. With `--dbpath`, `--config` or archive paths, it still downloads
  nothing.
- Many messages of `piko` and `piko-gui` are more explicit, in English and in French. A script that
  looks for their text must look for the new one.
- `piko check-updates` fails when it could not check a repository, after it lists the updates it
  found.
- A transaction waits for the disk less often. `post_install` and `post_upgrade` now run after the
  packages that follow are extracted too, in the order of the plan. Only a `pre_install`, a
  `pre_upgrade` or a removal makes piko write the packages before it to the disk first. After a
  power loss, `piko report` can name more packages to reinstall.
- An update of `glibc`, `systemd`, a kernel or CPU microcode is written to the disk before the next
  package starts, so a power loss later in the transaction does not damage it.
- Each package is checked as soon as it is downloaded, while the others still arrive: its
  signature, then its archive. `piko install -w` checks the signatures the same way. The refusals
  and their order do not change. For an update of 100 packages (1.45 GB), this saves about 5 s.
- `piko` names the package whose `.INSTALL` function runs. A frontend receives
  `piko_txn::progress::Event::ScriptletStarted` for a `post_*` function after the
  `Event::FlushStarted` of its group.
- `piko-gui` shows when the packages are written to the disk. The D-Bus service sends it as a new
  phase of `Progress`, `sync`.

### Fixed

- After a Ctrl+C or a package that fails to install, `piko report` no longer offers `--overwrite '*'`
  for the packages that never started. The journal names the first of them, and
  `piko_txn::journal::Record` gives it as `stopped`.
- When a package fails to install and the packages before it cannot be recorded either, piko shows
  both errors. It showed only the second one, so the package that stopped the transaction was not
  named. `piko_txn::Error` has `NotRecorded`.
- A Ctrl+C during a commit says that piko finishes the packages in progress first, and that a second
  one leaves them half applied.
- With `CheckSpace`, an update no longer warns about each file that `NoExtract` kept off the disk.
- An install warns when a directory on disk has other permissions than the package gives it, on the
  terminal and in `pacman.log`, as pacman does. piko does not change them.
  `piko_txn::install::Extraction` names these directories in `directory_modes`.
- `piko check` shows permissions as `chmod` takes them, such as `755` and not `40755`.
- The file list of an installed package keeps a directory that `NoExtract` covers when a file in it
  is installed. Without it, `piko check` reported that the parent directory is not listed. Reinstall
  a package to correct its list.

### Security

- piko never replaces `/etc/passwd`, `/etc/shadow`, `/etc/group`, `/etc/gshadow`, `/etc/subuid`,
  `/etc/subgid`, `/etc/fstab` or `/etc/crypttab` with a `.pacnew` or a `.pacsave`, nor with a merge
  of one. The version of the package has no account and no mount of the system. `piko merge` and
  `piko-gui` show the difference and offer to remove the pending file. `piko_txn::merge::apply`
  fails with `Error::ProtectedFile`, `piko_txn::merge::Pending::is_protected` names these files, and
  the D-Bus service lists them with the new verdict `protected`.
- `piko check` reports a setuid, setgid or sticky bit added to a file of a package.
- As root, piko neither writes nor reads the databases of a check for updates in a directory that
  another user could change, as `sudo -E` can give it. `CheckFailure::Untrusted` says which one.

## [1.1.0] - 2026-12-16

### Added

#### Graphical interface

- `piko-gui`, a graphical frontend built with Relm4 over GTK 4 and libadwaita. It is in English
  and French, and follows the color scheme of the desktop. It needs Rust 1.93 to build, and
  GTK 4.20 and libadwaita 1.8 or newer to run. The other crates still build with Rust 1.90.
- It runs as an ordinary user. `piko-daemon` makes each change, and polkit asks for the password.
- Its screens:
  - **Home**: whether the system is up to date, what needs attention (a transaction that failed, a
    repository to check, configuration files to review, orphans), the last transactions, and a
    search field.
  - **Updates**: the updates by repository, with their download size and the change in disk use,
    the ones `IgnorePkg` and `IgnoreGroup` hold back, and the last refresh. A banner names each
    repository that the last refresh could not check, or whose database is too old.
  - **Search**: the installed and repository packages, filtered by repository.
  - **Installed**: the explicit, orphan and foreign packages, sorted by name, size or install
    date. One button marks every orphan to remove it.
  - **Groups** and **Repositories**: the packages of each one.
  - **History**: the transactions of piko and pacman by day, with filters.
  - **.pacnew files**: compares each `.pacnew` and `.pacsave` file with the installed file, and
    merges the two. It asks about each conflict, and chooses no side for you.
  - **Keys**: the keys of the keyring by origin. It changes nothing: `piko key` does.
- The details of a package show its dependencies, its files and why it is installed, beside the
  list of each screen, or over it in a narrow window. Each dependency opens its own details.
- Packages marked on any screen go into one transaction, to install or to remove, never both.
- A transaction shows its plan to review, the progress of each stage, the output of scriptlets and
  hooks, and the configuration files it left. A refusal says why. When it can, it offers to remove
  the dependents too, or to overwrite exactly the files that conflict.
- A transaction continues in the background when the window closes, and a notification says how it
  ended.
- Keyboard shortcuts, listed by Ctrl+?, and names for screen readers.

#### Available updates

- `piko-updates` checks for updates as the user, three minutes after login and every day. While some
  are available, it shows an icon in the panels that take a `StatusNotifierItem`: KDE Plasma, Xfce,
  Cinnamon, MATE, LXQt, Budgie and COSMIC. GNOME needs its AppIndicator extension. A click shows the
  updates in `piko-gui`. A menu checks now, or hides the icon until the next check.
- Each check that finds updates sends a notification, on GNOME and on the other desktops. A click
  opens the updates too. It goes once the system is up to date.
- It downloads the databases to `~/.cache/piko/updates`, and never changes those of the system. The
  timer downloads nothing over a metered connection.
- It publishes the updates on the session bus, as `org.manjaro.Piko.Updates1`, for a panel applet or
  a script to read.
- A switch in the preferences of `piko-gui` (Ctrl+,) turns the automatic check on or off, with no
  password. Without `piko-gui`, use
  `systemctl --user enable --now piko-updates-check.timer`. Each `just install` or
  `just updates-install` turns it on.
- The updates and home screens of `piko-gui` show the updates of the last check, when it is newer
  than the last refresh. "Update all" then refreshes the databases first. It shows the plan to
  review only when the plan differs from the list of updates.

#### Translations

- Every text of piko is in `locales/`, with one directory for each language and a guide for
  translators.

#### Command line

- `piko check-updates` says when the repositories were last refreshed, and by which tool: pacman,
  pamac or piko. It warns about each repository that the last refresh of piko could not check.
- `piko plan`, `piko install` and `piko update` show the download size of each package.
- When files on the disk refuse a transaction, `piko install` and `piko update` print the
  `--overwrite` options that release exactly these files, up to ten.
- `piko merge` has a `(C)hoose each change` answer: piko merges the two files itself, and asks which
  side to keep for each conflict. `(M)erge` does the same when no older build is in a cache
  directory.
- `piko install` and `piko update` advise a restart after an update of the running kernel, the CPU
  microcode, `glibc` or `systemd`.
- piko reads xz-compressed packages and repository databases. An xz block that declares a
  dictionary larger than 128 MiB is refused.
- A refresh writes `synchronizing package lists` to the `LogFile` once it holds the database lock,
  as pacman does. It records the result for each repository in `<dbpath>/piko-sync`.
- `just install` builds and installs the command, the service and the graphical interface.
  `just destdir=<dir> gui-install` installs the graphical interface into a staging directory.

#### Service

- The plan needs no password in an active session, through the new polkit action
  `org.manjaro.Piko1.plan`. `Commit` asks for the change. A client must expect `NotAuthorized` from
  `Commit`, and `Dismissed` from every method that asks polkit. The plan then stays, to commit again
  or cancel, for one hour at most. `InstallFiles` and the `refresh` option still ask before the
  plan.
- An `Upgrade` with the `refresh` option asks for `org.manjaro.Piko1.upgrade` alone, before the
  refresh, and `Commit` asks for nothing more. So one password is enough for both.
- The messages of the polkit dialog are in French too.
- New signals:
  - `PlanDetails`, before `Planned`: the versions, the sizes and the cause of each step. A removal
    with `nodeps` has none.
  - `ScriptletLine` and `HookLine`: each line a scriptlet or a hook prints, as it prints it.
  - `FileConflicts`: the paths that refuse a commit, at most 4096.
  - `RetryWith`: the option that can make a refused request succeed.
  - `PendingLeft`: the `.pacnew` and `.pacsave` files a transaction left.
  - `RestartAdvised`: the updated packages that need a restart.
- `Progress` names each hook as it starts.
- `Install`, `InstallFiles` and `Upgrade` take an `overwrite` option. A list that is not empty asks
  polkit for `org.manjaro.Piko1.overwrite` each time.
- `ListPending`, `ReadPending` and `ResolvePending` list, read and resolve the `.pacnew` and
  `.pacsave` files. The list needs no password in an active session
  (`org.manjaro.Piko1.list-pending`). Reading and resolving ask for `org.manjaro.Piko1.merge`.
- `ListKeys` lists the keys with their origin. It needs no password in an active session
  (`org.manjaro.Piko1.list-keys`).

#### Libraries

- `piko_txn::session::UpdateCheck` downloads the repository databases beside those of the system,
  and opens each repository with its copy when the copy is newer.
  `piko_txn::history::last_recorded_refresh` dates a refresh of such a directory.
- `piko_dbus::updates` has the names and the client proxy of the interface of `piko-updates`.
- `piko_db::solve::describe_steps` describes each step of a plan. `StepDetail` has a new `package`
  field.
- `piko_txn::merge::read_pair` reads a pending pair, and `piko_txn::merge::merge_lines` merges it
  line by line. `piko_txn::merge::Problem` is a `piko_i18n::Message` too.
- `piko_txn::conflict::Overwrite::exact_pattern` and `exact_patterns` build the patterns that
  release the given paths, and `Blocker::is_releasable` says whether a path can be released.
- `piko_txn::history::last_refresh` dates the last refresh.
- `piko_txn::session::Refusal::cascade` says when a removal can succeed with its dependents.
- `piko_txn::Report::restart_advised` names the packages that need a restart.
- `piko_sig_write::KeyringAdmin::overview` gives the origin of each key. `KeyInfo` has its validity,
  its algorithm, its dates, and whether the local key signed it.
- `piko_sig_write::DEFAULT_KEYRINGS_DIR` names `/usr/share/pacman/keyrings/`.
- `piko_i18n::audit::calls` reads the message calls of a frontend, to check them against its
  catalog.

### Changed

- piko needs Linux 5.6 or later. On an older kernel, each read of the local database fails.
- `piko key list-keys` groups the keys by origin, and shows the validity, the algorithm and the
  dates of each. The owner trust is no longer on the line of the fingerprint, and a user ID no
  longer has `Uid` before it: a script that reads them must change.
- `piko key verify` gives the status and the trust of a signature in words, in your language.
- A package that another one names as an optional dependency is no longer an orphan, as in
  `pacman -Qdt`. `piko why` says what it is optional for. A frontend that matches
  `piko_db::solve::WhyResult` must add an arm for `Optional`.
- A search ranks its results more closely, and `piko search` orders every database in one list, an
  installed package first at equal relevance. `LocalDatabase::search` and `RepoDatabase::search`
  return a `piko_db::search::Relevance` in place of a `MatchKind`.
- `piko info` prints `Repository` after `Version`, for an installed package too.
- "Optional For" also counts a package whose other fields are invalid, as "Required By" does.
- A repository database with no `.sig` is decided by its `SigLevel` before the keyring is opened.
  Each command that opens a repository is about 15 ms faster.
- `piko_db::compression::Format` has a new variant, `Xz`, which `Unsupported` no longer has. A
  frontend that matches `Format` must add an arm for it.

### Removed

- `pikostrap` no longer has `-N`, the mode that ran it as a regular user. It failed on every
  configuration, because piko refuses the files of the real root in a user namespace. Run
  `pikostrap` as root.

### Fixed

- `--overwrite` accepts a path written in full, `/usr/bin/foo`, as pacman does. Such a pattern
  matched nothing. `piko_txn::conflict::Overwrite::from_patterns` takes the installation root as a
  new argument.
- `pikostrap` writes the transaction log into the new root only. Before, its refresh wrote to the
  `pacman.log` of the host, and so did the install with `-C` and a `LogFile` directive.

## [1.0.0] - 2026-12-02

These are the changes since 0.9.0, the release candidates included.

### Added

- piko speaks French when the locale selects it. The messages, the questions, the errors, the
  `--help` text and the sizes are translated. `LC_ALL=C` keeps every message in English. Names,
  versions, dates, `piko conf` and the lines of `pacman.log` are never translated.
- A package download that stops resumes. The bytes go into `<package>.part`, the name pacman uses,
  and each tool resumes the files of the other. A database is still downloaded whole.
- `piko-daemon`, a D-Bus service for a frontend that runs as an ordinary user. It serves
  `org.manjaro.Piko1` on the system bus:
  - it installs, removes and upgrades packages, installs package files, and refreshes the
    repositories, with the main options of the `piko` commands;
  - polkit authorizes each request, and one transaction runs at a time;
  - only the caller that created a transaction can control it, and a caller that leaves the bus
    cancels it;
  - a stop of the service, or a shutdown, stops the transaction between two steps;
  - it sends each message as an identifier and its values, and the frontend renders it in the
    language of its user.
- `piko-dbus` holds the D-Bus interface: the names, the polkit actions, the errors and the client
  proxies. A frontend needs only this crate and `piko-i18n`.
- `piko-i18n` holds the translatable messages. The errors of the libraries implement `Localize`, and
  a `Catalog` renders them.
- `piko_txn::session` gives a frontend the sequence the `piko` commands run: `Settings::from_config`
  reads the configuration, `open_repositories` opens the verified databases, `prepare_install` and
  `prepare_removal` plan, `execute` verifies and commits, and `refresh` downloads the databases. A
  `Refusal` says why a plan is refused, and what would solve it.
- `piko_sig::database_check` checks the signature of a repository database at open.

### Changed

- `--max-age` defaults to 40 days, up from 14. `--max-age 0` still turns the check off.
- A count is written in its singular or plural form: `1 update available`, not `update(s)`.
- Each public item of the libraries has one path. The shared items are exported from the crate root,
  and the items of a domain from its module only: `piko_db::local::LocalDatabase`,
  `piko_db::resolve::SyncRepos`. `local::schema_version::check` is now
  `local::check_schema_version`.
- The results, the reports and the failures of the libraries are `#[non_exhaustive]`. So are
  `piko_net::PackageFetch` and `piko_db::config::RepositoryConfig`, which have a `new`. The
  documentation of each crate states the rules under "Stability".
- The internals of the solver, the commit engine and the signature crates are no longer public. No
  `gpgme` type is part of the stable interface.
- A reason that a library error held as English text is now a type, which a frontend can match and
  translate. Examples are `piko_txn::Obstacle` and `piko_net::Uncheckable`.
- `piko_net::DownloadSettings` holds the sandbox and the limits of a download.
  `DownloadingSource::new`, `TransactionPlan::source` and `file_target::fetch_url` take it in place
  of a `Sandbox`. `piko_net::Limits` has a new field, `stall_timeout`.

### Security

- A package file named by path or by URL is held to the global `SigLevel` when `pacman.conf` sets no
  `LocalFileSigLevel` or `RemoteFileSigLevel`. Before, piko checked no signature on it. The
  `pacman.conf` of Arch sets no `RemoteFileSigLevel`, so `piko install <url>` installed an unsigned
  package. A frontend reads `Options::effective_local_file_sig_level` and
  `Options::effective_remote_file_sig_level`.
- `piko_sig::Policy::for_package` and `Policy::for_database` require a trusted signature for a
  `SigLevel` that still carries `USE_DEFAULT`. Before, such a level checked nothing. No `piko`
  command was affected.
- Every `piko key` subcommand refuses a keyring that another user could change. Before, `piko key
  init` run by root over such a keyring could run a program that user chose. Repair the keyring with
  `chown` and `chmod` first.
- Names and versions that a mirror or a package chooses can no longer send an escape sequence to the
  terminal. A version that holds a control character is refused.
- The user name and password of a URL no longer appear in `LogFile`, in the history, or in an error
  message.
- The download helper can no longer connect to a UNIX socket that a path names, such as a session
  bus, on a kernel with Landlock ABI 9.
- `piko_db_write` refuses a member name that is not one plain file name. Before, a name with a `/`
  or a `..` wrote outside the entry. piko itself gives only fixed names.
- A hostile repository database can no longer:
  - make the planner run for hours, with very many providers of one name or very many conflicts;
  - fill the memory with a large tar extension header: one larger than 64 KiB is refused;
  - stop piko with a panic, with a soname version of twenty digits or more.
- piko builds with versions of `zstd`, `zstd-safe`, `url` and `rustix` that fix RUSTSEC-2026-0391,
  RUSTSEC-2026-0398, RUSTSEC-2026-0403, RUSTSEC-2026-0592 and RUSTSEC-2026-0486.

### Fixed

#### Configuration and commands

- `--root` with no `--dbpath` and no `DBPath` uses the database and the log inside that root, as
  pacman does. Before, `install`, `update`, `remove` and `merge` used the database of the running
  system. Pass `--dbpath` to keep the earlier behavior.
- `piko merge` accepts a path as `piko merge --output` prints it when `--root` is not `/`. A path
  that names no pending file is now an error.
- `piko info` and `piko files` show an installed package when `pacman.conf` cannot be read.
- `piko refresh` writes no line to `LogFile` when it cannot read `pacman.conf`.
- `piko install <url>` prints its `Fetching` line before the download.
- `piko report` says to remove `db.lck` first when a stopped run left it, and its commands repeat
  `--config`.
- `piko key init` no longer joins an option to the last line of a `gpg.conf` or `gpg-agent.conf`
  that has no newline at its end.

#### Transactions

- `piko remove` stops between two packages on Ctrl+C, a hangup or a terminate request. Before, it
  stopped in the middle of a package and left `db.lck`.
- `piko remove --nodeps` removes a package once when two targets name it. Before, the transaction
  stopped and left a journal that refused every later transaction.
- A removal that cannot become a transaction is reported before the `HoldPkg` question.
- A conflict removes only the packages that cannot stay. Before, it removed every installed package
  that took part in it.
- A hook file that cannot be read or parsed refuses the transaction before it starts, as pacman
  does.
- A package is refused before anything is written when it holds a hard link to a file it does not
  ship, a member path that is not UTF-8, or a NUL byte in a database value.
- A hard link whose target `NoExtract` skipped is skipped too.
- A directory of a package replaces a file that conflict detection lets through. Before, the file
  stayed.
- A removal keeps an empty directory that a package of the same transaction ships.
- The disk space check measures a member by its PAX `size` record.

#### Downloads

- A download that takes longer than 60 seconds no longer fails. A transfer is given up only after
  10 seconds with no bytes, and `DisableDownloadTimeout` turns that off.
- A parallel download asks every `CacheServer` before any `Server`.
- A server that answers `304 Not Modified` to a request that did not ask for it is treated as
  failed. Before, a first refresh said "up to date" and installed nothing.
- A download works in a PID namespace that kept the `/proc` of the host, as `pikostrap` starts it.

## [0.9.0] - 2026-10-10

The first tagged release. piko installs, removes and upgrades packages on an Arch Linux system, with
the database and the configuration of pacman.

- Install, remove, upgrade and system upgrade, with a CDCL dependency solver, file conflict
  detection, scriptlets, hooks and `CheckSpace`.
- Signature verification of packages and repository databases, and keyring administration with
  `piko key`.
- Database refresh and parallel downloads. `piko refresh --files` gets the `.files` databases in the
  same pass.
- Package names, groups, glob patterns, package files and URLs as targets.
- `piko plan` previews a transaction, and `piko why` explains why a package is installed.
- `piko history` shows the transactions of piko and pacman together.
- A transaction journal. `piko report` prints the commands that finish an interrupted transaction.
