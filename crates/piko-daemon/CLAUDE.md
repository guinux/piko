# piko-daemon

The root `CLAUDE.md` applies here too: its language policy, comment style, design principles,
lint wall and commands. This file holds what is specific to this crate.

## Current state

- **The service** (`crates/piko-daemon/src/main.rs`). It runs as root, started by D-Bus
  activation through systemd, owns `org.manjaro.Piko1` on the system bus, and serves
  `org.manjaro.Piko1.Manager` (`crates/piko-daemon/src/manager.rs`). `Install` and `Remove` check
  their arguments, ask polkit (`crates/piko-daemon/src/authority.rs`), and serve a transaction
  object (`crates/piko-daemon/src/transaction.rs`) whose worker thread
  (`crates/piko-daemon/src/worker.rs`) plans and runs it. `InstallFiles`, `Upgrade` and
  `Refresh` do the same for `-U`, `-Su` and `-Sy`. `crates/piko-daemon/src/service.rs` holds
  the one transaction that runs, and exits the service after a minute with none.
  **Watches:**
  - **The arguments are checked, and a running transaction refuses a second one, before polkit
    is asked**: a target list is bounded, and an option key the service does not know is
    refused. A refused request never asks a user for a password. Pinned by
    `invalid_arguments_are_refused_before_polkit_is_asked`, `a_target_list_is_bounded` and
    `a_second_request_is_busy_before_polkit_is_asked`.
  - **An option is a known key with a boolean value, for its method alone**, and is read
    before polkit is asked. `refresh` asks for the refresh action too. Pinned by
    `each_method_takes_its_own_boolean_options` and `a_removal_option_reaches_the_plan`.
  - **A package file comes as a descriptor, is checked to be a regular file within
    `MAX_FILE_SIZE` before polkit is asked, and is copied into a directory only root can write
    before it is read.** The copy reads at explicit offsets, and the service never opens a path
    a caller chose. Pinned by `a_package_file_must_be_a_regular_file` and
    `a_package_file_passed_by_descriptor_is_installed`.
  - **A refresh before an install or an upgrade stops it when a database fails**, as
    `pacman -Syu` does. Pinned by `a_refresh_and_an_upgrade_run_through_the_libraries` for the
    sequence; no test has a failing mirror.
  - **The polkit subject is the caller's unique bus name, never its process ID**, and a polkit
    that cannot be asked is a refusal. Pinned by `a_caller_polkit_refuses_is_not_authorized`
    and `polkit_is_asked_about_the_callers_bus_name`.
  - **A transaction belongs to the unique bus name that created it**: `TransactionObject`
    refuses every other caller, `Emitter` sends each signal to that name alone, and the
    departure of that name cancels the transaction. Pinned by
    `a_caller_that_leaves_the_bus_cancels_its_transaction`,
    `a_transaction_answers_and_signals_its_owner_alone` and
    `a_caller_that_leaves_frees_the_service`.
  - **A method is accepted only at its own step, and nothing is planned before `Start`**, so a
    caller subscribes before the first signal. Pinned by `a_call_out_of_turn_is_an_invalid_state`.
  - **Every wait for a caller is bounded, and a caller that does not answer cancels**
    (`Timeouts`). No test holds the durations.
  - **Every sentence a caller reads is a `piko_i18n::Message`**, never English text the service
    formats. Pinned by `a_refused_removal_sends_its_reason_as_a_message`.
  - **The logic of a transaction stays in the library crates** (design principle 9). The
    worker plans through `piko_txn::session::prepare_install`/`prepare_removal`, explains a
    refusal through `piko_txn::session::Refusal`, and runs through
    `piko_txn::session::execute`, as the CLI does. A block that appears here and in
    `crates/piko` is logic to move into a library. Pinned by
    `a_committed_removal_removes_the_package_and_says_so` and
    `a_removal_cancelled_at_the_plan_changes_nothing` for the sequence.
  - **A terminate request stops the transaction between two steps, then the service.** The
    unit sends it to the service alone (`KillMode=mixed`), so a scriptlet or a download that
    runs is not interrupted, and gives a step 15 minutes. Pinned by
    `a_shutdown_cancels_the_transaction_and_waits_for_it`.
  - **`main` becomes piko's exec helper or download helper before anything else**, as the CLI
    does: a scriptlet and a download each re-execute this binary. A placement rule; no test
    holds it.
  - **The system files name what the code names**: the bus name, the interfaces, and every
    polkit action. Pinned by `the_system_files_match_the_interface`.

## System files

`crates/piko-daemon/data/` holds what a package installs beside the binary:

- `org.manjaro.Piko1.conf`: the bus policy, in `/usr/share/dbus-1/system.d/`. Only root owns
  the name; every user may call the service's interfaces and the three standard ones.
- `org.manjaro.Piko1.service`: the activation file, in `/usr/share/dbus-1/system-services/`.
- `piko-daemon.service`: the systemd unit, in `/usr/lib/systemd/system/`. Nothing enables it.
- `org.manjaro.Piko1.policy`: the polkit actions, in `/usr/share/polkit-1/actions/`.

The binary is expected at `/usr/lib/piko/piko-daemon`.

The root `justfile` installs the binary and these files: `just daemon-install` on a test
machine, through sudo, and `just destdir=<dir> daemon-install` into a package's staging
directory. `just daemon-check` asks polkit for an action and starts the service with a call,
and `just daemon-uninstall` removes what `daemon-install` installed.

## Tests

The unit tests serve the interface over a socket pair, with zbus's `p2p` mode and no bus
daemon, and answer every authorization with a fixed value. With no bus, a message names no
sender, so a transaction there is owned by no name. The end-to-end tests
(`crates/piko-daemon/src/tests.rs`) remove a package from a fixture root that a temporary
`pacman.conf` names.

The `#[ignore]`d tests of `crates/piko-daemon/src/bus_tests.rs` start a private `dbus-daemon`,
with a stand-in for polkit on it: `cargo test -p piko-daemon -- --ignored`. They hold what needs
a bus: the polkit subject, the owner check, signals sent to one name, and a caller that leaves.

## Real-system tests

The tests above do not reach the system bus, the real polkit, systemd or a real root. Check
that half by hand, on a test machine, after `just daemon-install`:

1. **Activation.** `just daemon-check` lists the action with `auth_admin_keep`, starts the
   service, and shows it running. A minute later the service has exited.
2. **Refusals before polkit.** A `busctl --system call` of `Remove` with no target, or with an
   option, is refused at once, with no password dialog.
3. **polkit.** A valid call opens the password dialog. A cancelled dialog is `NotAuthorized`;
   `journalctl -u polkit` names a `system-bus-name` subject. A second call within five minutes
   asks nothing. From a session with no agent, the call is `NotAuthorized`.
4. **Transactions**, through the example client of `piko-dbus`
   (`cargo run -p piko-dbus --example client -- remove <package>`). Compare each with
   `pacman -Q`, `/var/log/pacman.log` and `piko report`:
   - a removal, committed; a removal the solver refuses, with its facts and remedies;
   - an install that downloads, verifies and runs a scriptlet, with the download helper running
     as `DownloadUser` or `nobody` (`ps -o user,cmd -C piko-daemon`);
   - a group and a provider question, answered, then left unanswered;
   - `--cancel` at the plan; the client killed at each step; `sudo systemctl stop piko-daemon`
     during a commit, which ends the step first;
   - a second request during a transaction (`Busy`), and `piko install` at the same time
     (refused by `db.lck`).
