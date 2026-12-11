# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added

- piko reads xz-compressed packages and repository databases, as Arch published its packages
  from 2010 to 2020. An xz block that declares a dictionary larger than 128 MiB is refused before
  the dictionary is allocated. bzip2 and the other formats are still refused.
- `piko-gui`, the start of a graphical frontend built with Relm4 over GTK 4 and libadwaita 1.8.
  Its main window has a sidebar with the updates, search, installed packages and groups
  screens, then the repositories, history, `.pacnew` files and keys screens. It shows:
  - the available updates by repository, with what they download and change on the disk, and
    the ones `IgnorePkg` and `IgnoreGroup` hold back;
  - a search of the installed and repository packages, filtered by repository;
  - the installed packages, filtered as explicit, orphans or foreign, with a count for each, a
    badge on an orphan and on a foreign package only, a sort by name, by installed size or by
    install date, and a button that marks every orphan to remove it;
  - each package group of the repositories and its members, as `pacman -Sg` lists them, with
    how many are installed, and buttons that select the members to install or the installed
    members to remove; each group in the details of a package opens its members;
  - each repository and its packages, and the last 200 transactions of the history;
  - the details of a package, with its dependencies and its files, which a field filters by
    path: beside the search results and the installed packages, in a dialog elsewhere. Each dependency and each package that
    requires it opens its own details, and a back button (Alt+Left) returns. An installed
    dependency says why it is installed: the explicitly installed package that requires it,
    what it is optional for, or that nothing requires it.

  It reads everything as an ordinary user, on a worker thread. It changes the system through
  `piko-daemon`, which asks polkit for each request: it installs or removes the packages the
  user marks, updates the system, refreshes the repositories, and installs package files the
  user chooses. A check box on each row of a package list, Space on the selected row, and the
  install and remove buttons of the details mark a package. A bar under the page counts the
  marked packages, lists them, and starts one transaction for all of them (Ctrl+Return). A
  selection holds packages to install or packages to remove, never both: a mark of the other
  kind is refused, with an offer to replace the selection. A transaction shows in a dialog over
  the window. Closing the dialog cancels a transaction that waits for the user, and leaves the
  end of one that ended; while a transaction runs on its own, the dialog stays. The dialog asks the group and provider
  questions, shows the plan to review, then the progress of each stage, the log with the
  scriptlet output, and the end, with the errors, facts and remedies of a refusal. It says when
  another transaction holds the lock, and offers to try again. The window follows the color
  scheme of the desktop, and its text is in English or French, as the environment selects. It needs Rust 1.93
  to build, and GTK 4.20 and libadwaita 1.8 or newer to run. The other crates still build with
  Rust 1.90.
- `piko-daemon` sends what scriptlets and hooks print as they print it: one `ScriptletLine`
  signal per line of a scriptlet, with its package and function, and one `HookLine` per line
  of a hook, with its file name. The `hooks` phase of `Progress` now also names each hook as it
  starts, by its `Description`, with its index. `ScriptletOutput` still follows the commit, so
  a client that shows the lines live reads only whether each scriptlet succeeded.
- `piko_i18n::audit::calls` reads the message calls of a frontend's code, so a frontend checks
  each call against its catalog as the `piko` command does.
- `piko-daemon` describes each plan in a `PlanDetails` signal before `Planned`: each step with
  its change (install, upgrade, downgrade, reinstall, remove), its versions, its download and
  installed sizes, why it is in the plan and the package that cause names, and the change of the
  disk use. `piko_db::solve::describe_steps` builds it from a solved plan. A removal with
  `nodeps` has no details. The plan screen of `piko-gui` shows these values, and writes the
  cause under each row: "required by", "replaces", "conflicts with" and the others.
- `piko-daemon` plans with no password: `Install`, `Remove` and `Upgrade` ask polkit for the
  new action `org.manjaro.Piko1.plan`, which an active session gets with no password, and
  `Commit` asks for the change (`install`, `remove`, `upgrade`, and `overwrite` with patterns).
  A client must expect `NotAuthorized` from `Commit`, and `Dismissed` when the user dismissed
  the authentication dialog: the transaction then stays at its plan, to commit again or cancel,
  for an hour at most from the plan. Every method that asks polkit answers `Dismissed` the same
  way. `InstallFiles` and the `refresh` option still ask for their action
  before the plan, because they write as root before it. `piko-gui` shows the plan, and asks
  for the password when the user applies it.
- `Install`, `InstallFiles` and `Upgrade` take an `overwrite` option, a list of patterns as
  `--overwrite` takes them. A list that is not empty asks polkit for the new action
  `org.manjaro.Piko1.overwrite`, each time. When file conflicts refuse a commit, the service
  sends the paths in a `FileConflicts` signal first, at most 4096 of them, with what is in the
  way of each.
- `piko-daemon` serves `ListPending`, `ReadPending` and `ResolvePending`, for the `.pacnew` and
  `.pacsave` files. `ReadPending` and `ResolvePending` ask polkit for the new action
  `org.manjaro.Piko1.merge`, reading too, because these files can hold what only root may read.
  `ListPending` asks for `org.manjaro.Piko1.list-pending`, which an active session gets with no
  password: the list holds paths, packages and verdicts, and no contents. `ReadPending` sends the bytes of
  the installed file, of the pending file and of a signed three-way base, at most 8 MiB each:
  the client computes the difference. `ResolvePending` removes the pending file, moves it over
  the installed file, or writes merged contents the client sends. A resolution and a
  transaction exclude each other, and a second `ListPending` while one runs gets
  `org.manjaro.Piko1.Error.Busy`. `piko_txn::merge::read_pair` reads a pair for it.
- A `piko_txn::merge::Problem` is a `piko_i18n::Message` too, in English and French.
- The `.pacnew` screen of `piko-gui` lists the `.pacnew` and `.pacsave` files after an
  administrator password, and compares each with the installed file. With the original version
  from the package cache, it merges the changes of each side and asks only about the conflicts;
  without it, it asks about each difference. It keeps your version, takes the new one, or saves
  the merge, and removes the identical files in one click. A file that is not text is kept or
  replaced as a whole.
- `piko_txn::merge::merge_lines` compares a pending pair line by line and merges it against its
  base with the rule of `diff3`; `Merged::resolve` builds the contents from a side chosen for
  each conflict. It uses the `similar` crate, a new dependency, and bounds each comparison in
  time.
- The keys screen of `piko-gui` lists the keys of the keyring: the keys you added, the master
  keys of each distribution keyring, the keyring's own key, and the packager keys, with the
  fingerprint, the validity and the dates of each. It changes nothing: `piko key` does.
- `piko-daemon` serves `ListKeys`, which lists the keys with where the trust of each comes from.
  It asks polkit for the new action `org.manjaro.Piko1.list-keys`, which an active session gets
  with no password: the keys are public, but the listing runs GnuPG as root. `KeyringAdmin::overview` decides the
  origin of each key, and `KeyInfo` now carries its validity, its algorithm, its creation and
  expiry dates, and whether the local key signed it.
- When file conflicts refuse an install or an upgrade, the end page of `piko-gui` lists the
  files, and offers "Overwrite and retry…": after a confirmation, it asks again with one pattern
  per listed file, and releases no other file. `Overwrite::exact_pattern` builds such a pattern.
- When installed packages need a package the user removes, the end page of `piko-gui` offers
  "Plan with them": it plans the removal again with the `cascade` option, as `pacman -Rc`, and
  shows each package it adds, with the package it needs, before anything is removed. The
  service names the option in a new `RetryWith` signal, sent before `Finished` when the same
  request with other options can succeed. `piko_txn::session::Refusal::cascade` decides it.
- The review page of a removal in `piko-gui` has a switch that removes the dependencies nothing
  else needs too, as `pacman -Rs`. It is off by default. Changing it plans the removal again,
  and the plan lists each dependency it adds as "no longer needed".
- `piko_sig_write::DEFAULT_KEYRINGS_DIR` names `/usr/share/pacman/keyrings/`, which
  `piko key populate` reads by default.
- The updates screen of `piko-gui` says when the repositories were last refreshed, and by which
  tool: pacman, pamac or piko. It has a "Refresh the repositories" button when the system is up
  to date, and no refresh button in its header bar: the menu, Ctrl+R and F5 refresh. A banner
  names each repository whose database the last refresh of piko could not check, and each
  database that is more than 40 days old or dated in the future, as `piko check-updates` warns.
- A refresh by `piko refresh`, `piko update` or the service writes
  `synchronizing package lists` to the `LogFile`, as pacman does, once it holds the database
  lock. It also records, in `<dbpath>/piko-sync`, when it checked each repository database and
  what it found: `updated`, `up-to-date`, `kept` or `failed`.
- Closing the window of `piko-gui` while a transaction runs does not cancel it. Once the
  progress of a transaction shows, a dialog asks first, and says that the transaction continues
  in the background. Closing the dialog of the transaction asks the same. A "Continue in the
  background" button next to Cancel hides the window with no question. The window then
  hides, and a desktop notification says how the transaction ended. When no notification
  server runs, a transaction that fails shows the window again. A notification also says
  it when the window is not the active window.
- `piko-gui` has keyboard shortcuts: Ctrl+F opens the search, Ctrl+R or F5 refreshes the
  repositories, Ctrl+O installs package files, Alt+1 to Alt+8 show the screens in the order of
  the sidebar, Ctrl+W closes the window and Ctrl+Q stops the application. While a dialog shows,
  Ctrl+W and Ctrl+Q close the dialog first. On the search screen,
  a key typed anywhere goes to the search field. Enter in a search or filter field moves to the
  list below it. Each button that shows only an icon has a name a screen reader says, and the
  icons beside a text are hidden from it.
- The history screen of `piko-gui` groups the transactions by day, with the time, what each
  one did and how it ended when it did not complete. It filters them by kind (installs,
  updates, removals or incidents) and by the name of a package they changed. The
  selected transaction shows beside the list: its changes with their versions, the command
  typed in a terminal, its hooks, the files it left, and why it did not complete. Each
  transaction says where it came from: piko from the application, piko in a terminal, or
  pacman.
- The `.pacnew` screen of `piko-gui` says what a pending file is, and lists what can be done
  with one above its differences: merge, keep your version, or take the new one, each with
  what it does to the files, and the recommended one marked. A bar under the comparison
  applies the choice. No side of a conflict is chosen for you, and the merged file can be
  read before it is written.
- The details of an installed package in `piko-gui` have a "Reinstall" button, when a
  repository has the installed version. It marks the package in the selection, as the other
  buttons of the details do.
- The end page of a transaction in `piko-gui` lists the `.pacnew` and `.pacsave` files the
  transaction left, each with a button that opens it on the `.pacnew` screen. The service
  names them in a new signal, `PendingLeft`, sent before `Finished`.
- The main menu of `piko-gui` has "Keyboard shortcuts" (Ctrl+?), which lists each shortcut of
  the window, and "About piko", with the author, the version, the license and the address of
  the project. "Refresh the repositories" in that menu downloads every database, as
  `pacman -Syy` does; Ctrl+R, F5 and the button of the updates screen download only those the
  mirror changed.
- A transaction that updates the running kernel, CPU microcode, `glibc` or `systemd` advises a
  restart: `piko install` and `piko update` print a line after the transaction, and the end page
  of `piko-gui` shows it. The running system keeps the old version of these packages until it
  restarts. A fresh install advises nothing. `piko_txn::Report::restart_advised` names the
  packages, and the service sends them in a new signal, `RestartAdvised`, before `Finished`.
- The sidebar of `piko-gui` counts the `.pacnew` and `.pacsave` files on the row of their
  screen, as it counts the updates. The count is asked for at start and after each
  transaction, only when the service lists the files with no password.
- `piko-gui` has a desktop file, `org.manjaro.Piko.desktop`, and an icon. `just gui-install`
  installs the program, the desktop file and the icon; `just destdir=<dir> gui-install` puts
  them in a package's staging directory.

### Changed

- `piko_db::compression::Format` has a new variant, `Xz`, and `piko_db::compression::Unsupported`
  no longer has one. A frontend that matches `Format` must add an arm for `Xz`.

- `piko info` prints `Repository` right after `Version`. An installed package now prints it
  too: it names the first configured repository that holds a package of that name. A package
  that no repository holds prints no `Repository` line.
- A repository database with no `.sig` is decided by its `SigLevel` before the keyring is
  opened: `DatabaseOptional` accepts it and `DatabaseRequired` refuses it, with no GnuPG
  program started. Each command that opens a repository is about 15 ms faster.
- piko reads a file of the local database with one `openat2`, and so needs Linux 5.6 or later.
  On an older kernel, each read of the local database fails.
- A search orders its results more closely. An exact group match now ranks above a
  description match. Within a name prefix or substring, a term that starts a word of the name
  ranks first, then the shorter name; within a description, a whole word ranks first.
  `piko search` and `piko-gui` then order every database in one list: an installed package
  first at equal relevance, then by name across the repositories. `piko search --repos` no
  longer lists one repository after another. `LocalDatabase::search` and
  `RepoDatabase::search` return a `piko_db::search::Relevance` in place of a `MatchKind`; its
  field `kind` holds the tier, and `piko_db::search::compare` orders hits of several
  databases.
- A package that an installed package names in `%OPTDEPENDS%` is no longer an orphan.
  `piko list --orphans`, `piko_db::solve::orphans` and the orphan filter of `piko-gui` now
  match `pacman -Qdt` rather than `pacman -Qdtt`. `piko why` says what such a package is
  optional for, through a new variant `piko_db::solve::WhyResult::Optional`: a frontend that
  matches `WhyResult` must add an arm for it. `piko plan -R -s` still sweeps an optional
  dependency, as `pacman -Rs` does.
- "Optional For" reads `%OPTDEPENDS%` without a full parse of each installed `desc`. A package
  whose other fields are invalid now counts there, as it already counted in "Required By".

## [1.0.0] - 2026-12-02

### Added

- `piko-daemon`, the D-Bus service for a frontend that runs as an ordinary user. It owns
  `org.manjaro.Piko1` on the system bus, and serves `org.manjaro.Piko1.Manager`. `Install`
  and `Remove` check their arguments, ask polkit, and answer with a transaction object that
  serves `org.manjaro.Piko1.Transaction`: `Start`, `Answer`, `Commit` and `Cancel`, and the
  signals `Question`, `Notice`, `Planned`, `Progress`, `ScriptletOutput` and `Finished`. Only
  the caller that created a transaction may call it, and its signals go to that caller alone.
  One transaction runs at a time; a second request gets `org.manjaro.Piko1.Error.Busy`. A
  caller that leaves the bus cancels its transaction. The service exits after a minute with no
  transaction. The bus policy, the activation file, the systemd unit and the polkit actions come
  with it.
- `piko-daemon` serves `Upgrade` (`-Su`), `Refresh` (`-Sy`) and `InstallFiles` (`-U`). A
  package file is passed as a descriptor the caller opened, at most 16 per call and 16 GiB
  each, and the service copies it into `/var/cache/piko-daemon` before it reads it. The copy
  holds the length the file had when the call was checked, and is refused when its filesystem
  cannot hold it. The file carries
  no `.sig`, so `LocalFileSigLevel` must accept an unsigned package. A refresh sends
  `DatabaseRefreshed` for each database, and ends `incomplete` when one failed.
- Each method of `piko-daemon` takes boolean options: `needed`, `as-deps`, `as-explicit` and
  `refresh` for an install; `recursive`, `cascade`, `nodeps` and `no-save` for a removal;
  `refresh` and `downgrade` for an upgrade; `force` and `files` for a refresh. An unknown key,
  or a value that is not a boolean, is refused before polkit is asked. `refresh` asks polkit
  for the refresh action too.
- `piko_txn::session::refresh` downloads the repository databases, as `piko refresh` and
  `piko update -y` do, with the lock, the targets and the keyring decided in the library.
  `piko refresh` runs through it, and prints the same lines as before.
- A terminate request to `piko-daemon`, from `systemctl stop` or at shutdown, cancels the
  transaction that runs, which stops between two steps; the service exits once it has ended.
  The unit sends the request to the service alone (`KillMode=mixed`), gives a step up to 15
  minutes, and sets `UMask=0022`.
- Every sentence the service sends is a `piko_i18n::Message`, which the frontend renders in the
  language of its user. `piko_dbus::encode_message` and `piko_dbus::decode_message` carry one
  over D-Bus.
- The planning failures of `piko_db::solve` have a `Display` and a `Localize`: a target or a
  pattern that resolves to nothing, a package that is not installed.
  `piko_txn::session::PrepareFailure::refusal` and `RemovalRefusal::refusal` give a
  `Refusal`: the error, the facts of an unsatisfiable request, and the changes that would leave
  it solvable, each as a message.
- `piko_sig::database_check` is the signature check of a repository database at open, and
  `piko_sig::DatabaseRefusal` its refusal. `piko_txn::session::open_repositories` opens every
  configured repository with it, as `piko` does. A frontend opens the same verified databases
  without the CLI.
- `piko-dbus` holds the interface: the names, the polkit action IDs, the errors, the string
  values the signals carry, and the client proxies `ManagerProxy` and `TransactionProxy`. A
  frontend depends on it and on `piko-i18n` alone.

- A package download that stops resumes. The bytes go into `<package>.part` in the cache
  directory, the name pacman uses. The next server, or the next run, asks only for the bytes
  the file does not hold yet. A `.part` left by pacman is resumed too, and pacman resumes one
  piko left. A database is still downloaded whole.
- The download size of a plan, and the `CheckSpace` check, count only the bytes a `.part` does
  not hold yet.
- `piko_txn::session::execute` runs a planned transaction for a frontend. It takes the
  database lock, verifies, writes the journal and commits, and releases the lock on every path.
  It reads the cancel flag once more before the journal is written. A stop comes back as
  `Stopped`, with `Left`: refused, nothing changed, cancelled between two steps, or stopped part
  way. An `Observer` gets the progress events and the warnings of verification. `piko install`
  and `piko remove` run through it, and print the same lines as before.
- `piko_txn::session::Settings::from_config` reads what `pacman.conf` decides about a
  transaction: the cache and hook directories, `LogFile`, the keyring and the `SigLevel`
  directives, `NoExtract` and `NoUpgrade`, `HoldPkg`, `IgnorePkg` and `IgnoreGroup`, and the
  download settings. `Overrides` applies pacman's `--cachedir`, `--hookdir`, `--logfile` and
  `--root` rules. `piko install`, `piko update` and `piko remove` read their configuration
  through it.
- `piko_txn::session::prepare_install` and `piko_txn::session::prepare_removal` plan a
  transaction for a frontend to show and confirm. An install returns its universe and plan, and
  `PreparedInstall::transaction` builds the transaction after the confirmation. A removal
  returns its pattern expansions, and either the transaction with the packages `HoldPkg` covers,
  or why it is refused. `piko_txn::session::held` is pacman's `HoldPkg` rule. `piko install`,
  `piko update` and `piko remove` plan through them.
- When a solved removal cannot become a transaction, piko now reports it before the `HoldPkg`
  question, not after.
- `piko plan` plans through `prepare_install` and `prepare_removal`, and reads its configuration
  through `Settings::from_config`, as `piko install` and `piko remove` do. `piko plan -R` solves
  over the installed packages alone, as `piko remove` does. `InstallRequest` and
  `RemovalRequest` take `explain`, and `PreparedInstall::check` runs the refusals a preview
  shares with an install.

## [1.0.0-rc.2] - 2026-11-24

### Added

- piko speaks French when the locale selects French (`LANG=fr_FR.UTF-8`, for example). The
  selection follows gettext: `LC_ALL`, then `LC_MESSAGES`, then `LANG`, and `LANGUAGE` unless the
  locale is `C`. `LC_ALL=C` keeps every message in English. The diagnostics, the questions, the
  progress rows, the step lists, the summaries and the `piko info` grid are translated. A
  question accepts `o` and `oui` in French, and `y` and `yes` in every language.
- The errors of every piko library are translated too: a file that cannot be read, a size limit,
  a refused file, an invalid `pacman.conf` line, a file conflict, a package that does not fit on
  the disk, a download every server refused, a locked database, a refused signature, a key that
  is not in the keyring. So are the type of a tar member, the name of a package bound, the GnuPG
  operation that failed and why a signature was refused. A reason written as free text stays in
  English: what a hook, a server, GnuPG or the system said.
- A size is written with the decimal mark and the unit names of the language, in the progress
  bars too: `5.04 MiB` in English, `5,04 Mio` in French.
- The `--help` text is translated too, with the words clap writes: the headings, the `--help`
  and `--version` flags, the `help` subcommand, a default value and an alias. So is an error in
  the command line itself: an unknown option, a missing value, two options that conflict.
- These stay in English: `piko conf`, the names and versions of a `--names` or `--quiet`
  listing, dates, the lines written to `pacman.log`, a tip clap writes itself, and the errors of
  the libraries piko depends on, `std::io::Error` among them.
- The new `piko-i18n` crate. A library type returns a `Message`, an identifier and its values,
  and a frontend renders it in the language of its user with a `Catalog`. `Fact`, `Shape` and
  `Remedy` of `piko_db::solve`, `piko_db::Error`, `piko_db::local::SchemaVersionError`,
  `piko_db::repo::RepoNameError`, `piko_db_write::Error`, `piko_db_write::RecordError`,
  `piko_txn::Error`, `piko_net::Error`, `piko_sig::Error`, `piko_sig::Rejection` and
  `piko_sig_write::Error` implement `Localize`. `Arg::list` joins messages into a list, with a
  separator each language writes. An `Arg::Message` nests a message in another, rendered in the
  same language. An `Arg::Size` is a number of bytes, and `Catalog::size` renders one alone.

### Changed

- A reason a library error held as English text is now a type a frontend can match and
  translate: `piko_txn::MemberType`, `Obstacle`, `PackageLimit`, `SignatureRefusal` and
  `Discarded`; `piko_net::IoAction` and `Uncheckable`; `piko_sig::Operation` and
  `piko_sig_write::Operation`; `piko_db_write::Unrepresentable`. `piko_txn::Error`'s and
  `piko_net::Error`'s signature errors hold the `piko_sig::Rejection` or `piko_sig::Error` itself,
  and a checksum mismatch holds both digests. Each still prints the same English text.
- A file conflict counts its files, and a failed download its servers, with the singular or
  plural form (`1 file`, `2 servers`). A member a directory stands in the way of says
  `a directory is in the way`, not `DirectoryInTheWay`.
- A count is written with the singular or plural form it needs: `1 further problem not shown`,
  `1 transaction`, `2 groups`, `1 update available`, not `problem(s)`, `transaction(s)` or
  `group(s)`.

### Security

- piko builds with `zstd` 0.13.5, `zstd-safe` 7.4.1, `url` 2.5.9 and `rustix` 1.1.6. These
  versions fix RUSTSEC-2026-0391, RUSTSEC-2026-0398, RUSTSEC-2026-0403, RUSTSEC-2026-0592 and
  RUSTSEC-2026-0486.

## [1.0.0-rc.1] - 2026-11-14

### Changed

- `--max-age` defaults to 40 days, up from 14. A database older than that is reported as
  stale. `--max-age 0` still turns the check off.
- `piko-sig` and `piko-sig-write` export their items from the crate root only. Their modules
  are private, so each item has one path.
- No `gpgme` type is part of the stable interface of either crate. `piko_sig::open_context` is
  hidden from the documentation, and `piko-sig-write` has no `From` impl for a `gpgme` type.
- The result types of both crates are `#[non_exhaustive]`, so a later release can add a
  variant or a field without a breaking change. `Verdict`, `Policy` and `OwnerTrust` stay
  exhaustive on purpose: each is an input or a decision that every caller must handle in
  full.
- `piko_sig::newest_creation` and `piko_sig_write::VERIFY_POLICY` are no longer public.
- `piko-db-write` and `piko-net` export their items from the crate root only, as the two
  signature crates do. `piko_net::without_credentials` and `piko_net::Limits` are now exported
  there, and the `fuzzing` module is `piko_net::fuzzing`.
- `piko-net`'s `Outcome`, `Refreshed` and `PackageFetch` are `#[non_exhaustive]`.
  `PackageFetch::new`, with `with_cache_servers` and `with_size`, builds a download request.
  `RepoRefresh` stays exhaustive with public fields, because each of its fields is required.
  `RepoRefresh::new` builds it too. `FreshnessPolicy` has `with_accept_older` and
  `with_max_age`. `RecordKind` of `piko-db-write` stays exhaustive, because it is a closed
  set.
- `piko-db` gives each public item one path. Shared items are exported from the crate root
  (`EntryName`, `Error`, `Lazy`, `Limits`, `DescFieldError`, the `printable` functions). The
  items of a domain are exported from its module only: `local::LocalDatabase`,
  `resolve::SyncRepos`, `search::MatchKind`, `updates::Updates`, `glob::Glob`.
  `local::schema_version::check` is now `local::check_schema_version`.
- `piko-db` no longer exports the internals of its CDCL solver (`Problem`, `Clause`, `Lit`,
  `Solver`, `Solution`), nor the helpers no other crate uses.
- `piko-db`'s results, reports and failures are `#[non_exhaustive]`, and so are
  `config::Options`, `config::RepositoryConfig` (built with `RepositoryConfig::new`) and
  `solve::GroupTarget`. The crate documentation states the rules under "Stability". The same
  rules keep `piko_net::Limits`, `FreshnessPolicy` and `DatabaseKind` exhaustive.
- `piko-txn` gives each public item one path. The commit engine's items are exported from
  the crate root (`Transaction`, `TransactionPlan`, `Report`, `PackageSource`), and the
  submodules of `conflict`, `extract`, `hook`, `merge` and `space` are private. Its results,
  reports and failures are `#[non_exhaustive]`, and the helpers no other crate uses are no
  longer public. The removal decision (`decide_removal`, `pacsave_rotation`) is one of them.
- `piko_db_write::STAGING_DIR` and `piko_net`'s `HELPER_ARG` are no longer public.
  `piko_net::confine_self` and `piko_net::FALLBACK_USER` stay public for the tests, but are
  hidden from the documentation.

### Fixed

- `--root` with no `--dbpath` and no `DBPath` directive now uses the database inside that root
  (`<root>/var/lib/pacman`), as pacman does. Before, `install`, `update`, `remove` and `merge`
  used the database of the running system. The transaction log follows the same rule
  (`<root>/var/log/pacman.log`) when no `--logfile` and no `LogFile` directive is set. Pass
  `--dbpath` to keep the earlier behavior.
- A group name that a glob target matched, the group that an `IgnoreGroup` entry matched, and
  each package name and version in `piko history` are escaped before they are printed. A
  mirror or a package chooses that text, and it could hold a terminal escape sequence.
- The command line that `LogFile` and the transaction history record no longer holds the user
  name and password of a package URL.
- `piko remove` stops between two packages on Ctrl+C, a hangup or a terminate request, as
  `piko install` does. Before, a signal ended it in the middle of a package and left `db.lck`.
- `piko merge` accepts a path as `piko merge --output` prints it when `--root` is not `/`. A
  path that names no pending file is now an error, and the command exits with a failure.
- `piko info` and `piko files` show an installed package when pacman.conf cannot be read.
  Before, they failed, although they opened no repository.
- `piko refresh` writes no line to `LogFile` when it cannot read pacman.conf.
- `piko install <url>` prints its `Fetching` line before the download, not after it.
- The commands that `piko report` prints repeat `--config` when the report was run with one.
- A transaction that must remove an installed package to resolve a conflict removes only the
  packages that cannot stay. Before, it removed every installed package that took part in the
  conflict: both packages when the removal of one was enough, and a package whose dependency
  was upgraded and not removed.
- `piko remove --nodeps` removes a package once when two targets name it, as `pacman -Rdd`
  does. Before, a name given twice, or two patterns that select the same package, stopped the
  transaction after the first removal and left a journal that refused every later
  transaction.
- The planner lists the providers of a name in a time that grows with their number, not with
  its square. Before, a repository database in which very many packages provide one name
  made `piko plan`, `piko install` and `piko update` run for hours.
- The planner finds what a `%CONFLICTS%` entry names through its name index. Before, it
  tested each entry against every package it could select, so the time to plan a transaction
  grew with the square of the number of packages that declare a conflict.
- A repository database that holds a tar extension header (a GNU long name or a PAX record
  list) larger than 64 KiB is refused. Before, such a header was read whole into memory
  whatever the limit on one member said, and a refused member was reported with its whole
  path. `Limits::repo_extension_bytes` sets the bound, and a refused member is now reported by
  the first 256 characters of its path.
- `piko_db_write::LocalDbWriter::write_raw` and `EntryWrite::raw` refuse a member name that
  is not one plain file name, with `Error::InvalidMemberName`. Before, a name with a `/` or a
  `..` wrote the file outside the entry. piko itself gives these two only fixed names.
- A package whose entry would hold a NUL byte in a `desc` or `files` value is refused before
  anything is written. Before, piko wrote the value. pacman reads a line up to its first NUL,
  so a group named `%REASON%`, a NUL and any text read back there as a section header.
- A package member that a PAX `size` record sizes is measured by that record. Before, the
  disk-space check counted the size field of the header, and such a member cut short by the
  end of the file was read as complete.
- A package that ships a directory where a file is, and that conflict detection lets through,
  now replaces the file with the directory. Before, the file stayed and the installed entry
  listed it as a directory.
- A package whose archive holds a hard link to a file it does not ship is refused before
  anything is written. A hard link whose target `NoExtract` skipped is skipped too, and the
  commit no longer stops there.
- A hook file that cannot be read or parsed refuses the transaction before it starts, as
  pacman does. Correct the file or remove it. Such a file also keeps its name, so the hook of
  the same name in a lower priority directory does not run in its place.
- A package whose archive holds a member path that is not UTF-8 is refused before anything
  is written. Before, such a member replaced a file of the same name with no conflict
  report, and the removal of the package left that file on disk.
- A removal, or an upgrade, keeps an empty directory that a package installed in the same
  transaction ships. Before, the directory was removed although the new package listed it.
- A download that takes longer than 60 seconds no longer fails. Before, one timeout covered the
  whole transfer, so a large package on a slow link failed on every server. Now a name lookup and
  a connection get 10 seconds each, the response must begin within `Limits::timeout`, and a
  transfer is given up only after `Limits::stall_timeout` (10 seconds) with no bytes.
  `piko_net::Limits` has the new field `stall_timeout`; a struct literal without
  `..Limits::default()` must set it.
- `DisableDownloadTimeout` is applied: a transfer that receives nothing is no longer given up
  after 10 seconds. Before, the option was read and had no effect. `piko_net::DownloadSettings`
  holds the sandbox and the limits of a download, and `DownloadingSource::new`,
  `TransactionPlan::source` and `file_target::fetch_url` take it in place of a `Sandbox`.
- A parallel download asks every `CacheServer` before any `Server`. Before, with
  `ParallelDownloads` above 2, some transfers started on a `Server` and never asked the cache.
- The download helper can no longer connect to a UNIX socket that a path names, such as a
  session bus or a key agent, on a kernel with Landlock ABI 9. The resolver's sockets under
  `/run/systemd/resolve` stay reachable. `piko_net::confine_self` now returns
  `piko_net::Confined`, which holds the Landlock ABI the kernel enforces.
- A `Server` password that holds a quote or a bracket no longer appears in an error message.
- A server that answers `304 Not Modified` to a request with no `If-Modified-Since` is treated
  as failed, and the next server is asked. Before, a refresh with no installed database reported
  "up to date" and installed nothing.
- `piko_sig::Policy::for_package` and `Policy::for_database` hold a `SigLevel` that still
  carries `USE_DEFAULT` to a required signature from a fully trusted key. Before, such a level
  gave a policy that checked nothing. A frontend that passed a raw field of the configuration
  (`Options::remote_file_sig_level`, `RepositoryConfig::sig_level`) installed an unsigned
  package. piko itself reads the resolved levels, so no `piko` command changes.
- Every `piko key` subcommand refuses a keyring that another user could change: the directory,
  a directory on the way to it, or an entry directly in it. Before, only a signature check
  refused it. GnuPG starts the agent that the keyring's `gpg.conf` names, so `piko key init`
  run by root over such a keyring ran a program another user chose. Repair the keyring with
  `chown` and `chmod` first. `piko_sig_write::KeyringAdmin::init` and `KeyringAdmin::open`
  return `Error::KeyringUnusable`.
- `piko key init` keeps an option apart from a `gpg.conf` or `gpg-agent.conf` whose last line
  has no newline. Before, it joined the two (`trust-model pgpno-greeting`), and every later
  GnuPG call over that keyring failed.
- A package file named by path or by URL is held to the global `SigLevel` when `pacman.conf`
  sets no `LocalFileSigLevel` or no `RemoteFileSigLevel`, as pacman holds it. Before, piko
  checked no signature on such a file. The `pacman.conf` Arch ships sets no
  `RemoteFileSigLevel`, so `piko install <url>` installed an unsigned package. A frontend
  reads `Options::effective_local_file_sig_level` and
  `Options::effective_remote_file_sig_level`, never the two fields.
- A repository entry that provides an unversioned soname with a run of twenty digits or more
  (`libx.so=lib99999999999999999999.so-64`) is refused when the database is opened. Before, a
  dependency check that compared it with another soname of the same name stopped piko with a
  panic, so one such entry on a mirror stopped every plan that reached it.
- A version that holds a control character is refused where piko reads it: an entry name, a
  `%VERSION%`, a relation, a `.PKGINFO`. Before, a mirror could put an escape sequence in the
  version of a repository entry, and `piko search`, `piko list`, `piko info` and `piko plan`
  printed it to the terminal as it was. Such an entry is now reported and not listed.
- `piko report` tells the user to remove `db.lck` first when a killed run left it, and only if
  no piko or pacman is running. Before, the first recovery command failed on the lock.
- A download works when piko runs in a PID namespace that kept the host's `/proc`, as
  `pikostrap` starts it (`unshare --fork --pid`). Before, every download failed with "the
  download helper inherited open descriptors", which named the helper's own listing of
  `/proc/self/fd`.

## [0.9.0] - 2026-10-10

### Added

- Local database reader: directory-name-based scanning, lazy `desc`/`files`/`mtree`.
- Repository database reader: `desc` parsing, archive handling.
- Multi-repository dependency resolution (literal name, `%PROVIDES%`, soname matching).
- `pacman.conf`-style configuration parsing, printed by `piko conf`.
- Transaction planner with a CDCL solver: install, remove (`-R`/`-Rs`/`-Rc`/`-Rcs`),
  sysupgrade (`-u`), `HoldPkg`, `piko why`.
- Local database writer, matching pacman's `db.lck` locking semantics.
- Commit engine: install, upgrade, removal, file-conflict detection, scriptlets and hooks.
- OpenPGP signature verification (GPGME-backed) for packages and repository databases.
- Installing a package file named by a path or a URL, pacman's `-U`, spelled as an ordinary
  `piko install` target.
- Keyring administration through `piko key`, pacman-key's counterpart.
- Repository database refresh and package download, with signature verification before a
  download replaces anything on disk. Downloads run in parallel, and `SIGINT` cancels them.
  A refresh holds `db.lck`, as `pacman -Sy` does.
- `piko refresh --files`: each selected repository's `<repo>.files` archive is fetched beside
  its `<repo>.db`, in the same pass. pacman splits this across `-Sy` and `-Fy`, which is what
  lets the two describe different builds. `piko files --repo <NAME>` reads the result.
- Transaction history, written to `pacman.log` and to `<dbpath>/piko-history`, and merged
  by `piko history`.
- Package groups as targets: `piko install <group>` installs the group's members, and
  `piko remove <group>` removes every installed member. pacman's `-S <group>` and
  `-R <group>`.
- Group listings: `piko list -g` lists the groups installed packages belong to. `--repos`, or
  `--repo <NAME>`, lists the repositories' groups instead, and `--with-members` lists each
  group with its members. pacman's `-Qg`, `-Sg` and `-Sgg`.
- Glob targets: a `piko install`, `piko remove` or `piko plan` target carrying `*`, `?` or `[`
  is a pattern, expanded against package names and `%GROUPS%` group names. Each pattern's
  expansion is printed before the plan it produced. pacman has no equivalent — its `-S` and
  `-R` targets are literal.
- Glob search terms: a `piko search` term carrying `*`, `?` or `[` is matched against the whole
  package name, `%PROVIDES%` name or `%GROUPS%` entry. pacman matches a `-Ss` term with an
  unanchored POSIX extended regular expression instead.
- `CheckSpace`: a transaction is weighed against free disk space before anything is written.
  Every filesystem it writes to must hold its peak occupancy — not its net growth, which an
  upgrade can answer with zero while still needing a gigabyte half-way through — and a
  filesystem it merely touches must not be mounted read only. Downloads are weighed separately,
  against the cache directory, before the first byte is fetched. Off unless `pacman.conf` sets
  the directive, and there is no flag for it, exactly as in pacman.
- Group member selection: `piko install <group>` and `piko update <group>` list the group's
  members numbered and ask which ones to install, reading pacman's own selection grammar
  (numbers, `N-M` ranges, `^` to exclude, empty line for all). `--noconfirm` takes every
  member, and `piko plan` states on stderr that it did the same. pacman's `-S <group>`
  question.
- `piko report` prints the commands that finish an interrupted transaction: remove the journal,
  reinstall the package whose install was cut with `--overwrite '*'`, then remove and install
  what is left, with each package's install reason. The journal now records install reasons.
- A transaction journal that exists but cannot be read (no header, an unknown format version, or
  not text) refuses every transaction, as a readable one does. `piko report` and `piko history`
  report it as there and unreadable, not as absent.
