//! Work that must not hold the bus: run on a thread of its own, and awaited.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Poll, Waker};

use piko_dbus::Error;

/// The one listing of its kind that runs. Dropping it lets the next one run.
///
/// A listing reads the system as root, and a caller may need no password for it. One at a time
/// keeps a caller from making the service read the same files on many threads at once.
#[derive(Debug)]
pub(crate) struct Listing(Arc<AtomicBool>);

impl Listing {
    /// Starts a listing, when `running` says none runs. `what` names what is listed, for the
    /// error.
    ///
    /// # Errors
    ///
    /// [`Error::Busy`] while another listing of `running` runs.
    pub(crate) fn start(running: &Arc<AtomicBool>, what: &str) -> Result<Self, Error> {
        running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| Self(Arc::clone(running)))
            .map_err(|_| Error::Busy(format!("{what} are being listed for another caller")))
    }
}

impl Drop for Listing {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Runs `work` on its own thread, and waits for it without blocking the bus.
///
/// # Errors
///
/// [`Error::Busy`] when the thread cannot be started, or when it ends without an answer.
pub(crate) async fn off_the_bus<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Error> {
    let slot = Arc::new(Mutex::new(Slot { value: None, ended: false, waker: None }));
    let filled = Filled(Arc::clone(&slot));
    std::thread::Builder::new()
        .name("piko-pending".to_owned())
        .spawn(move || {
            let value = work();
            filled.0.lock().unwrap_or_else(PoisonError::into_inner).value = Some(value);
            drop(filled);
        })
        .map_err(|error| Error::Busy(format!("the work could not be started: {error}")))?;
    std::future::poll_fn(|context| {
        let mut slot = slot.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(value) = slot.value.take() {
            return Poll::Ready(Ok(value));
        }
        if slot.ended {
            return Poll::Ready(Err(Error::Busy("the work ended without an answer".to_owned())));
        }
        slot.waker = Some(context.waker().clone());
        Poll::Pending
    })
    .await
}

/// Where the thread of [`off_the_bus`] leaves its answer.
struct Slot<T> {
    value: Option<T>,
    /// The thread is done, with an answer or without one.
    ended: bool,
    waker: Option<Waker>,
}

/// Marks the slot ended when the thread is done, even when it unwinds.
struct Filled<T>(Arc<Mutex<Slot<T>>>);

impl<T> Drop for Filled<T> {
    fn drop(&mut self) {
        let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        slot.ended = true;
        if let Some(waker) = slot.waker.take() {
            waker.wake();
        }
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;

    /// A second listing waits for the first to end, and then runs.
    #[test]
    fn one_listing_runs_at_a_time() {
        let running = Arc::new(AtomicBool::new(false));
        let first = Listing::start(&running, "the keys").unwrap();
        assert!(matches!(Listing::start(&running, "the keys"), Err(Error::Busy(_))));
        drop(first);
        assert!(Listing::start(&running, "the keys").is_ok());
    }
}
