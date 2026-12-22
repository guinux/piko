//! Runs a unit test again in a process where the system refuses every new thread.

use std::process::Command;

/// Set in the process that [`active`] starts.
const MARK: &str = "PIKO_TEST_REFUSED_THREADS";

/// Whether this process refuses every new thread.
///
/// When it does not, this runs the test `name` (its full path in this crate) in a process that
/// does, checks that it passed, and returns `false`: the caller then has nothing left to do.
///
/// `RUST_MIN_STACK` asks for a stack larger than the address space, so `std` cannot map it, for
/// any user. A limit on the number of processes would not stop root. With one test thread, the
/// test harness runs the test on its main thread.
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
pub(crate) fn active(name: &str) -> bool {
    if std::env::var_os(MARK).is_some() {
        assert!(std::thread::Builder::new().spawn(|| {}).is_err(), "a thread started");
        return true;
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .args([name, "--exact", "--test-threads=1", "--nocapture"])
        .env(MARK, "1")
        .env("RUST_MIN_STACK", (1_u64 << 62).to_string())
        .output()
        .unwrap();
    let printed = String::from_utf8_lossy(&output.stdout);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && printed.contains("1 passed"), "{printed}\n{errors}");
    false
}
