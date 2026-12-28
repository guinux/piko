//! The restart of the services that run old versions, through `piko_txn::services`.

use std::path::Path;

use piko_db::config::PacmanConfig;
use piko_dbus::{WireMessage, encode_message as encode};
use piko_i18n::{Localize, Message};
use piko_txn::services;

use crate::emitter::clean;

/// Restarts those of `names` that still run old versions on the system `pacman_conf` names: why it
/// failed, or an empty message, and what `systemctl` printed.
///
/// The names come from a caller. `piko_txn::services::restart` reads the running programs again,
/// and passes on only the ones it finds there.
pub(crate) fn services(names: &[String], pacman_conf: &Path) -> (WireMessage, Vec<String>) {
    let failed = |message: Message| (encode(&message), Vec::new());
    let config = match PacmanConfig::open(pacman_conf) {
        Ok(config) => config,
        Err(error) => return failed(error.message()),
    };
    match services::restart(&config.options.root_dir, names, &mut |_| {}) {
        Ok(Some(outcome)) => {
            let problem = services::problem(&outcome).map(|problem| encode(&problem));
            (problem.unwrap_or_default(), clean(&outcome.output))
        }
        // Each one restarted since the transaction named it.
        Ok(None) => (WireMessage::new(), Vec::new()),
        Err(error) => failed(error.message()),
    }
}
