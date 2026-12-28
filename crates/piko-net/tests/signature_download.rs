//! What happens when a mirror answers a `.sig` request oddly, or has none at all.
//!
//! Hermetic: a `TcpListener` on `127.0.0.1:0` runs in a background thread, and a `TempDir`
//! serves as the sync directory. Two tests need `gpg` on `PATH` to build a throwaway keyring, and
//! fail when it is absent: a skipped test reads as one that passed.
//!
//! # What these exist for
//!
//! ureq turns 4xx and 5xx into `Err`, but returns 3xx as `Ok` with an empty body. So both
//! `fetch` and `fetch_signature` must inspect the HTTP status themselves. On the database side,
//! an unguarded `304` truncates a live database to zero bytes. On the signature side, an empty
//! file reaches GPGME. It comes back as "No data (gpg error 58)", which names the wrong
//! culprit. Nothing is destroyed there, so the refusal is quiet. The refresh simply fails for
//! a reason the user cannot act on.
//!
//! The stale-signature test covers a different question. A repository database changes content
//! under a fixed name. So a `.sig` left from an earlier refresh vouches for bytes that no
//! longer exist. piko and pacman both verify at open, and share `/var/lib/pacman/sync`. A stale
//! file left there makes both reject a database piko installed correctly.

#![expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]

use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::Path,
    process::Command,
};

use piko_net::Refresher;
use piko_sig::{Keyring, Policy};

mod common;
mod connection;

use common::SyncDir;

/// Serves `responses` in order, one per connection, then stops.
fn serve(responses: Vec<Vec<u8>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for response in responses {
            let Ok((mut stream, _)) = listener.accept() else { break };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
            }
            connection::write_closing(&mut stream, &response);
            let _ = stream.flush();
        }
    });
    format!("http://127.0.0.1:{port}")
}

fn ok_response(body: &[u8]) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.extend_from_slice(body);
    out
}

fn not_found() -> Vec<u8> {
    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec()
}

/// Signatures are checked, but a missing one is acceptable. This matches pacman's
/// `DatabaseOptional`.
fn optional() -> Policy {
    Policy { check: true, optional: true, marginal_ok: false, unknown_ok: false }
}

/// `SigLevel = Never`: nothing is checked and no `.sig` is ever requested.
fn never() -> Policy {
    Policy { check: false, optional: true, marginal_ok: false, unknown_ok: false }
}

fn refresh(
    sync: &Path,
    url: &str,
    keyring: Option<&Keyring>,
    policy: Policy,
) -> piko_net::Result<piko_net::Outcome> {
    refresh_from(sync, &[url.to_owned()], keyring, policy)
}

/// [`refresh`] across several mirrors, tried in the order given.
fn refresh_from(
    sync: &Path,
    servers: &[String],
    keyring: Option<&Keyring>,
    policy: Policy,
) -> piko_net::Result<piko_net::Outcome> {
    Refresher::default()
        .refresh(
            sync,
            &common::lock(sync),
            "core",
            servers,
            keyring,
            policy,
            false,
            &piko_net::Cancel::new(),
        )
        .map(|refreshed| refreshed.outcome)
}

/// A repository archive whose one member holds `label`, so two databases differ in their
/// bytes. A refresh dates an unsigned download by reading it as an archive, so the body must
/// be one.
fn database(label: &str) -> Vec<u8> {
    piko_db::fixture::gzip_tar_at(&[("foo-1.0.0-1/desc", label.as_bytes())], 1_787_077_086)
}

/// A throwaway GnuPG home. It lets the test reach "the database is unsigned and that is
/// allowed". `install` insists on a keyring whenever the policy checks at all.
fn keyring() -> (tempfile::TempDir, Keyring) {
    let home = tempfile::tempdir().unwrap();
    std::fs::set_permissions(home.path(), std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .unwrap();
    let output = Command::new("gpg")
        .arg("--homedir")
        .arg(home.path())
        .args([
            "--batch",
            "--pinentry-mode",
            "loopback",
            "--passphrase",
            "",
            // ed25519 so key creation does not wait on entropy.
            "--quick-generate-key",
            "piko test signer <test@example.invalid>",
            "ed25519",
            "sign",
            "never",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let opened = Keyring::open(home.path()).unwrap();
    (home, opened)
}

/// A `304` to a signature request is refused, and the message must name the status.
#[test]
fn a_not_modified_answer_to_a_signature_request_is_reported_as_such() {
    let dir = SyncDir::new();
    let url = serve(vec![
        ok_response(&database("a real database")),
        b"HTTP/1.1 304 Not Modified\r\n\r\n".to_vec(),
    ]);

    let error = refresh(dir.path(), &url, None, optional()).unwrap_err();
    let message = error.to_string();
    assert!(message.contains("304"), "{message}");
    // Nothing landed. Any previous database stays untouched.
    assert!(!dir.path().join("core.db").exists(), "a database was installed anyway");
}

/// A `200` with nothing in it is not "unsigned". The server said it had a signature.
#[test]
fn an_empty_signature_body_is_refused_rather_than_handed_to_the_verifier() {
    let dir = SyncDir::new();
    let url = serve(vec![ok_response(&database("a real database")), ok_response(b"")]);

    let error = refresh(dir.path(), &url, None, optional()).unwrap_err();
    let message = error.to_string();
    assert!(message.contains("empty signature"), "{message}");
    // Specifically not GPGME's "No data", which names the wrong culprit.
    assert!(!message.contains("No data"), "{message}");
    assert!(!dir.path().join("core.db").exists(), "a database was installed anyway");
}

/// The stale `.sig` must go when the server says there is none.
#[test]
fn a_signature_from_a_previous_refresh_is_removed_when_the_server_has_none() {
    let (_home, keyring) = keyring();
    let dir = SyncDir::new();
    std::fs::write(dir.path().join("core.db.sig"), b"a signature for the previous database")
        .unwrap();

    let url = serve(vec![ok_response(&database("a real database")), not_found()]);
    assert_eq!(
        refresh(dir.path(), &url, Some(&keyring), optional()).unwrap(),
        piko_net::Outcome::Updated
    );

    assert_eq!(std::fs::read(dir.path().join("core.db")).unwrap(), database("a real database"));
    assert!(
        !dir.path().join("core.db.sig").exists(),
        "a signature for the previous database survived beside the new one"
    );
}

/// A mirror that serves the database but cannot be asked for its signature loses **both** to the
/// next mirror: the two must come from one server, or a well-behaved mirror could vouch for a
/// hostile one.
///
/// The second mirror's bytes are what must land.
#[test]
fn a_mirror_that_cannot_supply_a_signature_hands_the_whole_file_to_the_next_one() {
    let (_home, keyring) = keyring();
    let dir = SyncDir::new();

    // The first mirror answers the database, then fails the `.sig` with a server error.
    let broken = serve(vec![
        ok_response(&database("the first mirror's database")),
        b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n".to_vec(),
    ]);
    // The second answers both: a database, and "no signature here", which `DatabaseOptional`
    // accepts.
    let working = serve(vec![ok_response(&database("the second mirror's database")), not_found()]);

    let outcome = refresh_from(dir.path(), &[broken, working], Some(&keyring), optional()).unwrap();

    assert_eq!(outcome, piko_net::Outcome::Updated);
    assert_eq!(
        std::fs::read(dir.path().join("core.db")).unwrap(),
        database("the second mirror's database"),
        "the database and its signature came from different mirrors"
    );
}

/// Every mirror failing its `.sig` is still a failed refresh, naming each attempt.
///
/// The fallback above must not turn a repository nobody can serve into a silent success. The
/// error also has to say what each mirror did, not only that none worked.
#[test]
fn a_signature_failure_on_every_mirror_fails_the_refresh() {
    let dir = SyncDir::new();
    let server_error =
        || b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n".to_vec();
    let first = serve(vec![ok_response(&database("a database")), server_error()]);
    let second = serve(vec![ok_response(&database("a database")), server_error()]);

    let error = refresh_from(dir.path(), &[first, second], None, optional()).unwrap_err();
    let message = error.to_string();
    assert!(message.contains("500"), "{message}");
    assert!(!dir.path().join("core.db").exists(), "a database was installed anyway");
}

/// A database that lacks the signature its `SigLevel` requires is downloaded again with it, even
/// from a server that says the database is current.
///
/// It is the state left by a `SigLevel` that was `Never`, and by a refresh cut between its two
/// renames. Every command that opens the database refuses it.
#[test]
fn a_database_without_its_required_signature_is_not_up_to_date() {
    let (home, keyring) = keyring();
    let dir = SyncDir::new();
    let body = database("a real database");
    let dated = |status: &str, body: &[u8]| {
        let mut out = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nLast-Modified: Tue, 18 Aug 2026 18:18:06 \
             GMT\r\n\r\n",
            body.len()
        )
        .into_bytes();
        out.extend_from_slice(body);
        out
    };
    let required = Policy { check: true, optional: false, marginal_ok: false, unknown_ok: false };
    let signed = home.path().join("core.db");
    std::fs::write(&signed, &body).unwrap();
    let output = Command::new("gpg")
        .arg("--homedir")
        .arg(home.path())
        .args(["--batch", "--pinentry-mode", "loopback", "--passphrase", "", "--detach-sign"])
        .arg(&signed)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let signature = std::fs::read(home.path().join("core.db.sig")).unwrap();

    let url = serve(vec![dated("200 OK", &body)]);
    refresh(dir.path(), &url, None, never()).unwrap();
    assert!(!dir.path().join("core.db.sig").exists());

    let url = serve(vec![dated("200 OK", &body), ok_response(&signature)]);
    let outcome = refresh(dir.path(), &url, Some(&keyring), required).unwrap();

    assert_eq!(outcome, piko_net::Outcome::Updated);
    assert_eq!(std::fs::read(dir.path().join("core.db.sig")).unwrap(), signature);

    // With both in place, the request is conditional again.
    let url = serve(vec![dated("304 Not Modified", b"")]);
    let outcome = refresh(dir.path(), &url, Some(&keyring), required).unwrap();
    assert_eq!(outcome, piko_net::Outcome::UpToDate);
}

/// Under `SigLevel = Never` nothing says whether the database is signed, so the file must stay.
#[test]
fn a_signature_is_left_alone_when_the_policy_never_asks_for_one() {
    let dir = SyncDir::new();
    std::fs::write(dir.path().join("core.db.sig"), b"the user's own signature").unwrap();

    // One response only: no `.sig` request is made at all under this policy.
    let url = serve(vec![ok_response(&database("a real database"))]);
    assert_eq!(refresh(dir.path(), &url, None, never()).unwrap(), piko_net::Outcome::Updated);

    assert_eq!(std::fs::read(dir.path().join("core.db.sig")).unwrap(), b"the user's own signature");
}
