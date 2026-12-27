//! The keyrings of one unit test, removed at the end of the test.
//!
//! A fixture that GnuPG cannot build fails the test. A test that skips reads as one that passed, and
//! nothing in this crate works without GnuPG.

#![expect(clippy::unwrap_used, reason = "a failing step of a fixture should abort the test loudly")]

use std::{ops::Deref, os::unix::fs::PermissionsExt as _, path::Path, time::Duration};

use tempfile::{TempDir, TempPath};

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
    /// A keyring whose master key is ed25519, not `init`'s real RSA-4096, whose generation is slow.
    /// `tests/key_real_system.rs` covers that generation.
    pub(crate) fn new() -> Self {
        Self::with_agent_conf("")
    }

    /// As [`Self::new`], whose agent reads `agent_conf` as its `gpg-agent.conf`.
    pub(crate) fn with_agent_conf(agent_conf: &str) -> Self {
        let home = private_dir();
        if !agent_conf.is_empty() {
            let path = home.path().join("gpg-agent.conf");
            std::fs::write(&path, agent_conf).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        piko_sig::open_context(home.path())
            .unwrap()
            .create_key_with_flags(
                MASTER_KEY_USERID,
                "ed25519",
                Duration::ZERO,
                gpgme::CreateKeyFlags::CERT | gpgme::CreateKeyFlags::NOPASSWD,
            )
            .unwrap();
        let admin = KeyringAdmin::open(home.path()).unwrap();
        Self { admin, _home: home }
    }
}

/// An empty keyring directory, at the mode GnuPG wants for one.
pub(crate) fn private_dir() -> TempDir {
    let home = tempfile::tempdir().unwrap();
    std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    home
}

/// A vendor: a master key, and a packager key it certifies.
#[derive(Debug)]
pub(crate) struct Vendor {
    home: TempDir,
    /// The fingerprint of the master key.
    pub(crate) master: String,
    /// The fingerprint of the packager key.
    pub(crate) packager: String,
}

/// A file with its `.sig` beside it.
#[derive(Debug)]
pub(crate) struct SignedFile {
    directory: TempDir,
}

impl SignedFile {
    /// The signed file.
    pub(crate) fn path(&self) -> std::path::PathBuf {
        self.directory.path().join("signed")
    }
}

impl Vendor {
    pub(crate) fn new() -> Self {
        let home = private_dir();
        let mut context = piko_sig::open_context(home.path()).unwrap();
        let mut generate = |user_id, usage| {
            let flags = usage | gpgme::CreateKeyFlags::NOPASSWD;
            let key = context.create_key_with_flags(user_id, "ed25519", Duration::ZERO, flags);
            key.unwrap().fingerprint().unwrap().to_owned()
        };
        let master =
            generate("vendor master <master@example.invalid>", gpgme::CreateKeyFlags::CERT);
        let packager = generate("packager <packager@example.invalid>", gpgme::CreateKeyFlags::SIGN);
        let signer = context.get_key(&master).unwrap();
        let certified = context.get_key(&packager).unwrap();
        context.add_signer(&signer).unwrap();
        context
            .sign_key_with_flags(
                &certified,
                std::iter::empty::<String>(),
                Duration::ZERO,
                gpgme::KeySigningFlags::empty(),
            )
            .unwrap();
        Self { home, master, packager }
    }

    /// The public keys `fingerprints`, exported to one file that a `populate` accepts.
    pub(crate) fn exported(&self, fingerprints: &[&str]) -> TempPath {
        let mut context = piko_sig::open_context(self.home.path()).unwrap();
        let keys: Vec<_> = fingerprints.iter().map(|key| context.get_key(*key).unwrap()).collect();
        let mut exported = gpgme::Data::new().unwrap();
        context.export_keys(&keys, gpgme::ExportMode::empty(), &mut exported).unwrap();
        let path = tempfile::NamedTempFile::new().unwrap().into_temp_path();
        std::fs::write(&path, exported.try_into_bytes().unwrap()).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        path
    }

    /// The certificate that revokes the key `fingerprint`. GnuPG writes it with the key, behind a
    /// `:` that keeps it from being imported by accident.
    pub(crate) fn revocation_certificate(&self, fingerprint: &str) -> String {
        let path = self.home.path().join("openpgp-revocs.d").join(format!("{fingerprint}.rev"));
        std::fs::read_to_string(path).unwrap().replace(":-----BEGIN", "-----BEGIN")
    }

    /// Adds a signing subkey to the key `fingerprint`, and returns the fingerprint of the subkey.
    pub(crate) fn add_subkey(&self, fingerprint: &str) -> String {
        let mut context = piko_sig::open_context(self.home.path()).unwrap();
        let key = context.get_key(fingerprint).unwrap();
        let flags = gpgme::CreateKeyFlags::SIGN | gpgme::CreateKeyFlags::NOPASSWD;
        let added = context.create_subkey_with_flags(&key, "ed25519", Duration::ZERO, flags);
        added.unwrap().fingerprint().unwrap().to_owned()
    }

    /// Revokes the key `fingerprint`.
    pub(crate) fn revoke(&self, fingerprint: &str) {
        let certificate = self.revocation_certificate(fingerprint);
        let mut context = piko_sig::open_context(self.home.path()).unwrap();
        context.import(certificate.as_bytes()).unwrap();
        assert!(context.get_key(fingerprint).unwrap().is_revoked());
    }

    /// A file the packager key signs.
    pub(crate) fn signed_file(&self) -> SignedFile {
        let file = SignedFile { directory: tempfile::tempdir().unwrap() };
        let contents = b"a package";
        std::fs::write(file.path(), contents).unwrap();
        let mut context = piko_sig::open_context(self.home.path()).unwrap();
        let packager = context.get_key(&self.packager).unwrap();
        context.add_signer(&packager).unwrap();
        let mut signature = gpgme::Data::new().unwrap();
        context.sign_detached(&contents[..], &mut signature).unwrap();
        let path = piko_sig::signature_path(&file.path());
        std::fs::write(path, signature.try_into_bytes().unwrap()).unwrap();
        file
    }
}

/// Runs `reader` while nothing directly in the keyring `home` can be written, as for a user who
/// is not its owner. The modes have no effect for root.
pub(crate) fn read_only<T>(home: &Path, reader: impl FnOnce() -> T) -> T {
    let chmod = |path: &Path, mode| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    let files: Vec<_> = std::fs::read_dir(home)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_file())
        .collect();
    for file in &files {
        chmod(file, 0o444);
    }
    chmod(home, 0o555);
    let result = reader();
    chmod(home, 0o700);
    for file in &files {
        chmod(file, 0o644);
    }
    result
}
