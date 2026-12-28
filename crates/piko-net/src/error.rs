//! Errors from downloading and refreshing.

use std::path::PathBuf;

/// A [`Result`](std::result::Result) with this crate's [`Error`].
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// The filesystem or network operation an [`Error::Io`] names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum IoAction {
    /// Downloading a file.
    ///
    /// This crate reports a failed request as [`Error::Request`], which names a URL rather than
    /// a path. The variant stays for a caller that matches on it.
    Download,
    /// Creating a file.
    Create,
    /// Reading a download as it arrives.
    ReadDownload,
    /// Writing a download to its temporary file.
    WriteDownload,
}

impl std::fmt::Display for IoAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Download => "download",
            Self::Create => "create",
            Self::ReadDownload => "read the download of",
            Self::WriteDownload => "write the download of",
        })
    }
}

/// Why the signature of a downloaded database could not be checked.
#[derive(Debug)]
#[non_exhaustive]
pub enum Uncheckable {
    /// The signature could not be fetched.
    Unreachable {
        /// The URL of the signature, without credentials.
        url: String,
        /// What the download helper reported.
        reason: String,
    },
    /// The server answered with a status other than 200.
    Status {
        /// The URL of the signature, without credentials.
        url: String,
        /// The HTTP status.
        status: u16,
    },
    /// The server answered 200 with an empty body.
    Empty {
        /// The URL of the signature, without credentials.
        url: String,
    },
    /// The server has no signature for a package, and the policy requires one.
    Absent {
        /// The URL of the signature, without credentials.
        url: String,
    },
    /// The policy asks for a signature, and the caller gave no keyring.
    NoKeyring,
    /// GnuPG could not check the signature.
    Keyring(piko_sig::Error),
}

impl std::fmt::Display for Uncheckable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreachable { url, reason } => write!(f, "could not fetch {url}: {reason}"),
            Self::Status { url, status } => {
                write!(f, "{url} answered HTTP {status} rather than 200")
            }
            Self::Empty { url } => write!(f, "{url} returned an empty signature"),
            Self::Absent { url } => {
                write!(f, "{url} does not exist, and the policy requires a signature")
            }
            Self::NoKeyring => {
                f.write_str("the policy requires a signature but no keyring was given")
            }
            Self::Keyring(error) => write!(f, "{error}"),
        }
    }
}

/// Something went wrong fetching or installing a database.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// Every configured server failed.
    ///
    /// Carries what each server said. A single "could not download core.db" turns into a
    /// support thread. One mirror 404s, another times out, a third serves HTML from a captive
    /// portal. The user needs to see which.
    #[error(
        "could not download {file} from any of {}:\n  {}",
        match attempts.len() { 1 => "1 server".to_owned(), count => format!("{count} servers") },
        attempts.iter().map(|(url, why)| format!("{url}: {why}")).collect::<Vec<_>>().join("\n  ")
    )]
    AllServersFailed {
        /// The file that was wanted, e.g. `core.db`.
        file: String,
        /// Each server tried, in order, and why it did not work.
        attempts: Vec<(String, String)>,
    },

    /// A repository has no server to download from.
    #[error("repository {repo} has no Server configured")]
    NoServers {
        /// The repository name.
        repo: String,
    },

    /// A repository's `SigLevel` asks for a signature check, and the keyring cannot be used.
    ///
    /// [`crate::RefreshTargets::new`] returns this before any download. Failing open here
    /// would install every database unverified the day the keyring broke.
    #[error("a repository's SigLevel requires a signature check, and the keyring cannot be used")]
    KeyringUnusable {
        /// Why the keyring could not be opened.
        #[source]
        source: piko_sig::Error,
    },

    /// A batch was asked to fetch the same file twice.
    ///
    /// Refused rather than deduplicated. The temporary (`<destination>.new` for a database,
    /// `<destination>.part` for a package) is derived from the destination alone. So two
    /// transfers to one destination would race for the same temporary from two threads.
    /// Silently collapsing the duplicate would hide a caller bug that only shows up as a
    /// corrupted download under load.
    #[error("{file} was listed more than once in a single batch")]
    DuplicateTarget {
        /// The file named twice.
        file: String,
    },

    /// A refresh was handed a lock belonging to a different database path.
    ///
    /// The lock must be `<dbpath>/db.lck` for the `<dbpath>` whose `sync` directory is written.
    /// Any other lock leaves that directory unlocked, which nothing else would report.
    #[error(
        "the lock at {} does not belong to the database that holds {}",
        lock.display(),
        sync_dir.display()
    )]
    WrongLock {
        /// The lock file that was presented.
        lock: PathBuf,
        /// The sync directory being written.
        sync_dir: PathBuf,
    },

    /// The download exceeded the size bound.
    ///
    /// A mirror is not trusted to be honest about how much it will send. So the bound is
    /// enforced against what actually arrives, not against `Content-Length`.
    #[error("{file} exceeds the {max} byte download limit")]
    TooLarge {
        /// The file being downloaded.
        file: String,
        /// The configured maximum.
        max: u64,
    },

    /// A package download went past the size its repository database declares.
    ///
    /// The declared size is `%CSIZE%`. The transfer is refused while it arrives, before the
    /// checksum could say anything, so a mirror cannot fill the cache with bytes nobody asked
    /// for.
    #[error("{file} is larger than the {declared} bytes its repository declares")]
    LargerThanDeclared {
        /// The file being downloaded.
        file: String,
        /// `%CSIZE%`.
        declared: u64,
    },

    /// A package download is smaller than the size its repository database declares.
    ///
    /// It is another file, such as the login page of a network, or a copy that a mirror has not
    /// finished to receive. The next server is asked, as the checksum of the package would only
    /// refuse it after the last server was left out.
    #[error("{file} is {received} bytes, and its repository declares {declared}")]
    SmallerThanDeclared {
        /// The file being downloaded.
        file: String,
        /// `%CSIZE%`.
        declared: u64,
        /// The size the server announced, or sent.
        received: u64,
    },

    /// The server answered with a body of zero bytes.
    ///
    /// A repository database or a package archive is a compressed tarball. It is never
    /// legitimately empty. Installing an empty body would truncate a working database to
    /// nothing, so nothing is written for one.
    #[error("the download of {file} was empty (nothing was written)")]
    EmptyDownload {
        /// The file that came back empty.
        file: String,
    },

    /// The downloaded database did not satisfy the repository's `SigLevel`.
    ///
    /// The live database is untouched. This is raised before anything is renamed into place.
    #[error("the downloaded {file} was rejected: {reason} (the existing database is unchanged)")]
    SignatureRejected {
        /// The file that was rejected.
        file: String,
        /// Which rule refused it.
        reason: piko_sig::Rejection,
    },

    /// The downloaded database could not be checked at all.
    ///
    /// Kept separate from [`Error::SignatureRejected`] for the same reason `piko-txn` keeps
    /// them separate. One means distrust the mirror. The other means fix the keyring.
    #[error("cannot check the signature of the downloaded {file}: {reason}")]
    SignatureUncheckable {
        /// The file that could not be checked.
        file: String,
        /// What went wrong.
        reason: Uncheckable,
    },

    /// A request to one server failed: it could not be made, or its answer cannot be used.
    ///
    /// Another server may not fail the same way, so the next one is asked.
    #[error("failed to download {url}: {reason}")]
    Request {
        /// The URL requested, without credentials.
        url: String,
        /// Why, as the server, the HTTP client or the download helper said it, or as piko
        /// judged the answer.
        reason: String,
    },

    /// A filesystem operation failed.
    #[error("failed to {action} {}", path.display())]
    Io {
        /// The path involved.
        path: PathBuf,
        /// What was being attempted.
        action: IoAction,
        /// The underlying failure.
        #[source]
        source: std::io::Error,
    },

    /// Installing a downloaded file failed.
    #[error(transparent)]
    Install(#[from] piko_db_write::Error),

    /// A [`crate::Cancel`] was requested while a download was in progress.
    ///
    /// Raised from inside the streaming loop, the same place as [`Error::TooLarge`]. It fires
    /// as soon as the request is noticed, not only between whole files. The temporary being
    /// written stays uncommitted and is removed on drop. Nothing changed on disk.
    #[error("the download was cancelled")]
    Cancelled,

    /// The download sandbox could not run a request.
    ///
    /// The helper could not be started, the download user does not exist, or the kernel refused
    /// a restriction. Every server would fail the same way, so no other server is tried. Nothing
    /// was downloaded.
    #[error("the download sandbox failed: {reason}")]
    Sandbox {
        /// What went wrong.
        reason: String,
    },
}

impl Error {
    /// Whether this error stops a whole transfer, rather than one server's attempt.
    ///
    /// Such an error comes from this machine, so every server would meet it too. Asked in turn
    /// about a full disk, each mirror would send the file again and be named as the culprit.
    pub(crate) const fn stops_every_server(&self) -> bool {
        matches!(
            self,
            Self::Cancelled
                | Self::Sandbox { .. }
                | Self::Install(_)
                | Self::Io { action: IoAction::Create | IoAction::WriteDownload, .. }
        )
    }
}

/// Text a server or the download helper wrote, escaped before it reaches a terminal. The rule
/// is shared with every other crate: see [`fn@piko_db::printable`].
pub(crate) use piko_db::printable;

/// `text` with the user information taken out of every URL in it: the `user:password@` in
/// front of a host.
///
/// libalpm names a server by its host alone, with the user information dropped
/// (`curl_gethost`, `dload.c:307`). A `Server` can carry a password, and ureq sends it as HTTP
/// basic authentication. Text that an error holds reaches a terminal, and from there a log or a
/// bug report. So every URL piko-net puts in an error, a note or a reason goes through this
/// first, and so does every message ureq or the download helper returns.
///
/// An authority ends at the first `/`, `?`, `#` or white space after `://`, and at nothing else:
/// a password may hold a quote or a bracket, and `user:pa'ss@host` is a valid authority. The
/// user information is everything up to its last `@`, the same split the `http` loopback test
/// and the per-host failure count make. A quote that closes a URL with no path stays, because it
/// follows the host.
#[must_use]
pub fn without_credentials(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains("://") {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut shown = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.find("://") {
        let Some((before, after)) = rest.split_at_checked(index.saturating_add(3)) else { break };
        shown.push_str(before);
        let end = after
            .find(|c: char| matches!(c, '/' | '?' | '#') || c.is_whitespace())
            .unwrap_or(after.len());
        let Some((authority, tail)) = after.split_at_checked(end) else {
            rest = after;
            break;
        };
        shown.push_str(authority.rsplit_once('@').map_or(authority, |(_, host)| host));
        rest = tail;
    }
    shown.push_str(rest);
    std::borrow::Cow::Owned(shown)
}

/// The reason one server failed, as one attempt of [`Error::AllServersFailed`] records it.
///
/// Each attempt is already listed under its URL, without credentials. An [`Error::Request`] for
/// that same URL names it again in its message, so only its reason is kept. An error about
/// another file keeps its whole message, because which file failed is the information. The
/// `.sig` fetched beside a download is the usual case.
pub(crate) fn attempt_reason(url: &str, error: &Error) -> String {
    match error {
        Error::Request { url: requested, reason } if *requested == without_credentials(url) => {
            reason.clone()
        }
        other => piko_db::with_causes(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_is_send_sync_static() {
        const fn assert_send_sync<T: Send + Sync + 'static>() {}
        assert_send_sync::<Error>();
    }

    /// The whole point of collecting attempts is that they reach the user.
    #[test]
    fn a_failed_download_names_every_server_it_tried() {
        let error = Error::AllServersFailed {
            file: "core.db".to_owned(),
            attempts: vec![
                ("https://a.example/core.db".to_owned(), "404 Not Found".to_owned()),
                ("https://b.example/core.db".to_owned(), "timed out".to_owned()),
            ],
        };
        let message = error.to_string();
        assert!(message.contains("a.example"), "{message}");
        assert!(message.contains("timed out"), "{message}");
    }

    /// A disk that is full fails every server the same way, and a body that stops does not.
    #[test]
    fn a_failure_of_this_machine_stops_every_server() {
        let io = |action| Error::Io {
            path: PathBuf::from("core.db"),
            action,
            source: std::io::ErrorKind::StorageFull.into(),
        };
        assert!(io(IoAction::WriteDownload).stops_every_server());
        assert!(io(IoAction::Create).stops_every_server());
        assert!(!io(IoAction::ReadDownload).stops_every_server());
        assert!(!Error::EmptyDownload { file: "core.db".to_owned() }.stops_every_server());
    }

    /// An attempt names its URL once. An error about another file still names that file.
    #[test]
    fn attempt_reason_drops_only_the_repeated_url() {
        let url = "http://a.example/core.db";
        let reset = |url: &str| Error::Request {
            url: url.to_owned(),
            reason: "io: Connection reset by peer".to_owned(),
        };
        assert_eq!(attempt_reason(url, &reset(url)), "io: Connection reset by peer");
        assert_eq!(
            attempt_reason(url, &reset("http://a.example/core.db.sig")),
            "failed to download http://a.example/core.db.sig: io: Connection reset by peer"
        );
        let empty = Error::EmptyDownload { file: "core.db".to_owned() };
        assert_eq!(attempt_reason(url, &empty), empty.to_string());
    }

    /// A server URL loses its user information and keeps everything else, as `curl_gethost`
    /// drops it.
    #[test]
    fn a_url_loses_its_credentials() {
        assert_eq!(
            without_credentials("https://user:secret@mirror.example:8443/core/os/x86_64/core.db"),
            "https://mirror.example:8443/core/os/x86_64/core.db"
        );
        // The host follows the last `@`, as the loopback test reads it.
        assert_eq!(
            without_credentials("https://a@b:c@mirror.example/x"),
            "https://mirror.example/x"
        );
        assert_eq!(without_credentials("https://mirror.example/x@y"), "https://mirror.example/x@y");
    }

    /// Every URL in a message loses its credentials, and the text around them stays.
    #[test]
    fn every_url_in_a_message_loses_its_credentials() {
        assert_eq!(
            without_credentials(
                "error sending request for url (https://u:p@a.example/core.db): \
                 redirected to 'https://v:q@b.example/core.db'"
            ),
            "error sending request for url (https://a.example/core.db): \
             redirected to 'https://b.example/core.db'"
        );
        assert_eq!(without_credentials("connection reset by peer"), "connection reset by peer");
    }

    /// A password may hold any character an authority allows, a quote included. The authority
    /// does not end there.
    #[test]
    fn a_password_with_a_quote_or_a_bracket_is_removed_whole() {
        for password in ["pa'ss", "pa\"ss", "pa`ss", "pa<ss>", "(pa)ss", "p@'ss"] {
            let url = format!("https://user:{password}@mirror.example/core.db");
            assert_eq!(without_credentials(&url), "https://mirror.example/core.db", "{url}");
            let bare = format!("https://user:{password}@mirror.example");
            assert_eq!(without_credentials(&bare), "https://mirror.example", "{bare}");
        }
        // A quoted URL with no path keeps the quote that closes it.
        assert_eq!(
            without_credentials("redirected to 'https://v:q@b.example' twice"),
            "redirected to 'https://b.example' twice"
        );
    }

    /// An attempt about its own URL keeps only the reason once the URL lost its credentials.
    #[test]
    fn attempt_reason_matches_the_url_without_its_credentials() {
        let url = "https://user:secret@a.example/core.db";
        let error = Error::Request {
            url: without_credentials(url).into_owned(),
            reason: "unexpected HTTP status 404".to_owned(),
        };
        assert_eq!(attempt_reason(url, &error), "unexpected HTTP status 404");
    }

    /// A rejection has to say the system was left alone. Otherwise the user's next move is to
    /// panic about a half-updated database that does not exist.
    #[test]
    fn a_rejection_says_the_existing_database_is_intact() {
        let error = Error::SignatureRejected {
            file: "core.db".to_owned(),
            reason: piko_sig::Rejection::Invalid,
        };
        assert!(error.to_string().contains("unchanged"), "{error}");
    }
}
