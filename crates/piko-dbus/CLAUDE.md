# piko-dbus

The root `CLAUDE.md` applies here too: its language policy, comment style, design principles,
lint wall and commands. This file holds what is specific to this crate.

## Current state

- **The D-Bus interface** (`crates/piko-dbus/src/lib.rs`). What `piko-daemon` and a frontend must
  agree on: the bus name `org.manjaro.Piko1`, the object paths, the interface names, the polkit
  action IDs, the `Error` names, the string values the signals carry, and the client proxies
  `ManagerProxy` and `TransactionProxy`. Its one piko dependency is `piko-i18n` without its
  catalog, so a frontend that only calls the service builds without the commit engine.
  **Watches:**
  - **Every action ID is under the bus name**, so one service's policy file cannot declare
    another's action. Pinned by `every_action_is_under_the_bus_name`.
  - **An error is named under `org.manjaro.Piko1.Error`.** A client matches on the name, so a
    renamed variant breaks every frontend. Pinned by `an_error_is_named_under_the_prefix`.
  - **A name, a path, an action ID or a signal's string value is part of the interface.** A
    change to one is a new interface version (`Piko2`), never an edit. No test can hold this.

- **Messages on the wire** (`crates/piko-dbus/src/message.rs`). A `piko_i18n::Message` as a flat
  list of nodes, because a D-Bus type cannot nest itself.
  **Watches:**
  - **A message comes back as it was sent.** Pinned by `a_message_comes_back_as_it_was_sent`.
  - **The decoder reads a peer's message as hostile input**: a bounded node count, a known
    kind, and a nested message only after its parent, so the list holds no cycle. Pinned by
    `a_node_that_names_an_earlier_one_is_refused` and
    `an_unknown_kind_and_too_many_nodes_are_refused`.

- **The example client** (`crates/piko-dbus/examples/client.rs`). A terminal client of the
  service, for the hand checks `crates/piko-daemon/CLAUDE.md` lists. It holds no logic: it
  prints each signal, asks each question, and asks before `Commit`.
