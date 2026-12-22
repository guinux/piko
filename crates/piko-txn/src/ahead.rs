//! Checks each package as soon as it is downloaded, while the others still arrive.
//!
//! A download waits for the network, and a check uses the processor, so the two overlap well.
//! What runs early is the same check, with the same rules, and it only fills a slot. The ordered
//! passes of the caller read the slots afterwards, and run what is missing. So they report the
//! same refusal, for the same package, whether a check ran early or not.

use std::sync::{
    Mutex, OnceLock, PoisonError,
    atomic::{AtomicBool, Ordering},
    mpsc,
};

use alpm_types::PackageFileName;

use crate::{
    error::Result,
    source::{Location, PackageSource},
    transaction::{Rules, Validation},
};

/// One package to install: where its file is, and what its validation found.
#[derive(Debug)]
pub(crate) struct Candidate<'a> {
    pub(crate) package: &'a PackageFileName,
    /// Where the file is, once something located it. Set once, so that every check reads the
    /// file that was validated.
    location: OnceLock<Location>,
    /// What [`Self::validate`] found.
    validation: OnceLock<Result<Validation>>,
}

impl<'a> Candidate<'a> {
    /// A package that nothing located yet.
    pub(crate) const fn new(package: &'a PackageFileName) -> Self {
        Self { package, location: OnceLock::new(), validation: OnceLock::new() }
    }

    /// Where the file is, if it was located.
    pub(crate) fn location(&self) -> Option<&Location> {
        self.location.get()
    }

    /// Asks `source` for the file, unless an earlier call located it.
    ///
    /// # Errors
    ///
    /// As [`PackageSource::locate`]. A failure is not kept: the next call asks again.
    pub(crate) fn locate(&self, source: &dyn PackageSource) -> Result<&Location> {
        if let Some(location) = self.location.get() {
            return Ok(location);
        }
        let location = source.locate(self.package)?;
        Ok(self.location.get_or_init(|| location))
    }

    /// Validates the located file under `rules`, once.
    ///
    /// A second caller waits for the first one and reads its answer. `None` when the file is not
    /// located.
    pub(crate) fn validate(&self, rules: &Rules<'_>) -> Option<&Result<Validation>> {
        let location = self.location.get()?;
        Some(self.validation.get_or_init(|| rules.validate(self.package, location.path())))
    }

    /// What [`Self::validate`] found, if it ran. This starts no check and waits for none.
    pub(crate) fn validation(&self) -> Option<&Result<Validation>> {
        self.validation.get()
    }

    /// What [`Self::validate`] found and where the file is, if it ran.
    pub(crate) fn into_parts(self) -> Option<(Location, Result<Validation>)> {
        Some((self.location.into_inner()?, self.validation.into_inner()?))
    }
}

/// Fetches `packages` from `source`, and runs `early` on each one that is on hand before the
/// whole batch is. Then runs `then` with the outcome of the fetch, and returns its answer.
///
/// `early` receives the index of a package in `packages`. It runs on up to `threads` threads, and
/// on none when the source announces no package (see [`PackageSource::prefetch_with`]) or when the
/// system refuses a thread. `then` does what no `early` did.
///
/// Once the fetch returns, no further `early` starts, so that `then` does the rest, with its
/// progress reports. An `early` that already runs goes on beside `then`. So what both of them
/// compute belongs in a [`OnceLock`], which makes the second caller wait for the first.
pub(crate) fn during_prefetch<T>(
    source: &dyn PackageSource,
    packages: &[PackageFileName],
    threads: usize,
    early: impl Fn(usize) + Sync,
    then: impl FnOnce(Result<()>) -> T,
) -> T {
    let fetched = AtomicBool::new(false);
    let (sender, receiver) = mpsc::channel::<usize>();
    let receiver = Mutex::new(receiver);
    std::thread::scope(|scope| {
        for _ in 0..threads.min(packages.len()) {
            let worker = || {
                loop {
                    // The lock is released at the end of this statement, before the work.
                    let next = receiver.lock().unwrap_or_else(PoisonError::into_inner).recv();
                    let Ok(index) = next else { break };
                    if fetched.load(Ordering::Relaxed) {
                        break;
                    }
                    early(index);
                }
            };
            // `Scope::spawn` panics when the system refuses a thread. The next one would be
            // refused too.
            if std::thread::Builder::new().spawn_scoped(scope, worker).is_err() {
                break;
            }
        }
        // Owned by this block, so that the threads end when it does, on a panic too.
        let sender = sender;
        let outcome = source.prefetch_with(packages, &|package| {
            if let Some(index) = packages.iter().position(|candidate| candidate == package) {
                // The receiver outlives this scope, so the send cannot fail.
                let _ = sender.send(index);
            }
        });
        fetched.store(true, Ordering::Relaxed);
        drop(sender);
        then(outcome)
    })
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::error::Error;

    /// Announces each package in turn, and waits after each one until `checked` says that
    /// something checked it. So it returns only when the checks really run during the fetch.
    #[derive(Debug)]
    struct Waiting {
        checked: Mutex<mpsc::Receiver<usize>>,
    }

    impl PackageSource for Waiting {
        fn locate(&self, file_name: &PackageFileName) -> Result<Location> {
            Err(Error::NotAvailable {
                file_name: file_name.to_string(),
                searched: Vec::new(),
                skipped: Vec::new(),
            })
        }

        fn prefetch_with(
            &self,
            file_names: &[PackageFileName],
            ready: &(dyn Fn(&PackageFileName) + Sync),
        ) -> Result<()> {
            let checked = self.checked.lock().unwrap();
            for (index, file_name) in file_names.iter().enumerate() {
                ready(file_name);
                assert_eq!(checked.recv_timeout(Duration::from_secs(60)), Ok(index));
            }
            Ok(())
        }
    }

    fn packages(names: &[&str]) -> Vec<PackageFileName> {
        names
            .iter()
            .map(|name| format!("{name}-1.0.0-1-x86_64.pkg.tar.zst").parse().unwrap())
            .collect()
    }

    /// A package is checked before the fetch of the whole batch ends, on one thread or several.
    #[test]
    fn a_package_is_checked_while_the_others_are_fetched() {
        let packages = packages(&["aaa", "bbb", "ccc"]);
        for threads in [1, 4] {
            let (sender, checked) = mpsc::channel();
            let source = Waiting { checked: Mutex::new(checked) };
            let answer = during_prefetch(
                &source,
                &packages,
                threads,
                |index| sender.send(index).unwrap(),
                |fetched| fetched.map(|()| "then"),
            );
            assert_eq!(answer.unwrap(), "then");
        }
    }

    /// With no thread, the fetch still announces its packages, and every check is left to `then`.
    #[test]
    fn a_refused_thread_leaves_every_check_to_then() {
        #[derive(Debug)]
        struct Announcing;
        impl PackageSource for Announcing {
            fn locate(&self, _: &PackageFileName) -> Result<Location> {
                Err(Error::Cancelled { completed: 0, total: 0 })
            }
            fn prefetch_with(
                &self,
                file_names: &[PackageFileName],
                ready: &(dyn Fn(&PackageFileName) + Sync),
            ) -> Result<()> {
                file_names.iter().for_each(ready);
                Ok(())
            }
        }
        if !crate::refused_threads::active(
            "ahead::tests::a_refused_thread_leaves_every_check_to_then",
        ) {
            return;
        }
        let early = Mutex::new(0_usize);
        let packages = packages(&["aaa", "bbb"]);
        let count = |_| *early.lock().unwrap() = 1;
        let outcome = during_prefetch(&Announcing, &packages, 4, count, |fetched| fetched);
        assert!(outcome.is_ok(), "{outcome:?}");
        assert_eq!(early.into_inner().unwrap(), 0);
    }

    /// A source that announces nothing leaves every check to `then`, and its error reaches it.
    #[test]
    fn a_source_that_announces_nothing_checks_nothing_early() {
        #[derive(Debug)]
        struct Silent;
        impl PackageSource for Silent {
            fn locate(&self, _: &PackageFileName) -> Result<Location> {
                Err(Error::Cancelled { completed: 0, total: 0 })
            }
            fn prefetch(&self, _: &[PackageFileName]) -> Result<()> {
                Err(Error::Cancelled { completed: 0, total: 1 })
            }
        }
        let early = Mutex::new(0_usize);
        let outcome = during_prefetch(
            &Silent,
            &packages(&["aaa"]),
            4,
            |_| *early.lock().unwrap() = 1,
            |fetched| fetched,
        );
        assert!(matches!(outcome, Err(Error::Cancelled { total: 1, .. })), "{outcome:?}");
        assert_eq!(early.into_inner().unwrap(), 0);
    }
}
