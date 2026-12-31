# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added

- `piko undo` undoes the last transaction from the package cache: it installs again each version the
  transaction replaced or removed, and removes each package it installed. Run it again to undo the
  one before. `piko plan --undo` shows what it would do. It refuses when a version is not in the
  cache, when pacman ran the last transaction, or when another tool changed the packages since. Before
  it asks, it names the files whose former content does not come back, and the configuration files
  that the previous version can fail to read.
- The history of `piko-gui` undoes the last transaction too. It shows the plan before it asks for a
  password.
- `piko history` and `piko-gui` mark each transaction that was undone. `piko history` names each file
  that `--overwrite` replaced or `--nosave` deleted.
- The history of piko (`piko-history`) records what an undo needs: the architecture and the install
  reason of each package replaced or removed, and a checksum of the packages installed before. A
  transaction made before this version has none of them.
- `piko mark --asdeps` and `piko mark --asexplicit` change why installed packages are installed, like
  `pacman -D`. `piko history` shows the change, and `piko undo` keeps it when it undoes an older
  transaction.
- `piko check --database` checks the installed packages against each other, like `pacman -Dk`:
  missing dependencies, conflicts, and files that several packages own.
- An update of the running kernel leaves its modules on disk, so a device plugged in before the
  restart still works. The first transaction after a restart with another kernel deletes them.
- After a transaction, piko names the services that still run the old version of a file, and asks
  which ones to restart: none by default. `--noconfirm` only shows the `systemctl` command. The end
  page of `piko-gui` has a check box for each service. piko never restarts the display manager, the
  login prompts, the system bus, a `Type=oneshot` service, or one that systemd refuses to stop.
- piko refuses an install or an update that leaves a package without a shared library it needs. The
  usual remedy is `piko update`; `--allow-broken-links`, or the page of the refusal in `piko-gui`,
  goes on anyway. It is only a warning for `piko undo`, for `piko remove`, for a package that is in no
  repository, and for a library that the package has a copy of or declares no dependency on. piko
  keeps what each package needs in `<dbpath>/piko-links` (about 200 KiB), which can be deleted.
- When a package or a database is signed with an unknown key, piko says what to do. The refusal of
  the signature of a package names its repository.
- While a transaction of `piko-gui` changes the system, logind refuses a shutdown, a restart and a
  suspend. An administrator can authenticate to ignore the lock. Closing the lid can still suspend
  the machine: see `LidSwitchIgnoreInhibited` in `logind.conf`.
- `piko-gui` shows, with the plan, the notes that the command prints: the updates held back by
  `IgnorePkg` and `IgnoreGroup`, the replacements not made, the broken dependencies, the dependency
  cycles, and the choices where pacman would have tried another package first.
- `piko-gui` lists the packages to downgrade apart from the packages to update.
- `piko report` gives `piko undo` to finish an undo that was interrupted.
- For a frontend ("Changed" lists what existing code must follow):
  - plans: `piko_db::solve::PlanNote` is one sentence about a plan, which `ResolutionNotes::notes`,
    `Plan::notes`, `Expansion::note` and `IgnoredChange::note` build.
    `piko_db::solve::InstallFailure` has `BreaksDependencies`, and `BrokenRequirements::facts` lists
    the dependencies. `piko_db::solve::Universe::resolvable` lists the packages that a dependency can
    bring in;
  - undo: `piko_txn::session::next_undo`, `find_undo` and `prepare_undo` name and plan an undo,
    `PrepareFailure::FormerState` refuses one that leads back to packages that do not satisfy each
    other, and `piko_txn::history::undone` names the transactions undone.
    `piko_txn::history::Former` is a package as it was before a transaction.
    `piko_txn::journal::Record` has `undoes`, `piko_txn::progress::StepOutcome` has `former`, and
    `piko_txn::Report` has `destroyed`;
  - install reasons: `piko_txn::session::mark` changes them, and `piko_txn::history::Marked` is one
    change. Its `Record` has no action, so a list of transactions leaves it out.
    `piko_txn::Error::ReasonStale` refuses a reason that changed since the plan;
  - installed packages: `piko_db::solve::check_installed` checks them against each other.
    `piko_db::local::EagerView::recorded_install_reason` is `None` for an install reason that cannot
    be read, which `install_reason` gives as explicit;
  - libraries: `piko_txn::Transaction` has `link_problems` and `allow_broken_links`,
    `piko_txn::links::Problem` is one package, and `piko_txn::Error::BrokenLinks` is the refusal.
    `piko_txn::progress::VerifyEvent` has `LinkCheckStarted`;
  - services and modules: `piko_txn::Report` has `stale`, `stale_note`, `modules_kept`,
    `modules_problems` and `modules_note`, and `piko_txn::services::restart` restarts the services;
  - remedies: `piko_sig::Rejection` and `piko_net::Error` have `remedies`, and
    `piko_txn::Error::remedies` answers for an unknown key. `piko_txn::Error::SignatureRejected` has
    `repository`, which `piko_txn::Published::in_repository` sets;
  - the D-Bus service: the methods `Undo`, `RestartServices` and `MergePending`, which refuses a
    merge when one of its two files changed since (`ResolvePending` does not check this). `Undo` and
    `RestartServices` have the polkit actions `org.manjaro.Piko1.undo` and
    `org.manjaro.Piko1.restart-services`. `Install`, `InstallFiles` and `Upgrade` take
    `allow-broken-links`, which `RetryWith` names. The service sends `ServicesStale` before
    `Finished`, `Progress` of the phase `links`, and notices of the levels `warning`, `note` and
    `remedy`;
  - `CheckQuietly` of `org.manjaro.Piko.Updates1` checks with no icon and no notification;
  - an interrupted transaction: `piko_txn::journal::Record::file_to_reinstall` gives the cached file
    to install a package from when its name would install another one;
  - unreadable packages: `piko_db::solve::Dependents` has `unreadable`, the installed packages that
    can be missing from its two lists. `piko_txn::owner::Answer` has `complete`, and
    `piko_txn::owner::Answers::unread` names the packages that can make an answer incomplete;
  - helpers: `piko_dbus::without_nul`, `piko_db::with_causes` and `piko_db::fs_util::directory_of`;
  - new variants: `NotUtf8` in `piko_db::DescFieldError` and `piko_db::meta::files::FilesError`,
    `TooLong` in `piko_db::EntryNameError`, `RepoDescs` in `piko_db::Limit`, `NoResult` in
    `piko_sig::Error`, `Revoked` in `piko_sig_write::SkipReason`, `NotRun` in
    `piko_txn::hook::Problem`, `NotListed` in `piko_txn::space::Problem`, `SmallerThanDeclared` in
    `piko_net::Error`, `Absent` in `piko_net::Uncheckable`, and `Unavailable` in
    `piko_net::FreshnessNote`.

### Changed

- `piko-gui` checks for updates with no password. "Check for updates", Ctrl+R and F5 ask
  `piko-updates`, which does not change the system, and "Update all" refreshes and updates with one
  password. "Refresh the repositories" moves to the main menu. Without `piko-updates`, the button
  refreshes as before.
- Every crate needs Rust 1.93 to build, as `piko-gui` already did.
- piko refuses a transaction when the database of a repository is missing or cannot be used, as
  pacman does, and says to refresh. It went on without that repository. A package file still installs
  when a database is missing.
- piko refuses an install, an update or a downgrade that breaks a dependency of an installed
  package, as pacman does. It no longer proposes to remove the packages that need it. A package in a
  conflict with a target can still be removed.
- A refusal no longer proposes to drop the only package that was asked for.
- `piko install` of a package that is already installed keeps its install reason, as pacman does. It
  marked a dependency as explicit, so the package was never an orphan again. `--asexplicit` and
  `piko mark` still change the reason.
- `piko report` has `--root`. When a transaction with `--root`, `--dbpath` or `--config` stops, piko
  gives the whole command that shows what it left.
- `piko report` says that `piko undo` can undo the steps of a cancelled transaction, once the journal
  is removed.
- `piko report` finishes an interrupted downgrade with the version it was installing, from the package
  cache. It installed the version of the repository, and the files of the other one stayed on the disk
  with no owner.
- `piko history` and `piko-gui` show the `.pacnew` and `.pacsave` files that a transaction of pacman
  left too.
- The progress of a package that goes back to an older version says "Downgrading", not "Updating".
- `piko update --force --norefresh` is refused. `--force` did nothing.
- The page of a refusal in `piko-gui` has a short title, and the reason is under "Errors".
- The file lists of a repository take less memory: 39 MiB less for `extra`.
- `piko owns` is faster. With 1330 packages installed, it names the owner of `/usr/bin/bash` in 16 ms
  and the owners of `/usr/bin` in 108 ms, where each took 170 ms.
- The first `piko key populate` of the Arch Linux keyring takes 5 s, where it took 10 s.
- For a frontend, code that must follow:
  - `piko_txn::history::Record` has `former`, `marked`, `undoes`, `set_before`, `destroyed` and
    `pacnew_replaced`: code that builds one must set them. `pacnew` and `pacsave` also name the files
    that a transaction of pacman left;
  - `piko_db::Limits` has `repo_descs_bytes` and `process_bytes`: code that names each field must add
    them. `desc_bytes` bounds a `desc` in a repository database too, where `repo_entry_bytes` did.
    `repo_max_packages` counts each `desc` and each `files`, and its default is 131,072 where it was
    1,048,576;
  - `piko_txn::session::Catalog` has `unopened`, the repositories whose database could not be opened:
    code that builds one must fill it, with `piko_txn::session::RepositorySet::new`. The refusal is
    `PrepareFailure::Repositories`, and `PreparedInstall::unopened` names the repositories the plan
    does without;
  - `piko_txn::conflict::FilesystemContext` has `kept_module`: code that builds one must set it;
  - `piko_txn::journal::Journal::begin` takes the id of the transaction that this one undoes;
  - `piko_txn::TransactionPlan::new` no longer takes the targets: they decided nothing but that reason;
  - `piko_txn::merge::Action::UseMerged` has `read`, the `piko_txn::merge::Pair` that was merged:
    code that builds one must set it. `piko_txn::Error::PairChanged` refuses a pair that changed
    since;
  - `piko_txn::merge::find_base` takes the version to find, and `base_contents` takes the root and
    the history. `BaseContents::NoBase` has the version, and `UnknownVersion` is new;
  - `piko_txn::owner::query` replaces `piko_txn::owner::Owners`. It takes every path at once, and
    gives one `Answer` for each;
  - `piko_db::solve::describe_candidate` returns a `CandidateLabel` in place of a `String`, and the
    packages in `Fact`, `Shape`, `Remedy` and `TargetResolutionFailure::NotFound` are of this type.
    `Display` writes the English text, and its message is translated;
  - `piko_db::solve::Universe::satisfiers` also lists a package that satisfies the dependency through
    its own name in its `%PROVIDES%`;
  - `piko_txn::history::read` returns `piko_txn::history::Problem::Unreadable`. `Log` and `Store` are
    about a write alone;
  - `piko_net::Event::Progress` no longer counts the bytes that were already on disk, and the total of
    `Event::Started` is what is still to come. `Event::Discarded` gives the bytes that must be
    received again: a sink that shows a total adds them to it;
  - `piko_net::PackageFetch` has `signature_only`, which fetches the `.sig` of a package that is there
    already;
  - `piko_dbus::Error` has `Stopping`, for a service that exits (call again), and `Failed`, for a
    fault of the service. Both were `Busy`;
  - `piko_db_write::LocalDbWriter::new` refuses a database that holds something but has no
    `ALPM_DB_VERSION`. It wrote a new one;
  - the D-Bus methods `Install` and `InstallFiles` with the option `refresh` ask polkit once, for the
    install action, before the refresh;
  - a refresh over D-Bus ends with `committed` when each database is done, even when the caller
    cancelled it at the end. A cancelled refresh sends no `DatabaseRefreshed` for the databases that
    it did not reach. They were reported as failed.

### Fixed

- Dependencies and plans:
  - a package that provides its own name in the version asked for satisfies a dependency.
    `piko install libvirt-storage-gluster` failed with "nothing satisfies libvirt=12.10.0" while
    `libvirt 1:12.10.0-2` was installed. The removal of such a package is refused, or cascades with
    `-c`, when an installed package needs it, and "Required By" lists that package;
  - two installed packages in conflict no longer block every transaction, and `piko remove -c` of
    another package no longer removes one of the two;
  - a plan that needs an installed package to leave is found in cases where piko said that the
    request was impossible. When a dependency of a named package is missing, piko proposes to drop
    that package;
  - an install, an update and `piko remove -s` refuse when an install reason changed while they asked
    for a confirmation. They wrote the old reason back, or removed a package marked as explicit;
  - a refusal translates the origin of a package, "installed" or "file", and says it once.
- Databases:
  - one package whose metadata is not UTF-8 no longer makes the whole repository unreadable;
  - an installed package whose recorded size or install reason is invalid no longer stops every
    transaction. `piko check` names the field, and `piko mark` writes a valid reason;
  - a database or a package made of several gzip files put end to end is read whole, as pacman does;
  - a repository database dated further in the future than the system can represent no longer stops
    its updates;
  - `piko search` finds a package whose metadata cannot be read by a part of its name;
  - one installed package whose metadata cannot be read no longer makes `piko info` fail for every
    installed package, nor hides "Required by" in `piko-gui`. Both name that package, because the
    list can lack it;
  - `piko owns` names the packages whose file list cannot be read when one of them could own the
    path. It said "No package owns" with no warning;
  - `piko why` and `piko list --orphans` no longer say "cannot plan" when they refuse because an
    installed package cannot be read;
  - a package that names one group twice is listed once in that group;
  - `piko_db_write::AtomicFile` and `piko_db_write::ResumableFile` accept a bare file name as the
    destination. They wrote the file, then returned an error.
- Downloads:
  - a refresh downloads again a database that is damaged, or that lacks the signature its `SigLevel`
    requires. Only `--force` repaired it;
  - a package in the cache without its required signature gets it from the servers, and piko asks the
    next server when one does not have it. piko refused the package until it was deleted from the
    cache;
  - a file smaller than the package its repository declares, such as the login page of a network,
    makes piko ask the next server. It went into the cache;
  - a full disk stops a download at once. piko sent the request to each server;
  - the progress no longer goes past 100 % when a download resumes or starts again;
  - piko asks a server on this machine (`http://localhost`) directly, not through the proxy;
  - when piko keeps a database because the servers have an older one, it also names the servers that
    failed.
- Scriptlets and hooks:
  - a scriptlet that uses all the memory is killed alone. systemd stopped the whole piko service, in
    the middle of the transaction;
  - a scriptlet or a hook that prints a NUL character no longer stops a transaction of `piko-gui`
    part way;
  - scriptlets run in a system where `/tmp` is a symbolic link. piko started none of them;
  - after a transaction, a hook that piko cannot run no longer stops the hooks that follow;
  - a line of more than 8 KiB that a scriptlet or a hook prints no longer slows piko down.
- Transactions:
  - a warning or an error about a file says why piko could not read, write or remove it, as in
    "Read-only file system", in `piko-gui` too;
  - a directory that no package lists, and that piko creates for a file, has the mode `0755` under
    any umask;
  - the warnings of the disk space check are limited to 100, with the count of the others.
- `piko merge` and the merge of `piko-gui`:
  - a `.pacnew` or a `.pacsave` is merged against the version of the package that the user edited,
    which the history gives. When a `.pacnew` had waited for a second update, the merge dropped the
    changes of the first one, and showed no conflict. When the history does not say which version it
    is, each difference is a question;
  - a merge is no longer written over a file that changed while the user was merging.
- The history:
  - a transaction whose record was cut, on a full disk or by a power cut, no longer hides the next
    one;
  - the transactions keep the order in which they ran when the clock was set back;
  - a log or a history that cannot be read is reported as such, in the language of the user. piko
    waited for ever when the disk failed to read `pacman.log`;
  - what a scriptlet or a hook prints is no longer read as an event of the log. A package could show a
    false transaction by printing "transaction started".
- `piko key`:
  - `delete --secret` deletes the key when GnuPG can ask nothing, as in a script or a container, and
    says so when the key is still there. It kept the key, and said that it was deleted;
  - `populate` skips a revoked key of the list of trusted keys, and names it. It stopped there, and
    trusted none of the keys that follow;
  - `populate` with no name fails when it cannot read the name of a keyring. It left that keyring out;
  - a user who is not root can check signatures right after `populate`, `add`, `lsign-key` or
    `delete`;
  - piko can open a keyring that it created or changed under a umask of `002`;
  - a file that does not match its signature is refused as such when the key is disabled too.
- These commands fail where they exited with success: `piko key add`, `lsign-key` and `delete` when
  they are given nothing, `piko key add` for a file that holds no key or a truncated one, and
  `piko merge` when it could not read a pair of files.
- `piko check-updates --dbpath` dates the last refresh of the database it reads, not the one of
  `pacman.conf`.
- The columns of `piko list --groups` and of `piko history` line up when a name has accented letters.
- `piko-daemon`:
  - no longer refuses as `Busy` a transaction asked for as soon as the last one has finished;
  - removes at its next start the copies of package files that a killed service left in
    `/var/cache/piko-daemon`.
- `piko-gui`, during a transaction:
  - says that the service stopped, failed or gave up the transaction, keeps the warnings and the log
    on the screen, and reads the system again. It waited for ever, closed the dialog with no reason,
    or said that another transaction was in progress;
  - still answers after the dialog that says that another transaction is in progress, and "Try again"
    shows the transaction;
  - shows no plan, question, authorization dialog or error for a transaction that is cancelled;
  - says that a cancelled transaction stopped between two steps, and that a refresh which failed
    changed no package. It said the opposite of both;
  - counts the verified packages up to their number, and the files of a download without their
    signatures;
  - shows one row for the refresh of a repository whose name has a dot in it.
- `piko-gui`, on its screens:
  - reads the system again when the user comes back to it after another tool changed it, or after an
    error such as a mistake in `pacman.conf`;
  - keeps the repository of a search, the tab and the file filter of a package, and the packages
    marked to be reinstalled when it reads the system again. The mark of a group or of a virtual
    package goes once it is installed;
  - no longer says that the system is up to date when the database of a repository cannot be opened.
    It names the repository;
  - counts the updates again in the sidebar after a transaction started from any screen;
  - asks for the keys again after a failure or a dismissed password, and only while their screen
    shows;
  - stops "Remove the identical files" at the first password dialog that is dismissed. A merge that is
    dismissed keeps the versions chosen, and the list of the `.pacnew` files follows a transaction;
  - fits the history and the keys in a narrow window, where the details were cut;
  - says that the history shows the last 200 transactions when there are more, and that no package
    matches when a filter leaves an empty list;
  - shows the name of a keyring as it is, with a `<` or a `&` in it;
  - gives a screen reader the line and the version of each choice in a conflict of a `.pacnew`.

### Security

- A signature that GnuPG stops before judging is an error. piko read the file as unsigned, so a
  `SigLevel` with `Optional` accepted it, even when it had been changed.
- `piko key populate` reads the lists of trusted and revoked keys before it imports the keys. When the
  list of revoked keys could not be read, a new key that it names was imported, and could be valid.
- A local user can no longer cut `piko-daemon` off from the system bus with one message whose header
  has an unknown field (RUSTSEC-2026-0724).
- A local user can no longer cut `piko-daemon` off from the system bus with one invalid message, or
  make it use up to 3 GiB of memory with one method call (RUSTSEC-2026-0740).
- The memory that a repository database can take is bounded whatever it holds. One of a few kilobytes
  could take more than 1 GB.

## [1.2.1] - 2026-12-24

### Fixed

- fish and zsh describe the commands and the options of `piko` in the language of the user (#8).
- The completions that `piko` prints in another language than English complete the aliases of the
  commands, such as `piko in`.

## [1.2.0] - 2026-12-22

### Added

- `piko-gui` sorts the packages of a repository and of a group by name, by size or with the
  installed ones first, and those of a group by repository too.
- Shift with a click on a check box of `piko-gui`, or with Space, marks every package shown from
  the last one marked. After a mark is removed, it removes the marks of the range.
- `piko-gui` opens at the size it had when it closed, and maximized if it was.
- `piko` has a manual page for each command, in English: `man piko`, `man piko-install`,
  `man piko-key-init`.
- bash, fish and zsh complete the commands and the options of `piko`, and the names of packages
  and repositories.
- For a package of piko: `just destdir=<dir> install` puts the manual pages and the completions
  in place. A package that copies the files itself runs `just piko-assets` after the build, and
  installs what it writes below `target/share`.
- `piko merge` and `piko-gui` show up to three lines around each conflict of a `.pacnew`, which name
  its section or its comment. `piko-gui` shows the lines of the original version in each conflict
  too.
- "Show the resulting file" in `piko-gui` numbers the lines, and colors those that your version or
  the package changed.
- `piko check-updates --norefresh` compares with the databases already on disk, the copies of
  the last check included when they are newer, and downloads nothing.
- `piko report` names the hooks that an interrupted transaction did not reach, and the commands
  that run them. A new kernel could otherwise be left with no initramfs.
  `piko_txn::journal::Record` has `missed_hooks`.
- `piko-gui` shows each warning that `piko` prints about a transaction, a refresh and the
  configuration: a `.PKGINFO` problem, what `CheckSpace` could not measure, a cache directory
  passed over, a server skipped, a record not written, a hook that failed or was skipped, a backup
  not preserved, and each note of a refresh. Its home screen lists the problems of `pacman.conf`
  and of the databases. The service sends each one as a `Notice`.
- `InstallFiles` sends `Progress` of the phases `copy` and `sync`, and `piko-gui` shows them.
- For a frontend:
  - `piko_db::solve::StepDetail` has `repository`, and `piko_db::updates::Update` has
    `repository`;
  - `piko_txn::merge::Merged` has `context`, the shared lines around a block, and
    `resolved_blocks`, the lines the merge writes for each block;
  - `piko_txn::PackageSource::prefetch_with` and `piko_net::Refresher::fetch_packages_with`
    announce each package on hand during the downloads;
  - `piko_txn::session::UpdateCheck` has `refresh_with`, `last_refresh` and `usable`;
  - `piko_net::FreshnessNote` has `ProbeRefused`, `message` and `is_warning`, and
    `Refreshed::kept_message` concludes a refresh that kept its database;
  - `piko_dbus::level::NOTE` marks a notice where nothing is wrong;
  - the warnings above come from `piko_net::Event::notice`, `piko_txn::Report::warnings`,
    `piko_txn::Error::remedies`, `piko_txn::DownloadDir::notices`,
    `piko_txn::pkginfo::Problem::message_for`, and `diagnostic_messages` on `PacmanConfig`,
    `LocalDatabase` and `RepoDatabase`;
  - the messages of `piko_txn::space::Problem`, `piko_txn::pkginfo::Problem`,
    `piko_txn::pkginfo::PkgInfoError`, `piko_txn::history::Problem`,
    `piko_db::local::Diagnostic`, `piko_db::repo::RepoDiagnostic`,
    `piko_db::config::ConfigDiagnostic` and `piko_db::config::Unregistered`.

### Changed

- `piko check-updates`, `piko plan` and the plan shown before a transaction name the repository of
  each package, after its version. A script that reads the last word of a line of
  `piko check-updates` must read the fourth one.
- The menu of `piko merge` says what each answer does to the two files, and names
  `(C)hoose at each conflict`: piko asks about the conflicts alone. The letters are the same.
- `piko check-updates` refreshes copies of the databases in `~/.cache/piko/updates` before it
  compares. It needs no root and never changes the databases of the system. A script that must
  not use the network passes `--norefresh`. It fails when it could not check a repository, after
  it lists the updates it found.
- An update of `glibc`, `systemd`, a kernel or CPU microcode puts its new files in place at once,
  once they are on the disk, and is flushed before the next package starts. Deleting the old files
  first left no program able to start for about 115 ms.
- A transaction waits for the disk less often: `post_install` and `post_upgrade` run after the
  packages that follow are extracted too, in plan order. Only a `pre_*` function or a removal
  flushes the packages before it. After a power loss, `piko report` can name more packages.
  A frontend receives `Event::ScriptletStarted` for a `post_*` function after the
  `Event::FlushStarted` of its group.
- Each package is checked as soon as it is downloaded, while the others arrive, and
  `piko install -w` checks the cached ones on several threads. A Ctrl+C stops these checks; a
  frontend passes its flag to `piko_txn::download_only_with`.
- A refresh that asks other servers for a newer database, past `--max-age`, takes a refused
  signature as a note, keeps its outcome and asks no further server.
- A scriptlet or a hook runs in a session of its own, with no terminal. A frontend that ends its
  own process during a transaction calls `piko_txn::exec::interrupt` first.
- `piko` prints in the language of the user the problems of `pacman.conf`, of the databases and of
  a `.PKGINFO`, what `CheckSpace` could not measure, and a record not written.
- Many messages of `piko` and `piko-gui` are reworded. A script that matches their text must
  follow.
- A refused signature names the owner of the key after its fingerprint, as pacman does.
  `piko_sig::SignatureOutcome` and the trust, disabling and revocation variants of
  `piko_sig::Rejection` have `signer`.
- `piko_sig_write::SkippedLine::reason` is a `SkipReason`, and `piko key populate` gives it in the
  language of the user.
- `piko_dbus::KeyEntry`, `StepEntry`, `ConflictEntry` and `PendingEntry` are structs with named
  fields, with the signature of the former tuples: read `entry.verdict`, not `entry.5`.
- `piko-daemon` runs at most `piko_dbus::MAX_READS` calls of `ReadPending` at once, and answers
  `Busy` past it. `piko_dbus::MAX_PATH_LEN` bounds the path of a pending file.
- A failed request to a server is `piko_net::Error::Request`, with the URL and the reason, not an
  `Error::Io` with `IoAction::Download`.
- Faster: finding the hooks of a transaction (48 ms for 100 packages), a search (33 ms over
  `core`, `extra` and `multilib`), the filters of `piko-gui`, the details of an installed package,
  the signature checks (`piko_sig::Keyring` reads each key once: open one per transaction), and a
  `-c` removal with many dependents (26 ms for `glibc`).
- A search finds a package with an invalid checksum or architecture by its description too.

### Removed

- `piko_dbus::Error::NotImplemented`: no version of the service answers it.

### Fixed

- `piko-updates`:
  - keeps working when a panel or a notification server stops answering: a call fails after 25 s;
  - sends its notification again when a transaction changes the number of updates;
  - compares again after another tool refreshes the databases, once no transaction holds the lock;
  - exits when its notification server leaves the bus.
- `piko-gui` drops the result of an older read of the system, and a selection change made while
  the screens follow another one reaches every screen. "Install package files" shows `.pkg.tar.xz`
  files.
- `piko-daemon`:
  - no longer exits in the middle of a call after a minute of idleness;
  - ends a transaction whose worker fails with `Finished`, and takes the next one;
  - stops a transaction between two steps when it loses the bus;
  - stops the copy of `InstallFiles` on a cancel;
  - closes the password dialog of a transaction that ends or a caller that leaves;
  - cuts a message of more than 256 parts, ending it with `piko_dbus::CUT`.
- A key typed before a question no longer answers it: piko discards it, as pacman does.
- `piko check-updates` with an unreadable `pacman.conf` fails at once, `piko plan` with no target
  refuses before it opens the repositories, and each fallback to a default path is said once.
- A file the system refuses to delete during a removal or an update is reported, on the terminal
  and in `pacman.log`. `piko_txn::Report` has `removal_problems`, and both variants of
  `piko_txn::progress::StepOutcome` have `left`.
- A removal or an update keeps a link you put in the place of a directory, such as `/opt` on
  another disk, and names the files of the removed package that stay beneath it. An update of a
  package with files beneath the link is refused before anything changes.
- A Ctrl+C during a commit no longer ends the running scriptlet or hook; it says that piko
  finishes the packages in progress, and that a second Ctrl+C leaves them half applied.
- A transaction that stops part-way shows what its steps left: `.pacnew` and `.pacsave` files,
  failed scriptlets and warnings. `piko_txn::session::Stopped` has `report`.
- An error that hides another one names both: `piko_txn::Error` has `JournalNotRemoved` and
  `NotRecorded`.
- `piko report`:
  - keeps the steps after a damaged journal line in place (`piko_txn::journal::Intent::Unreadable`);
  - offers `--overwrite '*'` only for the packages that can have started
    (`piko_txn::journal::Record::stopped`).
- `piko history` shows the last transactions of a `pacman.log` over 64 MiB.
- A line of `piko-sync` that is not UTF-8 no longer stops the later refreshes from being recorded.
- A merge on a full disk keeps your configuration file: piko writes `<name>.piko-merged` first.
  `piko_txn::Error` has `MergeCutShort`.
- A `.INSTALL` that cannot be written whole no longer stays in `/tmp`.
- piko downloads when the program that started it left descriptors open: the helper closes them.
- With `CheckSpace`, an update no longer warns about each file `NoExtract` kept off the disk.
- An install warns when a directory on disk has other permissions than the package gives it, as
  pacman does, and changes nothing (`piko_txn::install::Extraction::directory_modes`).
- `piko check` shows permissions as `chmod` takes them (`755`), and shows the error when an entry
  cannot be opened.
- An update installs every package that replaces an installed one, as pacman does. Of two that
  conflict, such as `kodi` and `kodi-gles`, piko takes the first: name the other to get it.
  `piko_db::solve::Planned` has `replacements`.
- An update leaves an installed package in place, and says so, when its replacement's name is
  already taken from another repository (`piko_db::solve::Request::blocked_replacements`).
- With `IgnorePkg`, an update names each change it holds back, the new version included.
- A conflict with `libfoo.so` matches each package that provides it, such as `libfoo.so=1-64`.
- A hook no longer counts its `Depends` as missing because another package's entry is unreadable.
  `piko info` and `piko-gui` mark the optional dependencies the same way.
- A malformed file list in a `.files` database says why (`piko_db::Error::RepoFilesUnparsable`).
- A change to a database entry keeps a carriage return at the end of a value.
  `piko_db_write::RecordError` has `CarriageReturn`.
- When the system refuses a new thread, the threads that started do the work. A download with no
  watchdog, a hook with `NeedsTargets` and a command with no signal handler give an error.
- A check for updates is no longer refused as running just after another one ended.
- A database entry that cannot be written, on a full disk, puts the old entry back.
- Two `piko install` of one URL at once no longer empty the cached package.
- The file list of a package keeps a `NoExtract` directory that holds an installed file. Reinstall
  a package to correct its list.
- `piko key`:
  - shows a user ID that is not UTF-8, with a replacement character per unreadable byte;
  - `list-keys` with a pattern groups each key by its own origin in a keyring with two master keys;
  - `init` repairs a keyring that lost its `trustdb.gpg` with a new master key, and says to run
    `populate` again (`piko_sig_write::InitOutcome::master_key_replaced`);
  - reports a GnuPG failure as one, and an identifier that several keys match
    (`piko_sig_write::Error::KeyAmbiguous`).

### Security

- `piko-gui` follows the signals of a transaction only from the service that created it. Any
  program on the system bus could show it a false plan, question or end.
- The "Website" button of `piko-gui` opens only an `http` or `https` address, which the package
  chooses.
- piko refuses a plan past `piko_db::Limits::solve_max_lookups` (`piko_db::Error::TooManyLookups`).
  A repository of packages that all provide and need one name took a minute and 1 GiB.
- An error about a malformed database line quotes 256 characters at most.
- piko never replaces `/etc/passwd`, `/etc/shadow`, `/etc/group`, `/etc/gshadow`, `/etc/subuid`,
  `/etc/subgid`, `/etc/fstab` or `/etc/crypttab` with a `.pacnew`, a `.pacsave` or a merge.
  `piko merge` and `piko-gui` offer to remove the pending file. `piko_txn::merge::apply` fails with
  `Error::ProtectedFile`, `piko_txn::merge::Pending::is_protected` names them, and the service
  lists them with the verdict `protected`.
- `piko check` reports a setuid, setgid or sticky bit added to a package file.
- `piko key populate` removes the owner trust of each revoked key, and trusts no disabled key.
  Run it once to repair an existing keyring.
- piko refuses a signature whose primary key is weak, DSA or RSA under 2048 bits. `piko_sig::Status`
  and `piko_sig::Rejection` have `WeakPrimaryKey`.
- `piko key populate` refuses a keyring name with a slash.
- piko never contacts a keyserver, whatever `auto-key-retrieve` says.
- As root, a check for updates uses no copy in a directory another user could change
  (`CheckFailure::Untrusted`).

## [1.1.0] - 2026-12-16

### Added

#### Graphical interface

- `piko-gui`, a frontend built with Relm4 over GTK 4 and libadwaita, in English and French. It
  needs Rust 1.93 to build, and GTK 4.20 and libadwaita 1.8 to run. The other crates still build
  with Rust 1.90.
- It runs as an ordinary user. `piko-daemon` makes each change, and polkit asks for the password.
- Its screens: Home, Updates, Search, Installed (explicit, orphans, foreign), Groups,
  Repositories, History, .pacnew files (compare and merge, conflict by conflict), and Keys (read
  only).
- The details of a package show its dependencies, its files and why it is installed.
- Packages marked on any screen go into one transaction, to install or to remove, never both.
- A transaction shows its plan, its progress, the output of scriptlets and hooks, and the files it
  left. A refusal says why, and offers the dependents or the exact `--overwrite` when they help.
- A transaction continues in the background when the window closes, and a notification ends it.
- Keyboard shortcuts (Ctrl+?) and names for screen readers.

#### Available updates

- `piko-updates` checks for updates as the user, three minutes after login and every day, into
  `~/.cache/piko/updates`, never over a metered connection. It shows an icon in a panel that takes
  a `StatusNotifierItem` (GNOME needs its AppIndicator extension), sends a notification, and
  publishes the updates as `org.manjaro.Piko.Updates1` on the session bus.
- `piko-gui`'s preferences turn the check on or off. Without them, run
  `systemctl --user enable --now piko-updates-check.timer`.
- `piko-gui` shows the updates of the last check when it is newer than the last refresh. "Update
  all" then refreshes first.

#### Translations

- Every text of piko is in `locales/`, with a guide for translators.

#### Command line

- `piko check-updates` says when the repositories were last refreshed, by pacman, pamac or piko,
  and warns about each repository piko's last refresh could not check.
- `piko plan`, `piko install` and `piko update` show the download size of each package.
- A file conflict prints the `--overwrite` options that release exactly those files, up to ten.
- `piko merge` has `(C)hoose each change`. `(M)erge` does the same when no older build is cached.
- `piko install` and `piko update` advise a restart after an update of the running kernel, the CPU
  microcode, `glibc` or `systemd`.
- piko reads xz packages and databases, and refuses an xz dictionary over 128 MiB.
- A refresh writes `synchronizing package lists` to the `LogFile`, and records each repository's
  result in `<dbpath>/piko-sync`.
- `just install` installs the command, the service and the interface;
  `just destdir=<dir> gui-install` stages the interface.

#### Service

- The plan needs no password in an active session (`org.manjaro.Piko1.plan`); `Commit` asks. A
  client expects `NotAuthorized` from `Commit` and `Dismissed` from each method that asks polkit.
  A plan stays for one hour at most.
- An `Upgrade` with `refresh` asks for `org.manjaro.Piko1.upgrade` once, before the refresh.
- The polkit messages are in French too.
- New signals: `PlanDetails`, `ScriptletLine`, `HookLine`, `FileConflicts`, `RetryWith`,
  `PendingLeft` and `RestartAdvised`. `Progress` names each hook.
- `Install`, `InstallFiles` and `Upgrade` take `overwrite`, which asks for
  `org.manjaro.Piko1.overwrite`.
- `ListPending`, `ReadPending` and `ResolvePending` (`org.manjaro.Piko1.list-pending`,
  `org.manjaro.Piko1.merge`), and `ListKeys` (`org.manjaro.Piko1.list-keys`).

#### Libraries

- `piko_txn::session::UpdateCheck`, and `piko_txn::history::last_recorded_refresh` and
  `last_refresh`.
- `piko_dbus::updates`, with `FRONTEND` and `SHOW_UPDATES`.
- `piko_db::solve::describe_steps`, and `StepDetail::package`.
- `piko_txn::merge::read_pair` and `merge_lines`; `merge::Problem` is a `piko_i18n::Message`.
- `piko_txn::conflict::Overwrite::exact_pattern`, `exact_patterns` and `Blocker::is_releasable`.
- `piko_txn::session::Refusal::cascade` and `piko_txn::Report::restart_advised`.
- `piko_sig_write::KeyringAdmin::overview`, with `KeyInfo`, and `DEFAULT_KEYRINGS_DIR`.
- `piko_i18n::audit::calls`, to check a frontend's message calls against its catalog.

### Changed

- piko needs Linux 5.6 or later.
- `piko key list-keys` groups the keys by origin, with their validity, algorithm and dates. A
  script that read the owner trust or the `Uid` prefix must change.
- `piko key verify` gives the status and the trust in words, in your language.
- A package another one names as an optional dependency is not an orphan, as in `pacman -Qdt`.
  A frontend that matches `piko_db::solve::WhyResult` adds an arm for `Optional`.
- `piko search` ranks closely and orders every database in one list.
  `LocalDatabase::search` and `RepoDatabase::search` return a `piko_db::search::Relevance`.
- `piko info` prints `Repository` after `Version`, for an installed package too.
- "Optional For" counts a package whose other fields are invalid.
- A repository with no `.sig` is decided by its `SigLevel` before the keyring opens.
- `piko_db::compression::Format` has `Xz`: a frontend that matches it adds an arm.

### Removed

- `pikostrap -N`: run `pikostrap` as root.

### Fixed

- `--overwrite` accepts a full path, `/usr/bin/foo`, as pacman does.
  `piko_txn::conflict::Overwrite::from_patterns` takes the installation root.
- `pikostrap` writes the transaction log into the new root only.

## [1.0.0] - 2026-12-02

These are the changes since 0.9.0, the release candidates included.

### Added

- piko speaks French when the locale selects it. `LC_ALL=C` keeps English. Names, versions, dates,
  `piko conf` and `pacman.log` are never translated.
- A package download resumes from `<package>.part`, the name pacman uses. A database is downloaded
  whole.
- `piko-daemon`, a D-Bus service on the system bus (`org.manjaro.Piko1`). It installs, removes,
  upgrades, installs files and refreshes, under polkit, one transaction at a time. Only the caller
  that created a transaction controls it, and a stop of the service stops it between two steps.
- `piko-dbus`, the D-Bus interface. A frontend needs it and `piko-i18n` alone.
- `piko-i18n`, the translatable messages: library errors implement `Localize`, and a `Catalog`
  renders them.
- `piko_txn::session`, the sequence of the `piko` commands: `Settings::from_config`,
  `open_repositories`, `prepare_install`, `prepare_removal`, `execute`, `refresh`, and `Refusal`.
- `piko_sig::database_check`.

### Changed

- `--max-age` defaults to 40 days.
- A count takes its singular or plural form.
- Each public item of the libraries has one path: shared items at the crate root, domain items in
  their module (`piko_db::local::LocalDatabase`). `local::schema_version::check` is
  `local::check_schema_version`.
- Results, reports and failures are `#[non_exhaustive]`, and so are `piko_net::PackageFetch` and
  `piko_db::config::RepositoryConfig`, which have a `new`. Each crate's "Stability" section states
  the rules.
- The internals of the solver, the commit engine and the signature crates are private, and no
  `gpgme` type is public.
- A reason held as English text is a type a frontend can match, such as `piko_txn::Obstacle` and
  `piko_net::Uncheckable`.
- `piko_net::DownloadSettings` holds the sandbox and the limits. `DownloadingSource::new`,
  `TransactionPlan::source` and `file_target::fetch_url` take it. `piko_net::Limits` has
  `stall_timeout`.

### Security

- A package file named by path or URL falls under the global `SigLevel` when `pacman.conf` sets no
  `LocalFileSigLevel` or `RemoteFileSigLevel`. On Arch, `piko install <url>` installed an unsigned
  package. A frontend reads `Options::effective_local_file_sig_level` and
  `effective_remote_file_sig_level`.
- `piko_sig::Policy::for_package` and `for_database` require a trusted signature for a level that
  still carries `USE_DEFAULT`.
- Each `piko key` subcommand refuses a keyring another user could change. Repair it with `chown`
  and `chmod`.
- A name or a version can no longer send an escape sequence to the terminal, and a version with a
  control character is refused.
- A URL's user name and password appear in no log, history or error.
- The download helper connects to no UNIX socket a path names, with Landlock ABI 9.
- `piko_db_write` refuses a member name that is not one plain file name.
- A hostile repository can no longer stall the planner for hours, fill memory with a large tar
  header, or panic piko with a twenty-digit soname version.
- piko builds with `zstd`, `zstd-safe`, `url` and `rustix` versions that fix RUSTSEC-2026-0391,
  RUSTSEC-2026-0398, RUSTSEC-2026-0403, RUSTSEC-2026-0592 and RUSTSEC-2026-0486.

### Fixed

- `--root` with no `--dbpath` uses the database and the log inside that root, as pacman does. Pass
  `--dbpath` to keep the running system's.
- `piko merge` accepts a path as `--output` prints it, and refuses one that names no pending file.
- `piko info` and `piko files` work when `pacman.conf` cannot be read, and `piko refresh` then
  writes no `LogFile` line.
- `piko install <url>` prints `Fetching` before the download.
- `piko report` says to remove `db.lck` first, and its commands repeat `--config`.
- `piko key init` never joins an option to an unterminated last line.
- `piko remove` stops between two packages on Ctrl+C, a hangup or a terminate request.
- `piko remove --nodeps` removes a package once when two targets name it.
- A removal that cannot become a transaction is reported before the `HoldPkg` question.
- A conflict removes only the packages that cannot stay.
- An unreadable hook file refuses the transaction before it starts, as pacman does.
- A package with a hard link to a file it does not ship, a non-UTF-8 member path or a NUL in a
  database value is refused before anything is written.
- A hard link whose target `NoExtract` skipped is skipped too.
- A package directory replaces a file that conflict detection lets through.
- A removal keeps an empty directory a package of the same transaction ships.
- `CheckSpace` measures a member by its PAX `size` record.
- A transfer is given up only after 10 s with no bytes, not after 60 s in all;
  `DisableDownloadTimeout` turns that off.
- A parallel download asks every `CacheServer` before any `Server`.
- A `304` to an unconditional request counts as a failed server.
- A download works in a PID namespace that kept the host's `/proc`.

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
