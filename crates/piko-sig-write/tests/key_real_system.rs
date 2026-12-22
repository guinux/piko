//! Exercises the one operation the hermetic unit tests deliberately avoid: generating a real
//! RSA-4096 master key, the way `piko key init` actually does it.
//!
//! `#[ignore]`d for the same reason `piko-db/tests/real_system.rs` is. It has a real cost and
//! a real environment dependency, a functioning `gpg-agent`. Every `cargo test` run should not
//! pay for that. Run it explicitly with `cargo test --workspace -- --ignored`.

#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "a failing assertion in a test should abort it loudly"
)]

use piko_sig_write::{KeyringAdmin, OwnerTrust};

#[test]
#[ignore = "generates a real RSA-4096 key; run with --ignored"]
fn init_generates_a_usable_rsa4096_master_key() {
    let home = tempfile::tempdir().unwrap();

    let (admin, outcome) = KeyringAdmin::init(home.path()).unwrap();
    assert!(outcome.master_key_created, "a fresh directory must generate a new master key");

    let keys = admin.list_keys().unwrap();
    assert_eq!(keys.len(), 1, "{keys:?}");
    let master = &keys[0];
    assert!(
        master.user_ids.iter().any(|uid| uid.contains("piko@localhost")),
        "the master key must carry piko's own identity: {:?}",
        master.user_ids
    );
    assert!(!master.is_disabled);
    assert!(!master.is_revoked);
    assert!(!master.is_expired);

    // No expiry date at all, not merely one in the future. The master key roots every trust
    // path in the keyring, so its expiry would make every package unverifiable.
    let mut context = piko_sig::open_context(home.path()).unwrap();
    let secret = context.find_secret_keys(["piko@localhost"]).unwrap().next().unwrap().unwrap();
    assert!(secret.primary_key().unwrap().never_expires(), "the master key must never expire");

    let (_, second) = KeyringAdmin::init(home.path()).unwrap();
    assert!(!second.master_key_created, "a second init must find the existing master key");
}

/// `trustdb.gpg` holds every ownertrust. Without it, the master key makes no key valid, so `init`
/// generates another one, and a second `lsign` makes the key of the user valid again.
#[test]
#[ignore = "generates two real RSA-4096 keys; run with --ignored"]
fn init_replaces_a_master_key_that_lost_its_trust() {
    let home = tempfile::tempdir().unwrap();
    let vendor = tempfile::tempdir().unwrap();
    let mut context = piko_sig::open_context(vendor.path()).unwrap();
    let flags = gpgme::CreateKeyFlags::SIGN | gpgme::CreateKeyFlags::NOPASSWD;
    let generated = context
        .create_key_with_flags(
            "added <added@example.invalid>",
            "ed25519",
            std::time::Duration::ZERO,
            flags,
        )
        .unwrap();
    let added = generated.fingerprint().unwrap().to_owned();
    let key = context.get_key(&added).unwrap();
    let mut exported = gpgme::Data::new().unwrap();
    context.export_keys([&key], gpgme::ExportMode::empty(), &mut exported).unwrap();
    let file = vendor.path().join("added.gpg");
    std::fs::write(&file, exported.try_into_bytes().unwrap()).unwrap();

    let (admin, _) = KeyringAdmin::init(home.path()).unwrap();
    admin.import(&file).unwrap();
    assert!(admin.lsign(&added).unwrap());
    let validity = || admin.describe_key(&added).unwrap().validity;
    assert_eq!(validity(), OwnerTrust::Full);

    std::fs::remove_file(home.path().join("trustdb.gpg")).unwrap();
    assert_eq!(validity(), OwnerTrust::Unknown);

    let (_, outcome) = KeyringAdmin::init(home.path()).unwrap();
    assert!(outcome.master_key_created && outcome.master_key_replaced, "{outcome:?}");
    assert!(admin.lsign(&added).unwrap(), "the new master key has not signed it yet");
    assert_eq!(validity(), OwnerTrust::Full);

    let (_, again) = KeyringAdmin::init(home.path()).unwrap();
    assert!(!again.master_key_created, "the new master key is found: {again:?}");
}
