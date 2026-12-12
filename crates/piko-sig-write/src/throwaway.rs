//! A keyring for one unit test, removed at the end of the test.

use std::{ops::Deref, os::unix::fs::PermissionsExt as _, time::Duration};

use tempfile::TempDir;

use crate::admin::{KeyringAdmin, MASTER_KEY_USERID};

/// A [`KeyringAdmin`] that owns its keyring directory.
///
/// GnuPG starts a `gpg-agent` for each keyring, and the agent exits only when the directory is
/// removed. A test that keeps the directory leaves a process that holds an `inotify` instance,
/// and the kernel gives each user a bounded number of them.
#[derive(Debug)]
pub(crate) struct ThrowawayAdmin {
    admin: KeyringAdmin,
    _home: TempDir,
}

impl Deref for ThrowawayAdmin {
    type Target = KeyringAdmin;

    fn deref(&self) -> &KeyringAdmin {
        &self.admin
    }
}

impl ThrowawayAdmin {
    /// A keyring whose master key is ed25519, not `init`'s real RSA-4096. This exercises every
    /// real GPGME operation `init`/`lsign`/`set_owner_trust`/`disable`/`delete`/`list_keys`
    /// drive, without RSA-4096's wall-clock cost. `init`'s own key generation is covered
    /// separately, `#[ignore]`d, in `tests/key_real_system.rs`.
    ///
    /// `None` if GnuPG cannot be reached at all here, the same graceful skip
    /// `piko-sig/tests/signed_database.rs` uses.
    pub(crate) fn new() -> Option<Self> {
        let home = private_dir()?;
        piko_sig::open_context(home.path())
            .ok()?
            .create_key_with_flags(
                MASTER_KEY_USERID,
                "ed25519",
                Duration::ZERO,
                gpgme::CreateKeyFlags::CERT | gpgme::CreateKeyFlags::NOPASSWD,
            )
            .ok()?;
        let admin = KeyringAdmin::open(home.path()).ok()?;
        Some(Self { admin, _home: home })
    }
}

/// An empty keyring directory, at the mode GnuPG wants for one.
pub(crate) fn private_dir() -> Option<TempDir> {
    let home = tempfile::tempdir().ok()?;
    std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o700)).ok()?;
    Some(home)
}
