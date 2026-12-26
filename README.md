# piko

[![CI](https://github.com/guinux/piko/actions/workflows/ci.yml/badge.svg)](https://github.com/guinux/piko/actions/workflows/ci.yml)
[![License: Apache-2.0 OR MIT](https://img.shields.io/badge/license-Apache--2.0%20OR%20MIT-blue.svg)](#license)

piko is a package manager for ALPM-based systems, such as Arch Linux.
It reads and writes the same database and package formats as pacman, so both tools work on the
same system.

The project contains:

- `piko`, the command line tool;
- `piko-gui`, a graphical interface built with GTK 4 and libadwaita;
- `piko-daemon`, a D-Bus service;
- `piko-updates`, which checks for updates, and shows a notification and an icon in the panel when
  some are available.

## Why piko

The ALPM [specifications](https://alpm.archlinux.page/) have an official definition and a Rust
implementation. piko builds on them, and aims to be **secure**, **robust** and **simple**:

- **Memory-safe code.** The workspace forbids unsafe Rust everywhere.
- **Bounded reads.** Every file piko reads has a size limit. A corrupt or hostile
  database, archive, or compressed file cannot exhaust memory.
- **No symlink traversal.** The local database never follows a symlink where pacman's
  reader would. Package extraction confines every write inside the target root.
- **Verify before replace.** A downloaded database or package is checked against its
  `SigLevel` before it replaces anything on disk. A database older than the installed one
  is refused.
- **Isolated downloads.** Each download runs in a confined process with no root rights, and over
  HTTPS only. A server on the local machine is the one exception.
- **Interrupted transactions are visible.** A journal records intent before the first
  file changes. `piko report` reports an unfinished transaction, and prints the commands that
  finish it.

## Main commands

Read databases. None of these write anything:

| Command | Alias | Purpose |
|---|---|---|
| `piko list [-i\|--repos\|--repo <name>] [-e\|-o\|-m] [-g [names]...]` | `ls` | List installed packages (default), a repository's packages, or the configured repository names. `-e`, `-o` and `-m` list explicit, orphan and foreign packages. `-g` lists groups instead. |
| `piko files <packages>... [-i\|--repo <name>]` | | List the files one or more packages own, like `pacman -Ql`. |
| `piko owns <paths>...` | | Name the installed package that owns a file, like `pacman -Qo`. |
| `piko info <packages>... [-i\|--repo <name>]` | `if` | Show one or more packages' metadata, from the installed database or a repository. |
| `piko search <terms>... [-i\|--repos\|--repo <name>]` | `se` | Search installed packages, repositories, or both together. A term can be a glob pattern. |
| `piko check [packages]...` | | Check that each entry agrees with its `desc`, and that installed files match their `ALPM-MTREE` data. `--database` checks the dependencies, the conflicts and the file owners of the whole database instead, like `pacman -Dk`. |
| `piko check-updates` | `cu` | List pending upgrades, like `checkupdates`. It refreshes copies of the databases in your cache directory, never those of the system, and needs no root. `--norefresh` downloads nothing. |
| `piko why <package>` | | Show the shortest dependency chain that keeps a package installed. |
| `piko resolve <dependency>` | | Print the repository package(s) that satisfy a dependency string. |
| `piko conf [directive]` | | Parse and print the effective `pacman.conf`, or one directive's value. |
| `piko history [-n <count>\|-a] [-p <package>] [--since <when>] [--until <when>]` | | Show the transactions this system has run. It reads pacman's log too, so it covers both tools. |
| `piko report` | | Report an unfinished transaction, if the database records one. |

Transaction:

| Command | Alias | Purpose |
|---|---|---|
| `piko refresh [repos]... [--files]` | `rf` | Download and verify repository databases. `--files` also downloads the `.files` databases, like `pacman -Fy`. |
| `piko plan [targets]...` | | Preview an install, a removal (`-R`), or an upgrade (`-u`) plan. `--explain` says why each step is in the plan. Changes nothing. |
| `piko install <targets>...` | `in` | Install packages and their dependencies. A target can be a name, a group, a glob pattern, a package file or a URL. `--needed` skips a target already at that version; `-w` downloads without installing. `--overwrite` releases files that conflict. |
| `piko update [targets]...` | `up` | Refresh the databases, then upgrade the system, like `pacman -Syu`. `--norefresh` skips the refresh. |
| `piko undo` | | Undo the last transaction from the package cache. Run it again to undo the one before. `piko plan --undo` previews it. `--clear-stash` deletes the files kept for an undo. |
| `piko remove <packages>...` | `rm` | Remove packages. Supports `-s`/`--recursive`, `-c`/`--cascade`. |
| `piko mark --asdeps\|--asexplicit <packages>...` | | Change why installed packages are installed, like `pacman -D`. A dependency that nothing requires any more is an orphan. |
| `piko merge [paths]...` | `mg` | Resolve the `.pacnew` and `.pacsave` files that transactions left, like `pacdiff`. It can merge the two files change by change. `-o` lists them and changes nothing. |

Keyring management (`piko key`, like `pacman-key`):

| Command | Purpose |
|---|---|
| `piko key init` | Create the keyring and piko's local master signing key, if either is missing. |
| `piko key populate [names]...` | Import and locally trust vendor keyrings (e.g. `archlinux`) from `/usr/share/pacman/keyrings`. |
| `piko key add <files>...` | Import OpenPGP key material from files. |
| `piko key lsign-key <keyids>...` | Locally sign one or more keys, establishing them in the web of trust. |
| `piko key list-keys [keyids]...` | List keys in the keyring, grouped by where their trust comes from. |
| `piko key delete <keyids>...` | Delete one or more keys. |
| `piko key verify <sig> [file]` | Verify a detached signature. |
| `piko key updatedb` | Recompute key validity from the current trust database. |

## Building the project

piko runs on Linux 5.6 or later. It needs Rust 1.90 or newer. `piko-gui` needs Rust 1.93, and
the system libraries GTK 4.20 and libadwaita 1.8 or newer.

Build the workspace: `cargo build --workspace --release`

With [just](https://just.systems), build and install the command, the service and the graphical
interface: `just install`. Remove them: `just uninstall`. `just --list` shows the recipes that
install one of them alone.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Report a security issue through
[SECURITY.md](SECURITY.md), not a public issue.

## License

piko is licensed under Apache-2.0 OR MIT, at your option. See
[LICENSE-APACHE](LICENSE-APACHE) and [LICENSE-MIT](LICENSE-MIT).
