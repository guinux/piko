//! Runs `piko key` against a throwaway keyring.
//!
//! Only the real process reaches two of the behaviors here. The confirmation prompt reads
//! `std::io::stdin()` directly, so an answer needs a child process and a pipe. The default
//! value of `--secret` is a fact about argument parsing, which no library test can observe.
//!
//! Every test fails if GnuPG cannot be reached, as `piko-sig-write`'s own tests do. The keys
//! are ed25519, not `init`'s RSA-4096. These tests exercise the CLI's decisions, not key
//! generation, and `key_real_system.rs` already covers key generation.

#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "a failing assertion in a test should abort it loudly"
)]

use std::{
    io::Write as _,
    os::unix::fs::PermissionsExt as _,
    process::{Command, Output, Stdio},
    time::Duration,
};

use tempfile::TempDir;

/// A `piko` command in English, whatever the locale of the machine. The tests compare its
/// output with English text.
fn piko_command() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_piko"));
    command.env("LC_ALL", "C");
    command
}

/// The same value as `piko_sig_write::admin::MASTER_KEY_USERID`, which is `pub(crate)`.
/// Repeated here rather than exported. These tests must not be able to change the library's
/// own identity string.
const MASTER_KEY_USERID: &str = "piko Local Keyring Master Key <piko@localhost>";

/// Builds a keyring with piko's master key, and one imported public key per entry in
/// `foreign`.
///
/// Returns the keyring directory and the foreign fingerprints, in the order given.
fn keyring(foreign: &[&str]) -> (TempDir, Vec<String>) {
    let home = new_home();
    let mut context = piko_sig::open_context(home.path()).unwrap();
    context
        .create_key_with_flags(
            MASTER_KEY_USERID,
            "ed25519",
            Duration::ZERO,
            gpgme::CreateKeyFlags::CERT | gpgme::CreateKeyFlags::NOPASSWD,
        )
        .unwrap();

    let mut fingerprints = Vec::with_capacity(foreign.len());
    for user_id in foreign {
        // This generates each foreign key in its own keyring, and imports only its public
        // key. The admin keyring therefore holds no secret key for it. Otherwise `delete`
        // would refuse it, and the `--secret` test below would test nothing.
        let vendor_home = new_home();
        let mut vendor = piko_sig::open_context(vendor_home.path()).unwrap();
        let generated = vendor
            .create_key_with_flags(
                *user_id,
                "ed25519",
                Duration::ZERO,
                gpgme::CreateKeyFlags::SIGN | gpgme::CreateKeyFlags::NOPASSWD,
            )
            .unwrap();
        let fingerprint = generated.fingerprint().unwrap().to_owned();
        let key = vendor.get_key(&fingerprint).unwrap();
        let mut exported = gpgme::Data::new().unwrap();
        vendor.export_keys([&key], gpgme::ExportMode::empty(), &mut exported).unwrap();
        context.import(exported.try_into_bytes().unwrap()).unwrap();
        fingerprints.push(fingerprint);
    }
    (home, fingerprints)
}

/// Creates a new GnuPG home directory at mode `0700`.
///
/// The caller holds it for as long as it uses the keyring. GnuPG keeps an agent running against
/// it, and the agent exits only when the directory is removed.
fn new_home() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

/// Runs `piko key --gpgdir <home> <args…>` and writes `stdin` to the confirmation prompt.
fn run(home: &TempDir, args: &[&str], stdin: &str) -> Output {
    let mut child = piko_command()
        .arg("key")
        .arg("--gpgdir")
        .arg(home.path())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
    child.wait_with_output().unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// A decline answers for one key, not for the whole command line. piko must still offer
/// every key named after it.
#[test]
fn declining_one_key_skips_only_that_key() {
    let (home, keys) = keyring(&["first <one@example.invalid>", "second <two@example.invalid>"]);
    let (first, second) = (&keys[0], &keys[1]);

    let output = run(&home, &["lsign-key", first, second], "n\ny\n");
    let printed = stdout(&output);

    assert!(printed.contains(&format!("Skipped {first}")), "{printed}");
    assert!(printed.contains(&format!("Locally signed {second}")), "{printed}");
    assert!(!printed.contains(&format!("Locally signed {first}")), "{printed}");
    // A decline is not a failure here, unlike a declined transaction: it answers for one key.
    assert!(output.status.success(), "{output:?}");
}

/// A closed stdin declines every prompt. piko signs nothing, and reports no error.
#[test]
fn an_unattended_run_declines_rather_than_proceeding() {
    let (home, keys) = keyring(&["lone <lone@example.invalid>"]);

    let output = run(&home, &["lsign-key", &keys[0]], "");
    let printed = stdout(&output);

    assert!(printed.contains(&format!("Skipped {}", keys[0])), "{printed}");
    assert!(output.status.success(), "{output:?}");
}

/// `--secret` defaults to off, so piko refuses its own master key and names it in the error.
/// That key signs every local certification in the keyring. pacman-key's `--delete` deletes
/// public keys only, for the same reason (`pacman-key.sh.in:392`).
#[test]
fn delete_refuses_a_secret_key_without_the_secret_flag() {
    let (home, _) = keyring(&[]);
    let master = master_fingerprint(&home);

    let output = run(&home, &["delete", &master, "--noconfirm"], "");
    let message = String::from_utf8_lossy(&output.stderr);

    assert!(!output.status.success(), "{output:?}");
    assert!(message.contains("has a secret key"), "{message}");
    assert!(message.contains("--secret"), "{message}");

    let listed = stdout(&run(&home, &["list-keys"], ""));
    assert!(listed.contains(&master), "the master key must survive: {listed}");
}

/// A key with no secret key still deletes without the flag.
#[test]
fn delete_still_removes_a_public_key_without_the_secret_flag() {
    let (home, keys) = keyring(&["doomed <doomed@example.invalid>"]);

    let output = run(&home, &["delete", &keys[0], "--noconfirm"], "");
    assert!(output.status.success(), "{output:?}");

    let listed = stdout(&run(&home, &["list-keys"], ""));
    assert!(!listed.contains(&keys[0]), "{listed}");
}

/// GnuPG creates `.gpg-v21-migrated` with the mode the umask gives, and piko refuses a keyring with a
/// file its group can write.
#[test]
fn init_under_a_loose_umask_leaves_a_keyring_piko_opens() {
    let (home, _) = keyring(&[]);
    let migrated = home.path().join(".gpg-v21-migrated");
    let _ = std::fs::remove_file(&migrated);

    let init = Command::new("sh")
        .args(["-c", "umask 002; exec \"$@\"", "sh", env!("CARGO_BIN_EXE_piko")])
        .args(["key", "--gpgdir"])
        .arg(home.path())
        .arg("init")
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    assert!(init.status.success(), "{init:?}");
    assert!(migrated.exists(), "the fixture must make GnuPG create the file");

    let listed = run(&home, &["list-keys"], "");
    assert!(listed.status.success(), "{listed:?}");
}

/// The name of the detached signature [`signed_file`] writes.
const SIGNATURE: &str = "payload.txt.sig";

/// Builds a keyring, and a file signed by a vendor key that keyring knows but does not trust.
///
/// Returns the keyring directory, a directory that holds the detached signature as
/// [`SIGNATURE`], and the vendor fingerprint. The signed file sits next to the signature, so
/// `piko key verify <sig>` finds it on its own.
fn signed_file() -> (TempDir, TempDir, String) {
    let home = new_home();
    let mut context = piko_sig::open_context(home.path()).unwrap();
    context
        .create_key_with_flags(
            MASTER_KEY_USERID,
            "ed25519",
            Duration::ZERO,
            gpgme::CreateKeyFlags::CERT | gpgme::CreateKeyFlags::NOPASSWD,
        )
        .unwrap();

    let vendor_home = new_home();
    let mut vendor = piko_sig::open_context(vendor_home.path()).unwrap();
    let generated = vendor
        .create_key_with_flags(
            "vendor <vendor@example.invalid>",
            "ed25519",
            Duration::ZERO,
            gpgme::CreateKeyFlags::SIGN | gpgme::CreateKeyFlags::NOPASSWD,
        )
        .unwrap();
    let fingerprint = generated.fingerprint().unwrap().to_owned();
    let key = vendor.get_key(&fingerprint).unwrap();

    let mut exported = gpgme::Data::new().unwrap();
    vendor.export_keys([&key], gpgme::ExportMode::empty(), &mut exported).unwrap();
    context.import(exported.try_into_bytes().unwrap()).unwrap();

    let signed = tempfile::tempdir().unwrap();
    std::fs::write(signed.path().join("payload.txt"), b"signed content").unwrap();
    vendor.add_signer(&key).unwrap();
    let mut detached = gpgme::Data::new().unwrap();
    vendor.sign_detached(&b"signed content"[..], &mut detached).unwrap();
    std::fs::write(signed.path().join(SIGNATURE), detached.try_into_bytes().unwrap()).unwrap();

    (home, signed, fingerprint)
}

/// `verify` reports piko's verdict, not GnuPG's. A valid signature from a key nobody trusts
/// must fail, because `piko install` would refuse the same signature.
#[test]
fn verify_refuses_a_valid_signature_from_an_untrusted_key() {
    let (home, signed, fingerprint) = signed_file();
    let signature = signed.path().join(SIGNATURE);

    let output = run(&home, &["verify", signature.to_str().unwrap()], "");
    let printed = stdout(&output);
    let message = String::from_utf8_lossy(&output.stderr);

    // The status line still reports what GnuPG found, before the verdict.
    let line = format!("Signature from {fingerprint}: valid (trust: unknown)");
    assert!(printed.contains(&line), "{printed}");
    assert!(!output.status.success(), "{output:?}");
    assert!(message.contains("unknown trust"), "{message}");
}

/// The counterpart. `lsign-key` establishes the trust path, and `verify` then accepts.
#[test]
fn verify_accepts_a_signature_once_the_key_is_locally_signed() {
    let (home, signed, fingerprint) = signed_file();
    let signature = signed.path().join(SIGNATURE);
    assert!(run(&home, &["lsign-key", &fingerprint, "--noconfirm"], "").status.success());

    let output = run(&home, &["verify", signature.to_str().unwrap()], "");
    assert!(output.status.success(), "{output:?} {}", stdout(&output));
    assert!(stdout(&output).contains("valid (trust: full)"), "{}", stdout(&output));
}

/// GnuPG resolves the patterns, so an email address and a lowercase fingerprint both work.
/// A substring filter over the fingerprint alone matches neither.
#[test]
fn list_keys_accepts_every_pattern_gnupg_accepts() {
    let (home, keys) = keyring(&["listed <listed@example.invalid>"]);
    let fingerprint = &keys[0];

    for pattern in [fingerprint.as_str(), &fingerprint.to_lowercase(), "listed@example.invalid"] {
        let output = run(&home, &["list-keys", pattern], "");
        assert!(output.status.success(), "{pattern}: {output:?}");
        assert!(stdout(&output).contains(fingerprint), "{pattern}: {}", stdout(&output));
    }
}

/// A pattern that matches nothing is a failure, so a script can test for it. An empty keyring
/// with no pattern given is not.
#[test]
fn list_keys_fails_only_when_a_named_pattern_matches_nothing() {
    let (home, _) = keyring(&[]);

    let missing = run(&home, &["list-keys", "absent@example.invalid"], "");
    assert!(!missing.status.success(), "{missing:?}");
    assert!(stdout(&missing).contains("No matching keys"), "{}", stdout(&missing));

    // No pattern given: the master key is listed, and the command succeeds.
    assert!(run(&home, &["list-keys"], "").status.success());
}

/// The listing groups the keys by where their trust comes from, the keys the user added first,
/// and gives the validity of each in words.
#[test]
fn list_keys_groups_the_keys_by_where_their_trust_comes_from() {
    let (home, keys) = keyring(&[
        "other <other@example.invalid>",
        "vendor <vendor@example.invalid>",
        "added <added@example.invalid>",
    ]);
    let (other, vendor, added) = (&keys[0], &keys[1], &keys[2]);
    let master = master_fingerprint(&home);
    let keyrings = tempfile::tempdir().unwrap();
    std::fs::write(keyrings.path().join("distro.gpg"), b"").unwrap();
    std::fs::write(keyrings.path().join("distro-trusted"), format!("{vendor}:4:\n")).unwrap();
    assert!(run(&home, &["lsign-key", added, "--noconfirm"], "").status.success());

    let listing = ["--keyring-dir", keyrings.path().to_str().unwrap(), "list-keys"];
    let output = run(&home, &listing, "");
    let printed = stdout(&output);
    assert!(output.status.success(), "{output:?}");

    // The headings and the fingerprints are the lines with no indentation.
    let lines: Vec<&str> =
        printed.lines().filter(|line| !line.is_empty() && !line.starts_with(' ')).collect();
    let added_line = format!("{added} [locally signed]");
    assert_eq!(
        lines,
        [
            "Keys you added:",
            added_line.as_str(),
            "Master keys of distro:",
            vendor.as_str(),
            "The keyring's own key:",
            master.as_str(),
            "Packager keys and other keys:",
            other.as_str(),
        ],
        "{printed}"
    );
    for trust in ["full, owner trust: unknown", "ultimate, owner trust: ultimate"] {
        assert!(printed.contains(&format!("  Validity: {trust}")), "{printed}");
    }
    assert!(printed.contains("  ed25519, created "), "{printed}");
    assert!(printed.contains(", expires "), "{printed}");

    // A pattern lists fewer keys, and changes the group of none.
    let one = stdout(&run(&home, &[&listing[..], &["added@example.invalid"]].concat(), ""));
    assert!(one.starts_with(&format!("Keys you added:\n{added_line}\n")), "{one}");
    assert!(!one.contains(&master), "{one}");
}

fn master_fingerprint(home: &TempDir) -> String {
    let mut context = piko_sig::open_context(home.path()).unwrap();
    let key = context.find_secret_keys(["piko@localhost"]).unwrap().next().unwrap().unwrap();
    key.fingerprint().unwrap().to_owned()
}
