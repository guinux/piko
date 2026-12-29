# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added

- `piko undo` undoes the last transaction: it installs again, from the package cache, each version
  the transaction replaced or removed, and removes each package it installed. Run it again to undo
  the one before. `piko plan --undo` shows what it would do. It downloads nothing, and refuses when
  a version is not in the cache, when pacman ran the last transaction, or when another tool changed
  the installed packages since. The former content of a file that `--overwrite` replaced or
  `--nosave` deleted does not come back, and piko names the file before it asks. It also names each
  configuration file that it keeps and whose `.pacnew` was merged or deleted since the transaction:
  the previous version can fail to read it.
- `piko history` marks each transaction that was undone, and names each file that `--overwrite`
  replaced or `--nosave` deleted.
- `piko mark --asdeps` and `piko mark --asexplicit` change why installed packages are installed, like
  `pacman -D`. When one of the names is not installed, nothing is changed. `piko history` shows the
  change, and `piko undo` keeps it when it undoes an older transaction. It also keeps the reason
  that a later install of the same version chose.
- `piko check --database` checks the installed packages against each other, like `pacman -Dk`. It names
  each dependency that no installed package satisfies, each pair of packages in conflict, and each
  file that several packages own.
- `piko report` gives `piko undo` to finish an undo that was interrupted.
- The history of `piko-gui` undoes the last transaction, and marks each one that was undone. It
  shows the plan, and what does not come back, before it asks for a password. The button names what
  happens to the packages, such as "Downgrade these 3 packages…", and the plan says that the settings
  and the data do not go back to an earlier state.
- `piko-gui` lists the packages to downgrade apart from the packages to update.
- The history of piko (`piko-history`) records the architecture and the install reason of each
  package that a transaction replaced or removed, and a checksum of the packages installed before
  it. A transaction made before this version has none of them.
- An update of the running kernel leaves its modules on disk, so a device plugged in before the
  restart still works. The first transaction after a restart with another kernel deletes them.
- After a transaction, piko names the services that still run the old version of a file it replaced,
  and asks which ones to restart. The default answer is none. With `--noconfirm`, it only shows the
  `systemctl` command. The end page of a transaction in `piko-gui` has a check box for each service,
  and a button that restarts the checked ones.
  The display manager, the login prompts and the system bus are never restarted: piko says to log out
  or to restart the system. A service that runs one job (`Type=oneshot`), such as a backup, and one
  that systemd refuses to stop are not restarted either.
- piko refuses an install or an update that leaves a package without a shared library: one that needs a
  library the transaction removes, or another version of a library than the system has. Nothing is
  changed, and the usual remedy is `piko update`. `--allow-broken-links` goes on anyway, and `piko-gui`
  offers it on the page of the refusal. It is a warning only for a package that is in no repository,
  which its user has to rebuild, for a library that the package does not declare a dependency on or
  has a copy of, and for `piko undo` and `piko remove`. piko keeps the libraries that each package needs in
  `<dbpath>/piko-links`, about 200 KiB, so that it does not read every program again. The file can be
  deleted: the next transaction that removes a library makes it again.
- When a package or a database is signed with a key that is not in the keyring, piko says what to do:
  install the keyring package of the distribution first, or add and locally sign the key of another
  repository. `piko-gui` shows it under "What to do". The refusal of the signature of a package names
  its repository.
- While a transaction of `piko-gui` changes the system, logind refuses a shutdown, a restart and a
  suspend, and names piko as the reason. This holds for root too: an administrator must authenticate
  to ignore the lock. Closing the lid can still suspend the machine: `LidSwitchIgnoreInhibited` of
  `logind.conf` decides it.
- `piko-gui` shows, with the plan, what the command prints: the updates that `IgnorePkg` and `IgnoreGroup`
  hold back, the replacements that are not made, the broken dependencies of the installed packages,
  the dependency cycles, and the choices where pacman would have tried another package first. An
  update that was held back said only that there was nothing to do.
- For a frontend:
  - `piko_db::solve::PlanNote` is one sentence about a plan. `piko_db::solve::ResolutionNotes::notes`,
    `piko_db::solve::Plan::notes`, `piko_db::solve::Expansion::note` and
    `piko_db::solve::IgnoredChange::note` build them. The D-Bus service sends them as notices of the
    levels `warning` and `note`;
  - `piko_dbus::Error` has `Stopping`, for a service that exits: call again. It has `Failed`, for a
    fault of the service. Both were `Busy`;
  - `piko_dbus::without_nul` makes a text that a D-Bus string can hold;
  - `org.manjaro.Piko.Updates1` has the method `CheckQuietly`, for a client that shows the result
    itself: `piko-updates` shows no icon and sends no notification for it;
  - `piko_sig::Rejection` and `piko_net::Error` have `remedies`, and `piko_txn::Error::remedies` now
    answers for an unknown key. The D-Bus service sends them as notices of the level `remedy`, after
    a refresh too;
  - `piko_txn::Error` has `ReasonStale`, for an install reason that changed since the plan;
  - `piko_txn::Error::SignatureRejected` has `repository`, and `piko_txn::Published::in_repository`
    sets it;
  - `piko_txn::Transaction` has `link_problems` and `allow_broken_links`, and
    `piko_txn::links::Problem` is one such package. The refusal is `piko_txn::Error::BrokenLinks`.
    `piko_txn::progress::VerifyEvent` has `LinkCheckStarted`, and the D-Bus service sends `Progress`
    of the phase `links`;
  - the D-Bus methods `Install`, `InstallFiles` and `Upgrade` take the option `allow-broken-links`,
    and `RetryWith` names it after such a refusal;
  - `piko_db::solve::InstallFailure` has `BreaksDependencies`, for an install that breaks a
    dependency of an installed package. `piko_db::solve::BrokenRequirements::facts` lists them;
  - `piko_txn::Report` has `stale` and `stale_note`, and `piko_txn::services::restart` restarts the
    services. `piko_db::Limits` has `process_bytes`;
  - the D-Bus service sends `ServicesStale` before `Finished`, and has the method `RestartServices`,
    which asks polkit for `org.manjaro.Piko1.restart-services`;
  - `piko_txn::Report` has `modules_kept`, `modules_problems` and `modules_note`, and
    `piko_txn::conflict::FilesystemContext` has `kept_module`;
  - `piko_txn::history::Former` is a package as it was before a transaction, and
    `piko_txn::history::Record` has `former`, `marked`, `undoes`, `set_before` and `destroyed`. Code
    that builds a `Record` must set them;
  - `piko_db::solve::check_installed` checks the installed packages against each other;
  - `piko_txn::session::mark` changes install reasons, and `piko_txn::history::Marked` is one such
    change. Its `Record` has no action, so a list of transactions leaves it out;
  - `piko_txn::progress::StepOutcome` has `former`;
  - `piko_txn::journal::Journal::begin` takes the id of the transaction that this one undoes, and
    `piko_txn::journal::Record` has it as `undoes`;
  - `piko_txn::session::find_undo` and `piko_txn::session::prepare_undo` plan an undo, and
    `piko_txn::history::undone` names the transactions that were undone.
    `piko_txn::session::next_undo` names the transaction that an undo takes, and lists what the undo
    does to each package;
  - `piko_txn::session::PrepareFailure` has `FormerState`, for an undo that would lead back to
    packages that do not satisfy each other;
  - the D-Bus service has the method `Undo`, which takes the option `overwrite` and asks polkit for
    `org.manjaro.Piko1.undo`;
  - `piko_txn::Report` has `destroyed`, the files that `--overwrite` replaced or `--nosave` deleted;
  - `piko_db::solve::Universe::resolvable` lists the packages that a dependency can bring in.
    `Universe::satisfiers` now also lists a package that satisfies the dependency through its own
    name in its `%PROVIDES%`;
  - `piko_db::with_causes` renders an error with every cause in its chain;
  - `piko_db::Limits` has `repo_descs_bytes`, the most `desc` text that one repository database can
    hold, and `piko_db::Limit` has `RepoDescs`. Code that names each field of `Limits` must add it;
  - `piko_db::DescFieldError` and `piko_db::meta::files::FilesError` have `NotUtf8`, and
    `piko_db::EntryNameError` has `TooLong`;
  - `piko_db::local::EagerView::recorded_install_reason` is `None` when the install reason of a
    package cannot be read, which `install_reason` gives as explicit;
  - `piko_db::fs_util::directory_of` is the directory that holds a path, the current one for a bare
    file name;
  - `piko_db::solve::CandidateLabel` is how a package prints, with its origin.
    `piko_db::solve::describe_candidate` returns it in place of a `String`, and the packages in
    `Fact`, `Shape`, `Remedy` and `TargetResolutionFailure::NotFound` are of this type. `Display`
    writes the English text, and its message is translated;
  - `piko_sig::Error` has `NoResult`, for a signature that GnuPG stopped before judging, and
    `piko_sig_write::SkipReason` has `Revoked`;
  - the D-Bus service has the method `MergePending`, which takes a merge with the bytes of the two
    files it was made from, and refuses it when one of them changed since. `ResolvePending` still
    takes a merge, and does not check this;
  - `piko_txn::merge::Action::UseMerged` has `read`, the pair that was merged, and
    `piko_txn::Error::PairChanged` is the refusal. `piko_txn::merge::Pair` can be built;
  - `piko_txn::merge::find_base` takes the version to find, and `piko_txn::merge::base_contents`
    takes the root and the history. `BaseContents::NoBase` has the version, and `UnknownVersion` is
    new;
  - `piko_txn::history::Record` has `pacnew_replaced`, the `.pacnew` files that took the place of an
    earlier one. Code that builds a `Record` must add it. `pacnew` and `pacsave` now also name the
    files that a transaction of pacman left;
  - `piko_txn::hook::Problem` has `NotRun`, and `piko_txn::space::Problem` has `NotListed`;
  - `piko_txn::history::Problem` has `Unreadable`, which `piko_txn::history::read` returns in place of
    `Log` and `Store`. Those two are now about a write alone;
  - `piko_txn::session::Catalog` has `unopened`, the repositories whose database could not be opened.
    Code that builds a `Catalog` must fill it: `piko_txn::session::RepositorySet::new` sorts what
    `open_repositories` returns. The refusal is `PrepareFailure::Repositories`, and
    `PreparedInstall::unopened` names the repositories the plan does without;
  - `piko_net::Event` has `Discarded`, the bytes of a package that must be received again. A sink that
    shows a sum against a total adds them to the total. `Event::Progress` no longer counts the bytes
    that were already on disk, and the total of `Event::Started` is what is still to come;
  - `piko_net::PackageFetch` has `signature_only`, which fetches the `.sig` of a package that is there
    already. Code that builds a `PackageFetch` without `new` must add it;
  - `piko_net::Error` has `SmallerThanDeclared`, `piko_net::Uncheckable` has `Absent`, and
    `piko_net::FreshnessNote` has `Unavailable`.

### Changed

- `piko-gui` checks for updates with no password. The button "Check for updates", Ctrl+R and F5 take
  the place of "Refresh the repositories", and ask `piko-updates`, which does not change the system.
  "Update all" then refreshes and updates with one password. It took two. "Refresh the repositories"
  stays in the main menu, with a password. Without `piko-updates`, the button refreshes as before.
- Every crate needs Rust 1.93 to build, as `piko-gui` already did. The libraries and the command built
  with Rust 1.90.
- `piko install`, `piko update`, `piko plan` and `piko-gui` refuse a transaction when the database of a
  repository is missing or cannot be used, as pacman does, and say to refresh. They went on without
  that repository: an update left out its packages, and could say that there was nothing to do. A
  package file still installs when a database is missing.
- `piko report` has `--root`. When a transaction with `--root`, `--dbpath` or `--config` stops, piko gives
  the whole command that shows what it left.
- `piko report` no longer says that the steps of a stopped transaction cannot be undone: `piko undo`
  undoes the ones of a transaction that was cancelled, once the journal is removed.
- The progress of a package that goes back to an older version says "Downgrading". It said "Updating".
- `piko update --force --norefresh` is refused. `--force` did nothing.
- The D-Bus methods `Install` and `InstallFiles` with the option `refresh` ask polkit for the install
  action alone, before the refresh, as `Upgrade` does for its own. They opened two dialogs, and
  `Install` opened another one at `Commit`.
- The D-Bus service ends a refresh with `committed` when each database is done, even when the caller
  cancelled it at the end. A refresh that a cancel stops sends no `DatabaseRefreshed` for the databases
  that it did not reach. They were reported as failed.
- The page of a refusal in `piko-gui` has a short title. The reason, which was the title, is under
  "Errors", and a notification still says it.
- piko refuses an install, an update or a downgrade that breaks a dependency of an installed
  package, as pacman does, and names the dependency. It no longer proposes to remove the packages
  that need it. A package in a conflict with a target can still be removed.
- `piko_db::Limits::desc_bytes` bounds a `desc` in a repository database too, where
  `repo_entry_bytes` did. `repo_max_packages` counts each `desc` and each `files` of the database,
  whether it can be read or not, and its default is 131,072 where it was 1,048,576.
- `piko history` and the history of `piko-gui` show the `.pacnew` and `.pacsave` files that a transaction
  of pacman left too.
- A refusal no longer proposes to drop the only package that was asked for.
- `piko_db_write::LocalDbWriter::new` refuses a database that holds something but has no
  `ALPM_DB_VERSION`, as `piko_db::local::LocalDatabase::open` does. It wrote a new one.
- The file lists of a repository take 4 bytes less for each path, which is 39 MiB for `extra`.
- The first `piko key populate` of the Arch Linux keyring takes 5 s, where it took 10 s. Most of what
  is left is the import by GnuPG.

### Fixed

- An install or an update no longer writes the old install reason over one that changed while it asked
  for a confirmation, with `piko mark` or `pacman -D`. `piko remove -s` no longer removes a package
  marked as explicit in that time. They refuse, and nothing is changed.
- A dependency is satisfied by an installed package, or by another package of the transaction, that
  provides its own name in the version asked for. `piko install libvirt-storage-gluster` failed with
  "nothing satisfies libvirt=12.10.0" while `libvirt 1:12.10.0-2` was installed.
- The removal of such a package is refused, or cascades with `-c`, when an installed package needs
  it. "Required By" lists that package.
- The explanation of a refusal translates the origin of a package, "installed" or "file", and no
  longer says that an installed package "(installed) is installed".
- A warning or an error about a file that piko could not read, write or remove says why, as in
  "Read-only file system". The scriptlets, the hooks, the files that a removal leaves, `piko merge`
  and the reason of a failure in `piko history` gave only the path.
- A scriptlet or a hook that prints a NUL character no longer stops a transaction of `piko-gui`. The
  system bus disconnected the service, which then cancelled the transaction part way.
- A scriptlet that uses all the memory is killed alone. systemd stopped the whole piko service, in the
  middle of the transaction.
- A transaction that a frontend asks for as soon as the last one has finished is no longer refused as
  `Busy`.
- `piko-gui` no longer leaves an authentication dialog open for a transaction that was cancelled.
- `piko-gui` says that the piko service is stopping, or that it failed. It said that another
  transaction was in progress.
- The copies of package files that a killed piko service left in `/var/cache/piko-daemon` are removed at
  its next start. They stayed until the next installation of a package file.
- A local user can no longer cut `piko-daemon` off from the system bus with one message whose header has
  an unknown field (RUSTSEC-2026-0724).
- A package that names one group twice is listed once in that group.
- `piko_db_write::AtomicFile` and `piko_db_write::ResumableFile` accept a bare file name as the
  destination. They wrote the file, then returned an error.
- Two installed packages in conflict no longer block every install, update and removal, and
  `piko remove -c` of another package no longer removes one of the two.
- A repository database dated further in the future than the system can represent no longer stops
  its updates.
- A plan that needs an installed package to leave is found in cases where piko said that the request
  was impossible. When a dependency of a named package is missing, piko proposes to drop that package
  from the transaction.
- One package whose metadata is not UTF-8 no longer makes the whole repository unreadable. Only that
  package, or its file list, is missing.
- The memory that a repository database can take is bounded whatever it holds. One of a few kilobytes
  could take more than 1 GB.
- An installed package whose recorded size or install reason is invalid no longer stops every
  transaction. `piko check` names the field, and `piko mark` writes a valid reason.
- A database or a package made of several gzip files put end to end is read whole, as pacman does.
  piko read the first one only.
- `piko search` finds a package whose metadata cannot be read by a part of its name.
- `piko-gui` says that the piko service stopped when it crashes or is killed during a transaction,
  and reads the system again. It waited for ever.
- A signature that GnuPG stops before judging is an error. piko read the file as unsigned, so a
  `SigLevel` with `Optional` accepted it, even when it had been changed.
- A user who is not root can check signatures right after `piko key populate`, `add`, `lsign-key` or
  `delete`. The check failed until root ran GnuPG again.
- `piko key delete --secret` deletes the key when GnuPG can ask nothing, as in a script or a container,
  and says so when the key is still there. It said that the key was deleted, and kept it. GnuPG no
  longer asks a second question.
- `piko key populate` reads the lists of trusted and revoked keys before it imports the keys. When the
  list of revoked keys could not be read, a new key that it names was imported, and could be valid.
- `piko key populate` skips a revoked key of the list of trusted keys, and names it. It stopped there,
  and trusted none of the keys that follow.
- `piko key populate` with no name fails when it cannot read the name of a keyring. It left that keyring
  out.
- `piko key add` fails for a file that holds no key, or a truncated one. It said that no key was
  imported, and exited with success.
- `piko merge` and `piko-gui` merge a `.pacnew` or a `.pacsave` against the version of the package that
  the user edited, which the history gives. They took the newest version in the cache below the
  installed one. When a `.pacnew` had waited for a second update, the merge dropped the changes that
  the package made in the first one, and showed no conflict. When the history does not say which
  version it is, each difference is a question.
- `piko merge` and `piko-gui` no longer write a merge over a file that changed while the user was
  merging. They say so, and the merge can start again from the file as it is.
- A transaction whose record was cut in `piko-history`, on a full disk or by a power cut, no longer
  hides the next one from `piko history` and `piko undo`.
- `piko history` and the history of `piko-gui` keep the order in which the transactions ran when the
  clock was set back. They sorted them by date.
- `piko history`, `piko undo` and `piko-gui` report a `pacman.log` that the disk fails to read. They
  waited for ever.
- What a scriptlet or a hook prints is no longer read as an event of the log. A package that printed
  "transaction started" could show a false transaction in `piko history`, and make `piko undo`
  refuse.
- Scriptlets run in a system where `/tmp` is a symbolic link. piko started none of them.
- After a transaction, a hook that piko cannot run no longer stops the hooks that follow.
- A directory that no package lists, and that piko creates for a file, has the mode `0755` when piko
  runs under a umask such as `077`.
- A line of more than 8 KiB that a scriptlet or a hook prints no longer slows piko down.
- The warnings of the disk space check are limited to 100, with the count of the others.
- piko can open a keyring that it created or changed under a umask of `002`.
- A file that does not match its signature is refused as such when the key is disabled too. The
  reason was the disabled key.
- A refresh downloads again a database that is damaged, or that lacks the signature its `SigLevel`
  requires. It said "up to date" as long as the server had nothing newer, and only `--force` repaired
  it.
- A package in the cache without the signature that `SigLevel` requires gets it from the servers. piko
  refused the package at each run, until it was deleted from the cache.
- When a server does not have the required signature of a package, piko asks the next one.
- A file that is smaller than the package its repository declares, such as the login page of a network,
  makes piko ask the next server. It went into the cache, and the checksum then refused it.
- A disk that is full stops a download at once. piko sent the request to each server, and named all of
  them in the error.
- `piko-gui` gives the cause of an error that stops a transaction or a refresh, such as "No space left
  on device". It gave the file only.
- `piko-gui` counts the verified packages up to their number. It showed one more, as in "3 of 2".
- `piko-gui` no longer says that the system is up to date when the database of a repository cannot be
  opened. It says that it found no update, and names the repository.
- `piko-gui` reads the system again when the user comes back to it and another tool changed it. A
  package that `pacman` had removed was still shown as installed.
- `piko-gui` counts the files of a download without their signatures.
- The progress of a download ends at 100 %. It went past it when a download resumed, or when a server
  sent a package again from its start.
- piko asks a server on this machine (`http://localhost`) directly. It sent the request to the proxy
  that the environment names.
- When piko keeps a database because the servers have an older one, it also names the servers that
  failed.
- `piko key add`, `piko key lsign-key` and `piko key delete` fail when they are given nothing. They did
  nothing, and exited with success.
- `piko merge` fails when it could not read a pair of files. It named the pair, and exited with success.
- `piko check-updates --dbpath` dates the last refresh of the database it reads. It gave the date of the
  log of `pacman.conf`, which is about another database.
- The columns of `piko list --groups` and of `piko history` line up when a name has accented letters.
- The transaction dialog of `piko-gui` still answers after the dialog that says that another
  transaction is in progress. It took no click and no key, and the window behind it was blocked. "Try
  again" shows the transaction: it ran with nothing on the screen.
- `piko-gui` says that a cancelled transaction stopped between two steps, and that a refresh which
  failed changed no package. It said that nothing had changed for the first, and that the packages
  had changed for the second.
- The search of `piko-gui` stays on the chosen repository when the system is read again. The button of
  all the repositories came back on, over the results of one.
- `piko-gui` asks for the keys again after a failure or a dismissed password, the next time their
  screen shows. It never asks for them, and for a password, while another screen shows.
- "Remove the identical files" of `piko-gui` stops at the first password dialog that is dismissed. It
  asked again for each file. A merge that is dismissed keeps the versions chosen, and the list of the
  `.pacnew` files follows a transaction while it shows.
- A package marked to be reinstalled in `piko-gui` stays marked until the transaction is done. The
  mark was lost each time the system was read again. The mark of a group or of a virtual package goes
  once it is installed.
- The history and the keys of `piko-gui` fit in a narrow window: they show the list, then the details
  of the row that is opened. The details and the close button were cut.
- `piko-gui` says so when the service gives up a transaction, because nobody answered in time or
  because it was asked to stop, and offers to try again. The dialog closed with no reason, under a
  question that stayed open.
- `piko-gui` keeps the warnings and the log of a transaction on the screen when the service stops
  before its end.
- A transaction of `piko-gui` that is being cancelled no longer shows its plan, a question or a
  request for an authorization, nor an error when it ends before it starts.
- A refresh in `piko-gui` shows one row for a repository whose name has a dot in it.
- The sidebar of `piko-gui` counts the updates again after a transaction started from any screen.
- `piko-gui` reads the system again when the user comes back to it after an error, such as a mistake
  in `pacman.conf`. It had to be started again.
- `piko-gui` shows the name of a keyring as it is, with a `<` or a `&` in it.
- `piko history`, `piko undo` and `piko-gui` say that the log or the history cannot be read, in the
  language of the user. They said in English that it could not be written.
- `piko undo` and `piko plan --undo` say in the language of the user why there is no undo. They said it
  in English.
- The history of `piko-gui` says that it shows the last 200 transactions when there are more.
- `piko-gui` says that no package matches when a filter leaves an empty list of installed packages,
  of a repository or of a group.
- The details of a package in `piko-gui` stay on their tab, with the filter of the files, when the
  system is read again.
- A screen reader names the line and the version of each choice in a conflict of a `.pacnew`.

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
