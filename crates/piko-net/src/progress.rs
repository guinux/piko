//! Progress events for a download, reported through an optional, caller-supplied callback.

/// One thing happening while a database or a package is fetched.
///
/// An event duplicates no information the returned result does not already carry,
/// with one exception: [`Event::HostSkipped`], a notice for a person, which has no place in a
/// result that can succeed through another server. [`crate::Refresher::refresh`] takes no
/// callback, and produces the same effect without one. Nothing here may be used to decide
/// anything. See [`crate::Refresher::refresh_with_progress`].
///
/// # Events are per-file, and several files can be in flight
///
/// A sink is called from whichever worker owns the transfer, so with `ParallelDownloads > 1`
/// events for different files interleave. So every event but [`Event::Installed`] does one of
/// two things. It names its file, as [`Event::Started`] and [`Event::Downloaded`] do. Or it is
/// safe to add up across files, as [`Event::Progress`] and [`Event::Discarded`] are. Those report
/// a delta rather than a running total, for exactly this reason. A sink that needs to know which transfers are live pairs `Started`
/// with `Downloaded` by file name.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum Event {
    /// A file's transfer is starting.
    Started {
        /// The file being fetched, e.g. `core.db` or `foo-1.0.0-1-x86_64.pkg.tar.zst`.
        file: String,
        /// What kind of file this is.
        kind: Kind,
        /// How many bytes are still to come, when the server disclosed it: `Content-Length`.
        /// Bytes that an earlier attempt left on disk are not part of it.
        ///
        /// Display-only. [`crate::refresh::Limits::max_bytes`] is enforced against bytes
        /// actually received, never against this field. A mirror's header is a claim, not a
        /// fact.
        total: Option<u64>,
    },
    /// More bytes have arrived for a file that is in flight.
    Progress {
        /// What kind of file they arrived for. A sink can then leave a `.sig` out of a
        /// total it is showing for the package or database beside it.
        kind: Kind,
        /// Bytes received since the previous event for this file — a delta, not a running
        /// total. Bytes that were already on disk are never reported here.
        ///
        /// A total becomes unusable the moment two files are in flight at once. A sink adds
        /// several files' bytes into one figure. It cannot subtract the previous value of a
        /// file it did not last hear from. Summing deltas needs no per-file bookkeeping.
        bytes: u64,
    },
    /// Bytes of a package that were on disk are thrown away, and must be received again.
    ///
    /// They were counted: by an earlier [`Event::Progress`], or by the plan, whose download size
    /// leaves out what an earlier run received. A sink that shows a sum against a total adds
    /// them to the total. Without that, the sum goes past the total.
    ///
    /// Only a package sends this event. A database or a signature that a server cut starts again
    /// from nothing, with a new [`Event::Started`].
    Discarded {
        /// What kind of file they belonged to.
        kind: Kind,
        /// How many bytes were thrown away.
        bytes: u64,
    },
    /// A file's bytes are fully received into a temporary, not yet verified or installed.
    /// The live database is still the old one. See [`Event::Installed`].
    Downloaded {
        /// The file whose transfer finished, matching the [`Event::Started`] that opened it.
        file: String,
        /// What kind of file it was.
        kind: Kind,
    },
    /// The file (and its signature, if any) were renamed into place: a database after it
    /// verified, or a package.
    ///
    /// This is the only event that means "done" — the same point
    /// [`crate::refresh::Outcome::Updated`] is returned for a database.
    ///
    /// The one event that neither names its file nor adds up across files. A sink that shows
    /// several files at once pairs it with nothing: [`Event::Downloaded`] names the file whose
    /// bytes are complete, and the returned result says which ones were installed.
    Installed,
    /// A host failed its third request, and this `Refresher` does not ask it again.
    ///
    /// Sent once for each host, by the worker whose request reached the limit. libalpm warns at
    /// the same point. The host is the URL's authority, from the configured server list.
    HostSkipped {
        /// The host, with its port when the server names one.
        host: String,
    },
}

/// Which file an [`Event`] refers to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Kind {
    /// A repository database.
    Database,
    /// A detached signature, for a database or a package.
    Signature,
    /// A package archive.
    Package,
}
