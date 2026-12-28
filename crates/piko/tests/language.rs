//! A command prints its errors in the language of the user.
//!
//! An error that `output::describe` does not know renders as its `Display`, which is English. No
//! test that compares English text sees the difference.

#![expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]

use std::path::Path;
use std::process::Command;

/// What `piko` prints on stderr for `args`, in French, on a system in `dir` with no package and
/// the `LogFile` `log`.
fn error_in_french(dir: &Path, log: &Path, args: &[&str]) -> String {
    std::fs::create_dir_all(dir.join("local")).unwrap();
    std::fs::write(dir.join("local/ALPM_DB_VERSION"), "9\n").unwrap();
    let config = dir.join("pacman.conf");
    std::fs::write(
        &config,
        format!(
            "[options]\nArchitecture = x86_64\nDBPath = {}\nLogFile = {}\nSigLevel = Never\n",
            dir.display(),
            log.display()
        ),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_piko"))
        .env("LC_ALL", "fr_FR.UTF-8")
        .env_remove("LANGUAGE")
        .arg("--config")
        .arg(&config)
        .args(args)
        .output()
        .unwrap();
    assert!(!output.status.success(), "{args:?}");
    String::from_utf8(output.stderr).unwrap()
}

#[test]
fn a_history_that_cannot_be_read_is_reported_in_the_language_of_the_user() {
    let dir = tempfile::tempdir().unwrap();
    // A directory is no log, even for root.
    let log = dir.path().join("log");
    std::fs::create_dir(&log).unwrap();
    for args in [&["history"][..], &["plan", "--undo"]] {
        let error = error_in_french(dir.path(), &log, args);
        assert!(error.contains("impossible de lire l'historique"), "{args:?}: {error}");
        assert!(error.contains(log.to_str().unwrap()), "{args:?}: {error}");
    }
}

#[test]
fn an_undo_that_is_refused_says_why_in_the_language_of_the_user() {
    let dir = tempfile::tempdir().unwrap();
    let error = error_in_french(dir.path(), &dir.path().join("missing"), &["plan", "--undo"]);
    assert!(error.contains("aucune transaction"), "{error}");
}
