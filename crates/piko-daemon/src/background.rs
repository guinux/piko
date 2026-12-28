//! Work that must not hold the bus: run on a thread of its own, and awaited.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Poll, Waker};

use piko_dbus::Error;

/// One of the runs of a kind of work that may run at once. Dropping it lets another run.
///
/// The work reads the system as root, and a caller may need no password for it. A bound keeps a
/// caller from making the service read the same files on many threads at once.
#[derive(Debug)]
pub(crate) struct Slot(Arc<AtomicUsize>);

impl Slot {
    /// Takes a slot, when fewer than `limit` of `taken` run. `busy` is the message of the
    /// refusal.
    ///
    /// # Errors
    ///
    /// [`Error::Busy`] while `limit` runs of `taken` run.
    pub(crate) fn take(taken: &Arc<AtomicUsize>, limit: usize, busy: &str) -> Result<Self, Error> {
        let mut running = taken.load(Ordering::Acquire);
        loop {
            if running >= limit {
                return Err(Error::Busy(busy.to_owned()));
            }
            let more = running.saturating_add(1);
            match taken.compare_exchange_weak(running, more, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return Ok(Self(Arc::clone(taken))),
                Err(now) => running = now,
            }
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        // Each slot added one, so the count is at least one here and never wraps.
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Runs `work` on a thread of its own, named `name`, and waits for it without blocking the bus.
///
/// # Errors
///
/// [`Error::Failed`] when the thread cannot be started, or when it ends without an answer.
pub(crate) async fn off_the_bus<T: Send + 'static>(
    name: &str,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Error> {
    let answer = Arc::new(Mutex::new(Answer { value: None, ended: false, waker: None }));
    let filled = Filled(Arc::clone(&answer));
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            let value = work();
            filled.0.lock().unwrap_or_else(PoisonError::into_inner).value = Some(value);
            drop(filled);
        })
        .map_err(|error| Error::Failed(format!("the work could not be started: {error}")))?;
    std::future::poll_fn(|context| {
        let mut answer = answer.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(value) = answer.value.take() {
            return Poll::Ready(Ok(value));
        }
        if answer.ended {
            return Poll::Ready(Err(Error::Failed("the work ended without an answer".to_owned())));
        }
        answer.waker = Some(context.waker().clone());
        Poll::Pending
    })
    .await
}

/// Where the thread of [`off_the_bus`] leaves its answer.
struct Answer<T> {
    value: Option<T>,
    /// The thread is done, with an answer or without one.
    ended: bool,
    waker: Option<Waker>,
}

/// Marks the answer ended when the thread is done, even when it unwinds.
struct Filled<T>(Arc<Mutex<Answer<T>>>);

impl<T> Drop for Filled<T> {
    fn drop(&mut self) {
        let mut answer = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        answer.ended = true;
        if let Some(waker) = answer.waker.take() {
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
        let running = Arc::new(AtomicUsize::new(0));
        let first = Slot::take(&running, 1, "busy").unwrap();
        assert!(matches!(Slot::take(&running, 1, "busy"), Err(Error::Busy(_))));
        drop(first);
        assert!(Slot::take(&running, 1, "busy").is_ok());
    }

    /// Work that panics is a fault of the service, not a reason to call again.
    #[test]
    fn work_that_panics_is_a_failure() {
        let answer = zbus::block_on(off_the_bus("panics", || {
            std::panic::resume_unwind(Box::new("the work failed"))
        }));
        assert!(matches!(answer, Err::<(), _>(Error::Failed(_))), "{answer:?}");
    }

    /// The reads of the pending files run a few at a time.
    #[test]
    fn the_reads_run_within_their_bound() {
        let running = Arc::new(AtomicUsize::new(0));
        let slots: Vec<Slot> = (0..piko_dbus::MAX_READS)
            .map(|_| Slot::take(&running, piko_dbus::MAX_READS, "busy").unwrap())
            .collect();
        assert!(Slot::take(&running, piko_dbus::MAX_READS, "busy").is_err());
        drop(slots);
        assert_eq!(running.load(Ordering::Acquire), 0);
    }
}
