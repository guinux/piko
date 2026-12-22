//! The keys of the signature keyring, listed for a caller through
//! `piko_sig_write::KeyringAdmin::overview`.
//!
//! The keys are public, but the listing runs GnuPG as root. So it asks polkit for
//! `org.manjaro.Piko1.list-keys`, which an active session gets with no password, and one listing
//! runs at a time: a second caller is answered with `Busy` until the first is done.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use piko_db::config::PacmanConfig;
use piko_dbus::{KeyEntry, KeyList, WireMessage, encode_message as encode, origin, trust};
use piko_i18n::{Localize, Message};
use piko_sig_write::{DEFAULT_KEYRINGS_DIR, KeyringAdmin, ListedKey, Origin, OwnerTrust};

/// The keys of the keyring `pacman_conf` names, grouped with the distribution keyrings of
/// `keyrings_dir`.
pub(crate) fn list(pacman_conf: &Path, keyrings_dir: &Path) -> KeyList {
    let config = match PacmanConfig::open(pacman_conf) {
        Ok(config) => config,
        Err(error) => return failed(&error.message(), String::new()),
    };
    let home = config.options.gpg_dir.to_string_lossy().into_owned();
    let overview = KeyringAdmin::open(&config.options.gpg_dir)
        .and_then(|admin| admin.overview(keyrings_dir, &[]));
    match overview {
        Ok(overview) => (
            WireMessage::new(),
            home,
            overview.keys.iter().map(entry).collect(),
            overview.problems.iter().map(|problem| encode(&problem.message())).collect(),
        ),
        Err(error) => failed(&error.message(), home),
    }
}

/// The keys of the keyring `pacman_conf` names, with the distribution keyrings pacman-key reads.
pub(crate) fn list_system(pacman_conf: &Path) -> KeyList {
    list(pacman_conf, Path::new(DEFAULT_KEYRINGS_DIR))
}

/// The answer of a listing that failed: the reason, and no key.
fn failed(message: &Message, home: String) -> KeyList {
    (encode(message), home, Vec::new(), Vec::new())
}

/// One key, as `ListKeys` sends it.
fn entry(listed: &ListedKey) -> KeyEntry {
    let key = &listed.key;
    let (origin, keyring) = match &listed.origin {
        Origin::Local => (origin::LOCAL, String::new()),
        Origin::Vendor { keyring } => (origin::VENDOR, keyring.clone()),
        Origin::Added => (origin::ADDED, String::new()),
        // `Other`, and an origin this version does not know.
        _ => (origin::OTHER, String::new()),
    };
    KeyEntry {
        fingerprint: key.fingerprint.clone(),
        user_ids: key.user_ids.clone(),
        origin: origin.to_owned(),
        keyring,
        validity: level(key.validity).to_owned(),
        owner_trust: level(key.owner_trust).to_owned(),
        algorithm: key.algorithm.clone(),
        created: seconds(key.created),
        expires: seconds(key.expires),
        disabled: key.is_disabled,
        revoked: key.is_revoked,
        expired: key.is_expired,
    }
}

/// A trust level as the wire spells it.
const fn level(level: OwnerTrust) -> &'static str {
    match level {
        OwnerTrust::Unknown => trust::UNKNOWN,
        OwnerTrust::Undefined => trust::UNDEFINED,
        OwnerTrust::Never => trust::NEVER,
        OwnerTrust::Marginal => trust::MARGINAL,
        OwnerTrust::Full => trust::FULL,
        OwnerTrust::Ultimate => trust::ULTIMATE,
    }
}

/// `time` in seconds since the Unix epoch, or 0 when it is unknown or before the epoch.
fn seconds(time: Option<SystemTime>) -> i64 {
    time.and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .and_then(|since| i64::try_from(since.as_secs()).ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_is_sent_in_seconds_and_an_unknown_one_as_zero() {
        let time = UNIX_EPOCH.checked_add(std::time::Duration::from_secs(1_619_456_636));
        assert_eq!(seconds(time), 1_619_456_636);
        assert_eq!(seconds(None), 0);
    }
}
