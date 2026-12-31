# The --help text, one message per doc comment of src/cli.rs. See src/help.rs.
#
# A test compares each message with its doc comment. After a change to a doc comment, the test
# prints the new entry.

help-about =
    A simple, secure ALPM package manager
help-arg-dbpath =
    Path to the ALPM database directory. Defaults to `DBPath` from the parsed pacman.conf (see `--config`); falls back to `/var/lib/pacman` with a warning if that cannot be read. Resolved through `realpath`, as pacman resolves it, so it must exist
help-arg-dbpath-long =
    Path to the ALPM database directory. Defaults to `DBPath` from the parsed pacman.conf (see `--config`); falls back to `/var/lib/pacman` with a warning if that cannot be read. Resolved through `realpath`, as pacman resolves it, so it must exist.

    With `--root` and no `DBPath` directive, the default is inside that root instead: `<root>/var/lib/pacman`. The same holds for `--logfile` and `LogFile`.
help-arg-config =
    Path to the pacman.conf-style configuration file. Every subcommand reads its defaults from it: `DBPath`, `RootDir`, `CacheDir`, `LogFile`, the repositories and their `SigLevel`. `conf` prints it
help-arg-cache_dir =
    Directory to read and download package files from. Repeatable, in decreasing priority
help-arg-cache_dir-long =
    Directory to read and download package files from. Repeatable, in decreasing priority.

    Each directory given here comes before the `CacheDir` list from the parsed pacman.conf, rather than replacing it. pacman's flag of the same name behaves the same way. A package downloads into the first directory, and every directory is searched for a package already there. With no `--cachedir` and no readable config, this is `/var/cache/pacman/pkg`. Resolved through `realpath`, as pacman resolves it, so it must exist.
help-arg-log_file =
    Path to the transaction log. Defaults to `LogFile` from the parsed pacman.conf (see `--config`); falls back to `/var/log/pacman.log` with a warning if that cannot be read
help-arg-log_file-long =
    Path to the transaction log. Defaults to `LogFile` from the parsed pacman.conf (see `--config`); falls back to `/var/log/pacman.log` with a warning if that cannot be read.

    This is the log pacman writes too. piko appends to the same file, in the same format, under its own `[PIKO]` caller name. `history` reads it back.
help-list-about =
    List installed packages, packages in a repository, or the repositories themselves
help-list-long-about =
    List installed packages, packages in a repository, or the repositories themselves.

    With neither `--repos` nor `--repo`, lists every installed package, same as `--installed`. This shows directory names only; no package metadata is opened. `--repo <NAME>` lists that repository's packages instead. `--repos` lists the repositories configured in pacman.conf instead, one per line, in file order. No database is opened for that case. Ends with a one-line summary, unless `--quiet` is given.

    `-e/--explicit`, `-o/--orphans` and `-m/--foreign` each replace the plain installed listing with a different filter: `pacman -Qe`/`-Qdt`/`-Qm` respectively. Each is rejected together with `--repos`, `--repo`, and with the others.

    `-g/--groups` lists groups rather than packages. It is the one filter that can read either the installed packages or the repositories. It lists installed packages by default (`pacman -Qg`). With `--repos` it reads every configured repository, and with `--repo <NAME>` just that one (`pacman -Sg`).
help-list-arg-installed =
    List installed packages. This is the default when neither `--repos` nor `--repo` is given
help-list-arg-repos =
    List the repositories configured in pacman.conf instead of installed packages, one per line — no database is opened
help-list-arg-repo =
    List packages in this repository, e.g. `core`
help-list-arg-explicit =
    List only explicitly-installed packages — never pulled in as another package's dependency, `pacman -Qe`
help-list-arg-orphans =
    List installed packages that were pulled in only as a dependency and that no installed package still requires, through `%DEPENDS%` or `%OPTDEPENDS%`. This matches `piko why`. Equivalent to `pacman -Qdt`
help-list-arg-foreign =
    List installed packages whose name is not found in any configured repository, `pacman -Qm`
help-list-arg-groups =
    List the members of the given groups. With no name given, lists every group name instead. `--repos`/`--repo <NAME>` read the repositories rather than the installed set, `pacman -Sg` rather than `pacman -Qg`
help-list-arg-groups-long =
    List the members of the given groups. With no name given, lists every group name instead. `--repos`/`--repo <NAME>` read the repositories rather than the installed set, `pacman -Sg` rather than `pacman -Qg`.

    Group names must follow `-g` directly, since it takes any number of them: `list -g alpm --repos`, never `list -g --repos alpm`.
help-list-arg-with_members =
    With `--groups` and no group named, list every group *and* its members, rather than the group names alone. `pacman -Qg`, and `pacman -Sgg`
help-list-arg-quiet =
    Print only names, one per line — no color, no checkmark, no summary
help-files-about =
    List the files one or more packages own
help-files-long-about =
    List the files one or more packages own.

    Prints `"{"{"}package{"}"} /{"{"}path{"}"}"` for every file each named package owns, one per line. `--quiet` drops the package-name prefix and prints just `"/{"{"}path{"}"}"`. That differs from `list`'s quiet convention, which prints bare names. Here the path is what matters, so `--quiet` removes the package name. A name that cannot be found, or whose file list cannot be read, is reported to stderr. The rest are still processed. The exit code is a failure only once something was missing or unreadable.

    With neither `--installed` nor `--repo`, each name is looked up among installed packages first. It is then looked up in the configured repositories, in file (priority) order. `--installed` restricts the lookup to installed packages only. `--repo <NAME>` looks the named packages up in that one repository's `.files` archive instead. That archive is walked once for all of them, rather than once per package.
help-files-arg-packages =
    The package(s) whose files to list
help-files-arg-installed =
    Look these packages up among installed packages only
help-files-arg-repo =
    Look these packages up in this repository only, e.g. `core`
help-files-arg-quiet =
    Print only the file paths, one per line, dropping the owning package's name
help-owns-about =
    Name the installed package that owns a file
help-owns-long-about =
    Name the installed package that owns a file.

    Prints `"{"{"}path{"}"} is owned by {"{"}package{"}"} {"{"}version{"}"}"` for each path given. `--quiet` prints the package name alone. This is the inverse of `files`, and it reads the same `files` data, from the other direction. It reads every installed package's file list once, however many paths are named.

    A relative path resolves against the working directory. A target that holds no `/` and does not exist as given is looked up in `$PATH`, so `owns vim` names the package shipping the `vim` found in `$PATH`. Existence is the whole test there: an entry earlier in `$PATH` wins even where a shell would pass it over.

    This resolves every component but the last through its symlinks. It never resolves the last one. So `owns /usr/bin/vi` names the package shipping that symlink, not the package shipping what it points at. Both are entries in a package's file list.

    The installation root comes from `RootDir` in pacman.conf, as `check`'s does. A path outside it belongs to another root's database, so the answer names no owner.

    A directory names every package that owns it, since packages sharing a directory is ordinary. A file names the first owner only. A path nothing owns is reported to stderr and the remaining paths are still processed. The exit code is a failure only once something was unowned.

    A package whose file list cannot be read is named in a warning when it could own one of the paths.
help-owns-arg-paths =
    The file path(s) whose owning package to name
help-owns-arg-quiet =
    Print only the owning package's name, dropping the path and the version
help-info-about =
    Show one or more packages' metadata, from the installed database or from a repository database
help-info-long-about =
    Show one or more packages' metadata, from the installed database or from a repository database.

    With neither `--installed` nor `--repo`, each package is looked up among installed packages first. It is then looked up in the configured repositories, in file (priority) order, stopping as soon as one has it. This is the same "first configured match wins" rule `resolve` applies to a literal name. `--installed` restricts the lookup to installed packages only. `--repo <NAME>` looks every package up in that one repository only.

    `Repository` follows `Version`. For an installed package, it names the first configured repository that holds a package of that name. A package that no repository holds prints no `Repository` line.

    The two forms print different field sets, as `pacman -Qi` and `-Si` do. A repository package adds `Download Size`, and its `Validated By` names the checksum and the signature its repository publishes. An installed package adds `Required By`, `Optional For`, `Install Date`, `Install Reason` and `Install Script`, and its `Validated By` names how it was checked when it was installed.

    More than one package prints each entry in turn, separated by a blank line. A name that cannot be found, or whose `desc` cannot be read, is reported to stderr. The rest are still processed. The exit code is a failure only once something was missing or unreadable.

    An installed package whose `desc` cannot be read is left out of `Required By` and `Optional For`, and named in a warning.
help-info-arg-packages =
    The package name(s)
help-info-arg-installed =
    Look these packages up among installed packages only
help-info-arg-repo =
    Look these packages up in this repository only, e.g. `core`
help-check-about =
    Check that entries agree with their `desc` files, and that installed files match their `ALPM-MTREE` data
help-check-long-about =
    Check that entries agree with their `desc` files, and that installed files match their `ALPM-MTREE` data.

    For every file a package owns, this compares seven things against the package's recorded `mtree` data. Those are existence, type, ownership, mode, modification time, size, and SHA-256 digest. For a symlink it compares the symlink target instead of the digest. A package with no `mtree` file is reported and skipped, not treated as a failure. A `%BACKUP%` file's own modification time, size, or digest may differ, because an edited config file is expected to differ. Every other mismatch still fails, backup file or not. A missing file matching `NoExtract` is not reported at all.

    With `--database`, this checks the entries of the database against each other instead, as `pacman -Dk` does. It names each dependency that no installed package satisfies, each pair of installed packages in conflict, and each file that several packages own. No file of a package is read.
help-check-arg-packages =
    The package name(s) to check. Checks every installed package when omitted
help-check-arg-database =
    Check the dependencies, the conflicts and the file lists of the whole database, and no installed file
help-search-about =
    Search installed and available packages
help-search-long-about =
    Search installed and available packages.

    Every term must match for a package to be included (e.g. `firefox browser` only finds packages matching both). Quote a multi-word phrase (`"web browser"`) to search for it as a single term instead. Results are ranked most-relevant-first. An exact name match ranks first, then an exact `provides` match, then a name prefix, then a name substring. An exact group match ranks next, then a description substring. Within a name prefix or substring, a term that starts a word of the name ranks first, then the shorter name. Within a description, a whole word ranks first. A package matching several terms is ranked by the best of those matches. A package whose `desc` cannot be read is skipped unless it matches by name alone.

    With neither `--installed` nor `--repos`, both are searched. At equal relevance, an installed package, tagged `[Installed]`, comes before a repository package, and the packages then follow by name. A package that is both installed and in a repository is shown once, from the installed side, never twice.

    `--installed` searches only installed packages, and opens no repository at all. `--repos` searches only the configured repositories. It prints every match regardless of install status, ranked across the repositories. One name that two repositories hold follows their file (priority) order.

    `--repo` restricts the search to a single named repository, e.g. `core`, and implies `--repos`. Installed packages are then not searched, because they belong to no repository in particular. Every configured repository whose `Usage` includes `Search` is searched, in file (priority) order, when `--repo` is omitted. It conflicts with `--installed`.

    The exit code is non-zero when nothing matches, as for `pacman -Ss`. A search whose every term is blank is refused.
help-search-arg-terms =
    The search term(s); a package must match all of them
help-search-arg-terms-long =
    The search term(s); a package must match all of them.

    A term carrying `*`, `?` or `[` is a glob pattern, matched against the whole package name, `%PROVIDES%` name or `%GROUPS%` entry. Descriptions are searched by plain terms only. Quote a pattern, or the shell expands it first.
help-search-arg-installed =
    Search only installed packages
help-search-arg-repos =
    Search only the configured repositories, not installed packages
help-search-arg-repo =
    Search only this repository, e.g. `core`. Implies `--repos`
help-search-arg-quiet =
    Print only names, one per line — no color, no checkmark, no repository prefix, no summary. For scripting
help-check-updates-about =
    Check installed packages for updates
help-check-updates-long-about =
    Check installed packages for updates.

    Mirrors `pacman -Qu`: prints `name old -> new` for every installed package with a strictly newer version available, then the repository that has it. For a package present in more than one repository, the earliest-listed one wins. A package installed but absent from every repository (e.g. built locally or installed from a foreign source) is skipped.

    It first downloads each database a server has newer, into copies of your own below `~/.cache/piko/updates`, as `checkupdates` does. The databases of the system do not change, and no transaction reads a copy. So this command needs no root, and cannot leave the system open to a partial upgrade. The timer of `piko-updates` downloads the same copies.

    Each repository is compared with the newer of the copy and the system's database, in the order of pacman.conf. That order is repository priority. `--norefresh` downloads nothing, and compares with what is already on disk. A repository with no database at all is skipped with a warning.

    With `--dbpath` or `--config`, this reads only the databases they name. It downloads nothing and reads no copy, because the copies belong to the running system. With repository archive paths, it reads only those archives.

    Root has copies of its own. It refuses a cache directory that another user could change, as `sudo -E` can give it.

    A repository that could not be checked does not stop the others. The updates are still listed, and the exit code is a failure.

    Ends with a one-line summary ("N update(s) available"), unless `--quiet` is given. `--quiet` prints just each package's name, one per line, matching `list`/`search`'s `--quiet` convention.

    When nothing was downloaded, a line after the summary says when the repositories were last refreshed, and by which tool. Another one names the copies that are newer than the system's databases. A warning names each repository that the last refresh could not check, when piko ran that refresh.
help-check-updates-arg-repo_paths =
    Repository archive paths, in priority order. When omitted, resolved from the parsed pacman.conf instead
help-check-updates-arg-norefresh =
    Download nothing. Compare with the databases already on disk
help-check-updates-arg-quiet =
    Print only the installed package's name, one per line — no color, no version, no arrow, no summary
help-check-updates-arg-max_age =
    Warn about a repository database published more than this many days ago. 0 turns the warning off
help-check-updates-arg-max_age-long =
    Warn about a repository database published more than this many days ago. 0 turns the warning off.

    A quiet repository and a frozen mirror look the same by age alone, so this warns and never refuses.
help-resolve-about =
    Resolves a dependency string to the name(s) of the sync-repository package(s) that satisfy it, one per line
help-resolve-long-about =
    Resolves a dependency string to the name(s) of the sync-repository package(s) that satisfy it, one per line.

    Opens every repository configured in the parsed pacman.conf and tries a literal match first. It checks each repository in the file's `[repo]` order for one that meets three tests. Its `Usage` must include `Install` or `Upgrade`. It must be literally named `target`, and satisfy any version constraint. And it must not be covered by the parsed config's `IgnorePkg`/`IgnoreGroup`. Resolution falls through to the next repository, same as libalpm. A package present in more than one configured repository resolves to the earliest-listed one. That holds even if a later repository carries a newer version.

    If no package is literally named `target`, this searches every `%PROVIDES%` across every configured repository instead. It then prints every matching package's name, not just one. A name can be provided by more than one package. Examples are several implementations of the same virtual package, or the same soname built for more than one architecture.

    A plain name (`foo`, `foo>=1.0`, `foo=1.2.3-1`) matches a `%PROVIDES%` entry the same way `_alpm_depcmp_provides` does. A bare name matches any version. An unversioned provide satisfies only an unconstrained request, and an exact-version provide (`foo=1.2.3`) satisfies a compatible constraint. A soname (`lib:libexample.so.1`, `libexample.so=1.0.0-64`) matches a `%PROVIDES%` entry only by exact equality, per the `alpm-soname` "exact match" rule.

    This is not full dependency resolution. It does no conflict or replacement handling. And unlike a real transaction, it has no preference for a provider that is already installed.
help-resolve-arg-target =
    The dependency string: a package name with an optional version constraint (`foo`, `foo>=1.0`, `foo=1.2.3-1`), or a soname (`lib:libexample.so.1`, `libexample.so=1.0.0-64`). Quote it in the shell: `>`, `>=`, `<`, `<=` are redirection operators otherwise
help-plan-about =
    Show what installing one or more packages would do, without doing it
help-plan-long-about =
    Show what installing one or more packages would do, without doing it.

    Resolves every dependency transitively across the configured repositories, applies `%CONFLICTS%` and `%REPLACES%`, and prints the resulting package set. Nothing is downloaded, extracted, or written. This command only plans.

    Each package shows its repository after its version, then its download size when it has to be downloaded.

    The plan reproduces pacman's own resolution whenever pacman succeeds. pacman fails on one case piko does not: a first-choice provider that turns out to conflict. There the solver backs out and reports that it did, rather than give up.
help-plan-arg-targets =
    The package(s) to plan for: a dependency string (`foo`, `foo>=1.0`), a group name or a path to a package file. May be empty with `--sysupgrade`
help-plan-arg-targets-long =
    The package(s) to plan for: a dependency string (`foo`, `foo>=1.0`), a group name or a path to a package file. May be empty with `--sysupgrade`.

    With `--remove`, a target names an installed package, or a group to take every installed member of.

    A name carrying `*`, `?` or `[` is a glob pattern, expanded exactly as `piko install` and `piko remove` expand one. Quote it, or the shell expands it first.

    A package URL is refused here, since previewing one would have to download it. Use `piko install` for that.
help-plan-arg-needed =
    Skip a target whose installed version is already the one that would be installed
help-plan-arg-names =
    Print only package names, one per line, for comparison with `pacman -Sp --print-format '%n'`
help-plan-arg-explain =
    Say why each step is in the plan
help-plan-arg-explain-long =
    Say why each step is in the plan.

    Each line names the package that pulled this one in, and the `%DEPENDS%` entry it answers. A step's cause is itself a step of the same plan, or a package that stays installed, so a full chain reads upward through the listing.

    A second line names a candidate that was passed over, when that is worth knowing: one `IgnorePkg` or `IgnoreGroup` held back, one pacman would have preferred, or one of several providers nobody was asked about.

    pacman has no equivalent. A plan says what will happen; this says why.
help-plan-arg-remove =
    Plan removing the targets instead of installing them
help-plan-arg-recursive =
    With --remove, also remove dependencies that nothing needs any more
help-plan-arg-cascade =
    With --remove, also remove packages that depend on the targets, instead of refusing
help-plan-arg-sysupgrade =
    Plan a full system upgrade. Targets may be given as well, as `pacman -Su foo` allows; with none, this upgrades everything
help-plan-arg-downgrade =
    With --sysupgrade, also accept a repository version older than the installed one (`pacman -Suu`)
help-plan-arg-max_age =
    With --sysupgrade, warn about a repository database published more than this many days ago. 0 turns the warning off
help-plan-arg-max_age-long =
    With --sysupgrade, warn about a repository database published more than this many days ago. 0 turns the warning off.

    `plan` downloads nothing, so it cannot ask a mirror for anything newer. It only says that the plan rests on an old database.
help-plan-arg-undo =
    Show what `piko undo` would do
help-why-about =
    Explain why an installed package is present
help-why-long-about =
    Explain why an installed package is present.

    Walks the reverse-dependency graph breadth-first and prints the shortest chain from an explicitly-installed package down to the target. `pacman -Qi` reports a "Required By" list, which answers "what would break" rather than "why is this here". This command saves following that list by hand across several levels.
help-why-arg-package =
    The installed package name
help-install-about =
    Install one or more packages
help-install-long-about =
    Install one or more packages.

    Resolves a target naming a package exactly as `piko plan` does, through the configured repositories. It tries a literal name or dependency string (`foo`, `foo>=1.0`) first, then a `%GROUPS%` member expansion. A target naming a package file is read from that file. It then plans the full transitive closure of dependencies, conflicts, and replacements before installing any of it. `piko install foo` is `piko plan foo` turned into a transaction.

    A package already in a cache directory is used as-is. A missing one is downloaded from its own repository's configured servers, verified, and cached before installing. This is the download `piko refresh` already does for a database. A package download that stops keeps its bytes, and the next attempt continues from them.

    With no `--root`, this resolves `RootDir` from the parsed pacman.conf instead. See `--config`. It falls back to `/` with a warning if that cannot be read.

    Package signatures are checked according to the `SigLevel` of the repository each package was resolved from. A package file named by path is held to `LocalFileSigLevel` instead, and one named by URL to `RemoteFileSigLevel`. By default, an unsigned package is allowed and a signed one must be trusted.

    A named package file is `pacman -U`. Its own dependencies are still resolved from the configured repositories, and it takes precedence over any repository build of the same package. A URL is downloaded before the plan is shown, so `piko install <url>` reaches the network before it asks for confirmation.
help-install-arg-root =
    Where to install. Use `/` for the running system
help-install-arg-packages =
    The package(s) to install: a dependency string (`foo`, `foo>=1.0`), a group name, a path to a package file, or its URL
help-install-arg-packages-long =
    The package(s) to install: a dependency string (`foo`, `foo>=1.0`), a group name, a path to a package file, or its URL.

    A target is read as a package file in three cases. When it contains `://`, it is a URL. When it contains `/`, it is a path. And when it ends in `.pkg.tar[.gz|.bz2|.xz|.zst]` and names a file that exists here, it is that file. Anything else is a name. Write `./foo.pkg.tar.zst` to say "the file" where both readings are possible.

    A name carrying `*`, `?` or `[` is a glob pattern, matched against whole package and group names. Quote it, or the shell expands it first. The file readings above still win, so `./foo*` is a path rather than a pattern. A pattern may not carry a version requirement.
help-install-arg-needed =
    Skip a target whose installed version is already the one that would be installed
help-install-arg-needed-long =
    Skip a target whose installed version is already the one that would be installed.

    pacman's flag of the same name. It governs the packages named on the command line. A dependency is unaffected. piko installs one only where something needs it, so it is never a reinstall.
help-install-arg-asdeps =
    Record every installed package as a dependency rather than explicitly installed
help-install-arg-asdeps-long =
    Record every installed package as a dependency rather than explicitly installed.

    pacman's flag of the same name. It covers the whole transaction, resolved dependencies included. It also overrides the reason an upgraded package already carried. Conflicts with `--asexplicit`.
help-install-arg-asexplicit =
    Record every installed package as explicitly installed rather than as a dependency
help-install-arg-asexplicit-long =
    Record every installed package as explicitly installed rather than as a dependency.

    pacman's flag of the same name, and `--asdeps` reversed. It covers the whole transaction. It also overrides the reason an upgraded package already carried. A dependency installed with this flag never appears in `piko list --orphans`.
help-install-arg-overwrite =
    Overwrite files another package owns, for paths matching these glob patterns
help-install-arg-overwrite-long =
    Overwrite files another package owns, for paths matching these glob patterns.

    piko refuses by default. Writing a file another package owns leaves the database claiming two owners for one path. Removing either package then deletes a file the other still needs. Repeatable. A path can be written with or without its leading `/`.
help-install-arg-allow_broken_links =
    Install even when a package of a repository loses a library it needs
help-install-arg-allow_broken_links-long =
    Install even when a package of a repository loses a library it needs.

    piko refuses by default, because a program of that package no longer starts. The usual remedy is `piko update`, which updates every package together.
help-install-arg-noscriptlet =
    Do not run a package's `.INSTALL` scriptlet
help-install-arg-noscriptlet-long =
    Do not run a package's `.INSTALL` scriptlet.

    pacman's flag of the same name. A scriptlet is shell code the packager wrote, run with piko's privileges inside `--root`. Skipping it leaves the package installed, but whatever the scriptlet was meant to set up stays undone.
help-install-arg-hookdir =
    Read hooks from these directories instead of the configured ones
help-install-arg-hookdir-long =
    Read hooks from these directories instead of the configured ones.

    pacman's flag of the same name. Repeatable, and in increasing priority. A hook file name found in a later directory overrides the same name in an earlier one. Point it at an empty directory to run no hooks at all.
help-install-arg-noconfirm =
    Assume "yes" to the confirmation prompt instead of asking
help-install-arg-noconfirm-long =
    Assume "yes" to the confirmation prompt instead of asking.

    pacman's flag of the same name. The plan is printed either way. This flag only skips waiting for an answer, for scripted or automated use.
help-install-arg-download_only =
    Download every missing package into the cache without installing anything
help-install-arg-download_only-long =
    Download every missing package into the cache without installing anything.

    pacman's `-Sw`. The plan is printed and confirmed exactly as an ordinary install. Nothing is extracted, no database entry is written, and no journal or lock is touched. A later `install` of the same targets then finds everything cached.
help-update-about =
    Upgrade installed packages
help-update-long-about =
    Upgrade installed packages.

    Resolves the full-system upgrade exactly as `piko plan -u` does. For each installed package, the first configured repository that carries its name at all decides the outcome. It checks a `%REPLACES%` pair before the literal name, gated on `Usage = Upgrade`. The resulting transaction is planned through the same solver `install` uses. So a repository build that conflicts with something installed removes it, and a newly required dependency is pulled in. `install` handles either case the same way. `piko plan -u [targets]` is this command's preview, and prints the same plan this command commits.

    Refreshes every configured repository first, `pacman -Syu`. `--norefresh` skips that and plans against whatever is already on disk, `pacman -Su`. A refresh that fails stops here. The upgrade is not planned against a database the refresh could not confirm is current.

    As with `install`, with no `--root`, this resolves `RootDir` from the parsed pacman.conf instead.
help-update-arg-root =
    Where to upgrade. Use `/` for the running system
help-update-arg-targets =
    Extra targets to install alongside the upgrade, as `pacman -Su foo` allows. With none, every installed package is checked. A target carrying `*`, `?` or `[` is a glob pattern, expanded exactly as `piko install` expands one
help-update-arg-needed =
    Skip a named target whose installed version is already the one that would be installed
help-update-arg-needed-long =
    Skip a named target whose installed version is already the one that would be installed.

    pacman's flag of the same name. It governs the targets named on the command line. The upgrade pass compares versions on its own. It leaves a current package alone whether or not this flag is given.
help-update-arg-downgrade =
    Accept a repository version older than the installed one (`pacman -Suu`)
help-update-arg-norefresh =
    Do not refresh repository databases first (`pacman -Su`)
help-update-arg-force =
    Refresh even a database the server reports as unchanged (`pacman -Syyu`)
help-update-arg-force-long =
    Refresh even a database the server reports as unchanged (`pacman -Syyu`).

    Skips the conditional request entirely, so a `304` can never come back.

    Unlike pacman's `-Syy`, this does not accept a database older than the installed one. `--accept-older` does that.
help-update-arg-accept_older =
    Install a repository database even when it is older than the installed one
help-update-arg-accept_older-long =
    Install a repository database even when it is older than the installed one.

    Use this to go back to an earlier snapshot, such as the Arch Linux Archive, with `--downgrade`. Without it, an older database is refused and the next server is tried.
help-update-arg-max_age =
    Warn about a repository database published more than this many days ago. 0 turns the warning off
help-update-arg-max_age-long =
    Warn about a repository database published more than this many days ago. 0 turns the warning off.

    A quiet repository and a frozen mirror look the same by age alone, so this warns and never refuses.
help-update-arg-overwrite =
    Overwrite files another package owns, for paths matching these glob patterns
help-update-arg-allow_broken_links =
    Update even when a package of a repository loses a library it needs
help-update-arg-noscriptlet =
    Do not run a package's `.INSTALL` scriptlet
help-update-arg-hookdir =
    Read hooks from these directories instead of the configured ones
help-update-arg-noconfirm =
    Assume "yes" to the confirmation prompt instead of asking
help-update-arg-download_only =
    Download every missing package into the cache without installing anything (`pacman -Suw`)
help-remove-about =
    Remove installed packages
help-remove-long-about =
    Remove installed packages.

    As with `install`, with no `--root`, this resolves `RootDir` from the parsed pacman.conf instead.

    A target names an installed package, or a group, which takes every installed member of it. A package wins over a group of the same name.

    The set of packages removed is decided by the same planner `piko plan -R` prints. So that command is an exact preview of this one. Removing a package something else still depends on is refused. `-c` cascades instead. `-s` also takes away dependencies nothing needs any more.
help-remove-arg-root =
    Where to remove from. Use `/` for the running system
help-remove-arg-packages =
    Installed package names, or a group name to remove every installed member of
help-remove-arg-packages-long =
    Installed package names, or a group name to remove every installed member of.

    A name carrying `*`, `?` or `[` is a glob pattern, matched against whole installed package and group names. Quote it, or the shell expands it first. `--nodeps` expands a pattern against package names only, since it has never taken a group.
help-remove-arg-nosave =
    Do not create `.pacsave` files for modified configuration files
help-remove-arg-recursive =
    Also remove dependencies that nothing needs any more
help-remove-arg-cascade =
    Remove packages that depend on the targets, instead of refusing
help-remove-arg-nodeps =
    Remove exactly the packages named, checking nothing
help-remove-arg-nodeps-long =
    Remove exactly the packages named, checking nothing.

    The escape hatch, equivalent to pacman's `-Rdd`. It can leave the system with unsatisfied dependencies. That is the point of asking for it.
help-remove-arg-noscriptlet =
    Do not run a package's `.INSTALL` scriptlet
help-remove-arg-hookdir =
    Read hooks from these directories instead of the configured ones
help-remove-arg-noconfirm =
    Assume "yes" to the confirmation prompt instead of asking
help-remove-arg-noconfirm-long =
    Assume "yes" to the confirmation prompt instead of asking.

    pacman's flag of the same name. The plan is printed either way. This flag only skips waiting for an answer, for scripted or automated use.
help-mark-about =
    Change why installed packages are installed
help-mark-long-about =
    Change why installed packages are installed.

    Equivalent to `pacman -D --asdeps` and `pacman -D --asexplicit`. Only the install reason in the database changes. `piko list --orphans` and `piko remove -s` read it: a package installed as a dependency, which nothing requires any more, is an orphan.

    When one of the names is not installed, nothing is changed. A name is a package name, never a group or a glob pattern.

    `piko history` shows the change, and `piko undo` keeps the new reason when it undoes an older transaction. To go back, run the command again with the other option.
help-mark-arg-root =
    Where the packages are installed. Use `/` for the running system
help-mark-arg-packages =
    The installed package names
help-mark-arg-asdeps =
    Record the packages as dependencies
help-mark-arg-asexplicit =
    Record the packages as explicitly installed
help-undo-about =
    Undo the last transaction
help-undo-long-about =
    Undo the last transaction.

    Installs again each version the transaction replaced or removed, from the package cache, and removes each package it installed. `piko plan --undo` is this command's preview.

    Run it again to undo the transaction before, and so on. A transaction is never skipped: most packages name their dependencies without a version, so undoing an older transaction alone could break the packages installed after it. For the same reason, a transaction that pacman ran stops the undo. A transaction that only reinstalled packages has no version to bring back, and the install reason it chose stays.

    Nothing is downloaded. So how far back an undo goes depends on the package cache: when a version is not there, the undo is refused, and nothing changes. A package must have a valid signature, unless `SigLevel` is `Never`.

    The former content of a file that `--overwrite` replaced, or that `--nosave` deleted, does not come back. Neither does what a scriptlet did, nor the data a newer version converted.
help-undo-arg-root =
    Where the transaction was run. Use `/` for the running system
help-undo-arg-overwrite =
    Overwrite files another package owns, for paths matching these glob patterns
help-undo-arg-noscriptlet =
    Do not run a package's `.INSTALL` scriptlet
help-undo-arg-hookdir =
    Read hooks from these directories instead of the configured ones
help-undo-arg-noconfirm =
    Assume "yes" to the confirmation prompt instead of asking
help-refresh-about =
    Download repository databases
help-refresh-long-about =
    Download repository databases.

    pacman's `-Sy`. With `--files`, also its `-Fy`. Each configured repository's `Server` list is tried in order; the first that answers wins. A conditional request means an unchanged database costs one round trip rather than a download.

    {"*"}*The signature is checked before the download replaces anything.** A database that fails its repository's `SigLevel` is discarded. The existing one is left in place. So a hostile or broken mirror cannot degrade a working system.

    {"*"}*A database older than the installed one is refused too.** A signature does not prove that a database is current, and a mirror can replay an old one. The next server is tried instead. A database published longer ago than `--max-age` sends the refresh to a few more servers for a newer one, then warns.
help-refresh-arg-repos =
    Repositories to refresh. Refreshes every configured one when omitted
help-refresh-arg-force =
    Refresh even a database the server reports as unchanged
help-refresh-arg-force-long =
    Refresh even a database the server reports as unchanged.

    Skips the conditional request entirely, so a `304` can never come back. Use this for a locally corrupted database, or a mirror whose clock disagrees with its own `Last-Modified`.

    Unlike pacman's `-Syy`, this does not accept a database older than the installed one. `--accept-older` does that.
help-refresh-arg-accept_older =
    Install a database even when it is older than the installed one
help-refresh-arg-accept_older-long =
    Install a database even when it is older than the installed one.

    A valid signature proves who made a database, not that it is current. So a database older than the installed one is refused, and the next server is tried. Use this to go back to an earlier snapshot on purpose, such as the Arch Linux Archive.
help-refresh-arg-max_age =
    Warn about a repository database published more than this many days ago. 0 turns the warning off
help-refresh-arg-max_age-long =
    Warn about a repository database published more than this many days ago. 0 turns the warning off.

    A quiet repository and a frozen mirror look the same by age alone, so this warns and never refuses.
help-refresh-arg-files =
    Also refresh each repository's `<repo>.files` database
help-refresh-arg-files-long =
    Also refresh each repository's `<repo>.files` database.

    The file lists `piko files --repo <NAME>` reads. pacman splits this across two operations, `-Sy` and `-Fy`. One pass leaves both archives describing the same builds.
help-report-about =
    Report an unfinished transaction, if the database records one
help-report-long-about =
    Report an unfinished transaction, if the database records one.

    Read-only: it describes what was interrupted and how far it got, and prints the commands that finish it. It cannot undo what was applied. `piko undo` undoes a transaction that ended.
help-report-arg-root =
    The `--root` of the transaction. Use `/` for the running system
help-history-about =
    Show the transactions this system has run, newest last
help-history-long-about =
    Show the transactions this system has run, newest last.

    Reads the transaction log (`--logfile`, or `LogFile` from pacman.conf), which pacman writes too, so this covers transactions run by either tool. Each is shown with the tool that ran it, the command line when the log recorded one, and what it did.

    piko's own transactions carry more than the log format can hold. That is the exact command line, the `.pacnew` files left behind, and why a transaction failed. That detail comes from `<dbpath>/piko-history`, and is merged in where it exists.

    Read-only. `piko undo` undoes the last transaction. One that was undone is marked as such.
help-history-arg-last =
    Show at most this many transactions. The newest are kept
help-history-arg-package =
    Show only transactions that touched this package. Repeatable
help-history-arg-since =
    Show only transactions that started at or after this time, as `YYYY-MM-DD` or a full `YYYY-MM-DDTHH:MM:SS+ZZZZ`
help-history-arg-since-long =
    Show only transactions that started at or after this time, as `YYYY-MM-DD` or a full `YYYY-MM-DDTHH:MM:SS+ZZZZ`.

    A bare date names the whole day, in the local time the listing is shown in, and both bounds include it. So `--since D --until D` shows every transaction the listing dates D.
help-history-arg-until =
    Show only transactions that started at or before this time, in the same formats `--since` takes. A bare date runs to that day's last second, not to its midnight
help-history-arg-all =
    Show every transaction, ignoring `--last`
help-history-arg-quiet =
    Print one line per transaction, with no per-package detail
help-merge-about =
    Resolve the .pacnew and .pacsave files transactions left behind
help-merge-long-about =
    Resolve the .pacnew and .pacsave files transactions left behind.

    A transaction that meets a configuration file you edited keeps both copies. The package's version lands beside yours as `<path>.pacnew`, or yours is kept as `<path>.pacsave` when the package goes away. This finds every such file and offers one decision per file: view the difference, merge three ways against an older build in a cache directory, choose a side for each conflict, skip it, remove it, or overwrite the installed file with it. It is pacdiff's counterpart.

    To ask about each conflict, piko merges the two files itself, line by line, with no program. It takes a change that only one side made, and asks which side to keep for each conflict. With no older build in a cache directory, each difference is a conflict, and a merge is done this way too.

    Some files hold data only this system has: /etc/passwd, /etc/shadow, /etc/group, /etc/gshadow, /etc/subuid, /etc/subgid, /etc/fstab and /etc/crypttab. piko never writes over them, because the package's version has no account and no mount of yours. It offers to view the difference, and to remove the pending file. Make the changes you want by hand.

    The pending files are found through the %BACKUP% entries of the installed packages, so each one arrives with the package that declared it.

    A pending file holding the same bytes as the installed one carries nothing, so it is removed without asking. One that piko could not read is reported and skipped; no destructive action is offered for a pair it could not compare. A `.pacsave.N` is listed and reported, never offered: it is a historical copy with no current version to merge it against.

    There is no --noconfirm. Removing a file, overwriting one and merging two are three different irreversible acts, and none is a safe default. Use --output for a non-interactive listing.

    The difference and merge programs run on the host, with this terminal, and with piko's own privileges. They are never run inside --root. A program that reads a configuration file reads root's under sudo, so `DIFFPROG='vim -d'` runs root's vimrc.
help-merge-arg-root =
    Where to look. Defaults to RootDir from pacman.conf, or `/`
help-merge-arg-output =
    Print the pending files, one absolute path per line, and change nothing
help-merge-arg-diffprog =
    The program that shows a difference. Defaults to $DIFFPROG, then `diff -u`
help-merge-arg-diffprog-long =
    The program that shows a difference. Defaults to $DIFFPROG, then `diff -u`.

    The default prints the difference and returns, so the question is asked again straight after. Set an editor, such as `vim -d`, to edit the files there instead.

    The value is split on whitespace; `'` and `"` keep together a text that contains some. No shell runs, so nothing is expanded; a value that needs a shell must call it, as in `sh -c ...`.
help-merge-arg-mergeprog =
    The program that merges three files. Defaults to $MERGEPROG, then `diff3 -m`
help-merge-arg-mergeprog-long =
    The program that merges three files. Defaults to $MERGEPROG, then `diff3 -m`.

    It is given the installed file, the base, and the pending file, in that order, and its standard output is the merged result. Split the same way --diffprog is. With no base, it does not run: piko merges the two files itself, one conflict at a time.
help-merge-arg-threeway =
    Show a three-way difference rather than a two-way one, when a base is available
help-merge-arg-threeway-long =
    Show a three-way difference rather than a two-way one, when a base is available.

    This hands --diffprog three paths, so it needs a program that reads three. `diff` takes two; `vim -d` takes three.
help-merge-arg-paths =
    Resolve only these paths, instead of everything pending. Give the installed file or the pending one: either names the pair
help-merge-arg-paths-long =
    Resolve only these paths, instead of everything pending. Give the installed file or the pending one: either names the pair.

    A path is taken as --output prints it, or as a path inside --root. A path that names no pending file is an error.
help-conf-about =
    Parse and dump a pacman.conf-style configuration file
help-conf-long-about =
    Parse and dump a pacman.conf-style configuration file.

    Prints `[options]` followed by every in-scope directive, after defaults are resolved. A directive absent from the file still shows its default value, the same way `pacman-conf` does. Then it prints one `[reponame]` block per configured repository, in the order they appear in the file. That order is repository priority.

    One directive name prints that directive's value alone instead, with no `[options]` header and no name. A directive holding several values prints one per line. A flag directive prints its own name when set, and nothing when unset. The name is matched without regard to case, the same way `pacman-conf` matches it. An unknown name is an error. A repository directive (`Server`, `Usage`) is not a name this accepts, since only the `[options]` section is queried.
help-conf-arg-directive =
    The directive to print, for example `DBPath`. Prints every directive when omitted
help-key-about =
    Bootstrap and administer the GnuPG keyring signatures are verified against
help-key-long-about =
    Bootstrap and administer the GnuPG keyring signatures are verified against.

    This is pacman-key's counterpart. Every operation goes through GPGME, never through a `gpg` subprocess.
help-key-arg-gpgdir =
    The GnuPG home directory to administer. Defaults to `GPGDir` from the parsed pacman.conf (see `--config`); falls back to `/etc/pacman.d/gnupg` with a warning if that cannot be read
help-key-arg-keyring_dir =
    Where `populate` reads `<name>.gpg`/`<name>-trusted`/`<name>-revoked` from, and `list-keys` reads `<name>-trusted`
help-key-init-about =
    Create the keyring if it does not exist, and generate piko's local master signing key if none exists yet. Safe to run again; a second run changes nothing
help-key-populate-about =
    Import and locally trust one or more named keyrings from `--keyring-dir`. With no names given, every keyring found there is populated
help-key-populate-arg-keyrings =
    Keyring names (e.g. `archlinux`), matching `<name>.gpg` under `--keyring-dir`
help-key-add-about =
    Import OpenPGP key material from one or more files
help-key-add-arg-files =
    Files to import, armored or binary
help-key-lsign-key-about =
    Locally (non-exportably) sign one or more keys, establishing them in the web of trust
help-key-lsign-key-arg-keyids =
    Fingerprints (or any GnuPG-accepted identifier) of the keys to sign
help-key-lsign-key-arg-noconfirm =
    Skip the confirmation prompt and proceed as if the user answered yes
help-key-list-keys-about =
    List keys in the keyring, grouped by where their trust comes from
help-key-list-keys-long-about =
    List keys in the keyring, grouped by where their trust comes from.

    The keys you added come first, then the master keys of each distribution keyring, then the keyring's own key, then the packager keys and the others. Each key shows its validity, its owner trust, its algorithm and its dates. A signature is accepted only from a key of full or ultimate validity, unless `SigLevel` sets `TrustAll`.
help-key-list-keys-arg-keyids =
    Only list keys matching these identifiers. With none given, every key is listed
help-key-delete-about =
    Delete one or more keys from the keyring. Deletes public keys only, unless `--secret`
help-key-delete-arg-keyids =
    Fingerprints (or any GnuPG-accepted identifier) of the keys to delete
help-key-delete-arg-secret =
    Also delete a key's secret key, piko's own master key included. Without this flag, piko refuses a key that has one. The master key signs every local certification in the keyring. A deleted master key leaves those keys untrusted
help-key-delete-arg-noconfirm =
    Skip the confirmation prompt and proceed as if the user answered yes
help-key-verify-about =
    Verify a detached signature
help-key-verify-arg-signature =
    The `.sig`/`.asc` file
help-key-verify-arg-file =
    The signed file. Defaults to `signature` with its extension removed
help-key-updatedb-about =
    Force GnuPG to recompute key validity from the current trust database
