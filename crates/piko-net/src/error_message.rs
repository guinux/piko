//! The [`Message`] of each error this crate returns, for a frontend that renders it in the
//! language of its user.
//!
//! Each message renders in English exactly as the type's `Display` writes it. The tests below
//! build one value of every variant and compare the two.
//!
//! A reason a server, the download helper or GnuPG wrote stays English. It is quoted as it is.

use std::time::Duration;

use piko_db::repo::freshness::{Comparison, Publication, Tier};
use piko_i18n::{Arg, Localize, Message};

use crate::{
    error::{Error, IoAction, Uncheckable},
    freshness::{FreshnessNote, Refreshed},
    progress::Event,
    refresh::Outcome,
};

impl Localize for Error {
    fn message(&self) -> Message {
        match self {
            Self::AllServersFailed { file, attempts } => {
                let attempts = attempts.iter().map(|(url, reason)| {
                    Message::new("net-attempt")
                        .arg("url", url.as_str())
                        .arg("reason", reason.as_str())
                });
                Message::new("net-error-all-servers-failed")
                    .arg("file", file.as_str())
                    .arg("count", attempts.len())
                    .arg("list", Arg::list(attempts, "net-join-lines"))
            }
            Self::NoServers { repo } => {
                Message::new("net-error-no-servers").arg("repo", repo.as_str())
            }
            Self::KeyringUnusable { .. } => Message::new("net-error-keyring-unusable"),
            Self::DuplicateTarget { file } => {
                Message::new("net-error-duplicate-target").arg("file", file.as_str())
            }
            Self::WrongLock { lock, sync_dir } => Message::new("net-error-wrong-lock")
                .arg("lock", lock.display().to_string())
                .arg("sync_dir", sync_dir.display().to_string()),
            Self::TooLarge { file, max } => {
                Message::new("net-error-too-large").arg("file", file.as_str()).arg("max", *max)
            }
            Self::LargerThanDeclared { file, declared } => {
                Message::new("net-error-larger-than-declared")
                    .arg("file", file.as_str())
                    .arg("declared", *declared)
            }
            Self::SmallerThanDeclared { file, declared, received } => {
                Message::new("net-error-smaller-than-declared")
                    .arg("file", file.as_str())
                    .arg("declared", *declared)
                    .arg("received", *received)
            }
            Self::EmptyDownload { file } => {
                Message::new("net-error-empty-download").arg("file", file.as_str())
            }
            Self::SignatureRejected { file, reason } => {
                Message::new("net-error-signature-rejected")
                    .arg("file", file.as_str())
                    .arg("reason", reason.message())
            }
            Self::SignatureUncheckable { file, reason } => {
                Message::new("net-error-signature-uncheckable")
                    .arg("file", file.as_str())
                    .arg("reason", reason.message())
            }
            Self::Request { url, reason } => Message::new("net-error-request")
                .arg("url", url.as_str())
                .arg("reason", reason.as_str()),
            Self::Io { path, action, .. } => {
                let id = match action {
                    IoAction::Download => "net-error-io-download",
                    IoAction::Create => "net-error-io-create",
                    IoAction::ReadDownload => "net-error-io-read-download",
                    IoAction::WriteDownload => "net-error-io-write-download",
                };
                Message::new(id).arg("path", path.display().to_string())
            }
            Self::Install(error) => error.message(),
            Self::Cancelled => Message::new("net-error-cancelled"),
            Self::Sandbox { reason } => {
                Message::new("net-error-sandbox").arg("reason", reason.as_str())
            }
        }
    }
}

impl Error {
    /// What the user can do about this error, as messages to show after it: none for most.
    #[must_use]
    pub fn remedies(&self) -> Vec<Message> {
        match self {
            Self::SignatureRejected { reason, .. } => reason.remedies(),
            _ => Vec::new(),
        }
    }
}

impl Localize for Uncheckable {
    fn message(&self) -> Message {
        match self {
            Self::Unreachable { url, reason } => Message::new("net-uncheckable-unreachable")
                .arg("url", url.as_str())
                .arg("reason", reason.as_str()),
            Self::Status { url, status } => Message::new("net-uncheckable-status")
                .arg("url", url.as_str())
                .arg("status", status.to_string()),
            Self::Empty { url } => Message::new("net-uncheckable-empty").arg("url", url.as_str()),
            Self::Absent { url } => Message::new("net-uncheckable-absent").arg("url", url.as_str()),
            Self::NoKeyring => Message::new("net-uncheckable-no-keyring"),
            Self::Keyring(error) => error.message(),
        }
    }
}

impl FreshnessNote {
    /// Whether this note is a warning: it may come from a mirror that holds back updates, or it
    /// leaves the system on an old database.
    ///
    /// The other notes name a mirror that is merely behind. The refresh already tried the next
    /// server, so a frontend shows them as information.
    #[must_use]
    pub fn is_warning(&self) -> bool {
        match self {
            Self::Behind { .. } | Self::Unavailable { .. } => false,
            Self::RefusedOlder { candidate, comparison, .. } => {
                matches!(comparison, Comparison::LostAuthentication)
                    || candidate.is_some_and(|candidate| candidate.tier == Tier::Authenticated)
            }
            Self::AcceptedOlder { .. }
            | Self::Stale { .. }
            | Self::FutureBaselineIgnored { .. }
            | Self::ProbeRefused { .. }
            | Self::FromTheFuture { .. } => true,
        }
    }

    /// The message of this note about `file`, for a frontend that renders a note from its
    /// message, as a service sends it to a client.
    ///
    /// `date` writes a time, in seconds since the Unix epoch, in the zone and the form of the
    /// frontend: the catalog has no rule for a date. The message names no option of a
    /// command, so a frontend with no command line shows it as it is.
    #[must_use]
    pub fn message(&self, file: &str, date: &dyn Fn(u64) -> String) -> Message {
        match self {
            Self::Behind { server, last_modified } => Message::new("net-note-behind")
                .arg("file", file)
                .arg("server", server.as_str())
                .arg("date", date(*last_modified)),
            Self::Unavailable { server, reason } => Message::new("net-note-unavailable")
                .arg("file", file)
                .arg("server", server.as_str())
                .arg("reason", reason.as_str()),
            Self::RefusedOlder { server, candidate, installed, comparison } => {
                let id = if matches!(comparison, Comparison::LostAuthentication) {
                    "net-note-lost-signature"
                } else if candidate.is_some_and(|candidate| candidate.tier == Tier::Authenticated) {
                    "net-note-refused-older"
                } else {
                    "net-note-older"
                };
                Message::new(id)
                    .arg("file", file)
                    .arg("server", server.as_str())
                    .arg("candidate", publication(*candidate, date))
                    .arg("installed", publication(*installed, date))
            }
            Self::AcceptedOlder { server, candidate, replaced } => {
                Message::new("net-note-accepted-older")
                    .arg("file", file)
                    .arg("server", server.as_str())
                    .arg("candidate", publication(*candidate, date))
                    .arg("replaced", publication(*replaced, date))
            }
            Self::Stale { publication: published, age: old, max_age, probed } => {
                let checked = match probed {
                    0 => Message::new("net-no-other-server"),
                    many => Message::new("net-other-servers").arg("count", *many),
                };
                Message::new("net-note-stale")
                    .arg("file", file)
                    .arg("age", age(*old))
                    .arg("publication", publication(Some(*published), date))
                    .arg("checked", checked)
                    .arg("limit", age(*max_age))
            }
            Self::FutureBaselineIgnored { installed, ahead } => {
                Message::new("net-note-future-baseline")
                    .arg("file", file)
                    .arg("ahead", age(*ahead))
                    .arg("publication", publication(Some(*installed), date))
            }
            Self::ProbeRefused { server, reason } => Message::new("net-note-probe-refused")
                .arg("file", file)
                .arg("server", server.as_str())
                .arg("reason", reason.clone()),
            Self::FromTheFuture { publication: published, ahead } => {
                Message::new("net-note-future")
                    .arg("file", file)
                    .arg("ahead", age(*ahead))
                    .arg("publication", publication(Some(*published), date))
            }
        }
    }
}

impl Event {
    /// What a person must read about this event: a host this run stops asking, as libalpm warns
    /// (`dload.c:201`). `None` for an event that only reports progress.
    #[must_use]
    pub fn notice(&self) -> Option<Message> {
        match self {
            Self::HostSkipped { host } => {
                Some(Message::new("net-host-skipped").arg("host", host.as_str()))
            }
            _ => None,
        }
    }
}

impl Refreshed {
    /// The conclusion of a refresh that kept the database in place: no server had one as new.
    /// It comes after [`Self::notes`], which name each server that was passed over and why.
    ///
    /// `None` for any other outcome. `date` writes a time as [`FreshnessNote::message`] says.
    #[must_use]
    pub fn kept_message(&self, file: &str, date: &dyn Fn(u64) -> String) -> Option<Message> {
        (self.outcome == Outcome::Kept).then(|| {
            Message::new("net-note-kept")
                .arg("file", file)
                .arg("installed", publication(self.publication, date))
        })
    }
}

/// When a database was published, and whether a signature vouches for the date.
fn publication(publication: Option<Publication>, date: &dyn Fn(u64) -> String) -> Message {
    match publication {
        Some(Publication { at, tier: Tier::Authenticated }) => {
            Message::new("net-publication-signed").arg("date", date(at))
        }
        Some(Publication { at, tier: Tier::Unauthenticated }) => {
            Message::new("net-publication-published").arg("date", date(at))
        }
        None => Message::new("net-publication-undated"),
    }
}

/// A duration, in the largest whole unit that fits: days, then hours, then minutes.
fn age(age: Duration) -> Message {
    const DAY: u64 = 86_400;
    const HOUR: u64 = 3_600;
    let seconds = age.as_secs();
    if seconds >= DAY {
        Message::new("net-age-days").arg("count", seconds / DAY)
    } else if seconds >= HOUR {
        Message::new("net-age-hours").arg("count", seconds / HOUR)
    } else {
        Message::new("net-age-minutes").arg("count", seconds / 60)
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use std::path::PathBuf;

    use piko_i18n::{Catalog, Language, Placeables};

    use super::*;

    fn io(action: IoAction) -> Error {
        Error::Io {
            path: PathBuf::from("https://a.example/core.db"),
            action,
            source: std::io::ErrorKind::NotFound.into(),
        }
    }

    fn uncheckable(reason: Uncheckable) -> Error {
        Error::SignatureUncheckable { file: "core.db".to_owned(), reason }
    }

    /// One value of every variant of [`Error`], with arguments distinct from each other, so a
    /// message that swaps two variables renders differently from `Display`.
    fn every_error() -> Vec<Error> {
        let attempt = |url: &str, reason: &str| (url.to_owned(), reason.to_owned());
        let errors = vec![
            Error::AllServersFailed {
                file: "core.db".to_owned(),
                attempts: vec![attempt("https://a.example/core.db", "404 Not Found")],
            },
            Error::AllServersFailed {
                file: "core.db".to_owned(),
                attempts: vec![
                    attempt("https://a.example/core.db", "404 Not Found"),
                    attempt("https://b.example/core.db", "timed out"),
                    attempt("https://c.example/core.db", "reset"),
                ],
            },
            Error::NoServers { repo: "core".to_owned() },
            Error::KeyringUnusable {
                source: piko_sig::Error::KeyringUnusable {
                    home: PathBuf::from("/etc/pacman.d/gnupg"),
                    reason: "missing".to_owned(),
                },
            },
            Error::DuplicateTarget { file: "core.db".to_owned() },
            Error::WrongLock {
                lock: PathBuf::from("/a/db.lck"),
                sync_dir: PathBuf::from("/b/sync"),
            },
            Error::TooLarge { file: "core.db".to_owned(), max: 1024 },
            Error::LargerThanDeclared { file: "foo.pkg.tar.zst".to_owned(), declared: 2048 },
            Error::SmallerThanDeclared {
                file: "foo.pkg.tar.zst".to_owned(),
                declared: 2048,
                received: 26,
            },
            Error::EmptyDownload { file: "core.db".to_owned() },
            Error::SignatureRejected {
                file: "core.db".to_owned(),
                reason: piko_sig::Rejection::KeyUnknown { fingerprint: Some("ABCD".to_owned()) },
            },
            uncheckable(Uncheckable::Unreachable {
                url: "https://a.example/core.db.sig".to_owned(),
                reason: "timed out".to_owned(),
            }),
            uncheckable(Uncheckable::Status {
                url: "https://a.example/core.db.sig".to_owned(),
                status: 500,
            }),
            uncheckable(Uncheckable::Empty { url: "https://a.example/core.db.sig".to_owned() }),
            uncheckable(Uncheckable::Absent { url: "https://a.example/core.db.sig".to_owned() }),
            uncheckable(Uncheckable::NoKeyring),
            uncheckable(Uncheckable::Keyring(piko_sig::Error::KeyringUnusable {
                home: PathBuf::from("/etc/pacman.d/gnupg"),
                reason: "missing".to_owned(),
            })),
            io(IoAction::Download),
            io(IoAction::Create),
            io(IoAction::ReadDownload),
            io(IoAction::WriteDownload),
            Error::Install(piko_db_write::Error::Read(piko_db::Error::NotARegularFile {
                path: PathBuf::from("/a"),
            })),
            Error::Cancelled,
            Error::Sandbox { reason: "no user".to_owned() },
            Error::Request {
                url: "https://a.example/core.db".to_owned(),
                reason: "unexpected HTTP status 404".to_owned(),
            },
        ];
        // A match with no wildcard arm: a new variant fails to compile here until it has a
        // sample above.
        for error in &errors {
            match error {
                Error::AllServersFailed { .. }
                | Error::NoServers { .. }
                | Error::KeyringUnusable { .. }
                | Error::DuplicateTarget { .. }
                | Error::WrongLock { .. }
                | Error::TooLarge { .. }
                | Error::LargerThanDeclared { .. }
                | Error::SmallerThanDeclared { .. }
                | Error::EmptyDownload { .. }
                | Error::SignatureRejected { .. }
                | Error::SignatureUncheckable { .. }
                | Error::Request { .. }
                | Error::Io { .. }
                | Error::Install(_)
                | Error::Cancelled
                | Error::Sandbox { .. } => {}
            }
        }
        errors
    }

    #[test]
    fn the_english_catalog_renders_each_error_as_display_does() {
        let catalog = Catalog::new(Language::English, Placeables::Plain);
        for error in every_error() {
            assert_eq!(catalog.try_format(&error.message()), Ok(error.to_string()));
        }
    }

    #[test]
    fn every_language_renders_each_error() {
        for language in Language::ALL {
            let catalog = Catalog::new(*language, Placeables::Plain);
            for error in every_error() {
                let rendered = catalog.try_format(&error.message());
                assert!(rendered.is_ok(), "{language:?}: {rendered:?}");
            }
        }
    }

    /// A note with a message renders in every language, and names its server and its reason.
    #[test]
    fn a_refused_probe_renders_in_every_language() {
        let reason = uncheckable(Uncheckable::NoKeyring).message();
        let note = FreshnessNote::ProbeRefused {
            server: "https://b.example/core.db".to_owned(),
            reason: reason.clone(),
        };
        let message = note.message("core.db", &|at| at.to_string());
        for language in Language::ALL {
            let catalog = Catalog::new(*language, Placeables::Plain);
            let rendered = catalog.try_format(&message).unwrap();
            assert!(rendered.contains("https://b.example/core.db"), "{language:?}: {rendered}");
            assert!(
                rendered.contains(&catalog.try_format(&reason).unwrap()),
                "{language:?}: {rendered}"
            );
        }
    }

    fn published(at: u64, tier: Tier) -> Option<Publication> {
        Some(Publication { at, tier })
    }

    /// One note of every kind, and whether it is a warning.
    fn every_note() -> Vec<(FreshnessNote, bool)> {
        let server = || "https://b.example/core.db".to_owned();
        let day = Duration::from_secs(86_400);
        vec![
            (FreshnessNote::Behind { server: server(), last_modified: 1 }, false),
            (
                FreshnessNote::Unavailable { server: server(), reason: "timed out".to_owned() },
                false,
            ),
            (
                FreshnessNote::RefusedOlder {
                    server: server(),
                    candidate: published(1, Tier::Unauthenticated),
                    installed: published(2, Tier::Unauthenticated),
                    comparison: Comparison::Older,
                },
                false,
            ),
            (
                FreshnessNote::RefusedOlder {
                    server: server(),
                    candidate: published(1, Tier::Authenticated),
                    installed: published(2, Tier::Authenticated),
                    comparison: Comparison::Older,
                },
                true,
            ),
            (
                FreshnessNote::RefusedOlder {
                    server: server(),
                    candidate: None,
                    installed: published(2, Tier::Authenticated),
                    comparison: Comparison::LostAuthentication,
                },
                true,
            ),
            (
                FreshnessNote::AcceptedOlder {
                    server: server(),
                    candidate: published(1, Tier::Unauthenticated),
                    replaced: None,
                },
                true,
            ),
            (
                FreshnessNote::Stale {
                    publication: Publication { at: 1, tier: Tier::Unauthenticated },
                    age: day.saturating_mul(9),
                    max_age: day.saturating_mul(7),
                    probed: 2,
                },
                true,
            ),
            (
                FreshnessNote::FutureBaselineIgnored {
                    installed: Publication { at: 3, tier: Tier::Unauthenticated },
                    ahead: Duration::from_secs(7_200),
                },
                true,
            ),
            (
                FreshnessNote::ProbeRefused {
                    server: server(),
                    reason: uncheckable(Uncheckable::NoKeyring).message(),
                },
                true,
            ),
            (
                FreshnessNote::FromTheFuture {
                    publication: Publication { at: 3, tier: Tier::Authenticated },
                    ahead: Duration::from_secs(120),
                },
                true,
            ),
        ]
    }

    /// Every note renders in every language with the date the frontend wrote, and the notes of a
    /// mirror that is merely behind are not warnings.
    #[test]
    fn every_note_renders_in_every_language() {
        let date = |at: u64| format!("<date {at}>");
        for (note, warning) in every_note() {
            assert_eq!(note.is_warning(), warning, "{note:?}");
            let message = note.message("core.db", &date);
            for language in Language::ALL {
                let catalog = Catalog::new(*language, Placeables::Plain);
                let rendered = catalog.try_format(&message).unwrap();
                assert!(rendered.contains("core.db"), "{language:?}: {rendered}");
            }
        }
        let behind = FreshnessNote::Behind { server: "s".to_owned(), last_modified: 5 };
        let english = Catalog::new(Language::English, Placeables::Plain);
        let rendered = english.try_format(&behind.message("core.db", &date)).unwrap();
        assert!(rendered.contains("<date 5>"), "{rendered}");
    }
}
