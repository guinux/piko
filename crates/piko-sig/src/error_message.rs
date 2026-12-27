//! The [`Message`] of each error this crate returns, and of each [`Rejection`], [`Status`] and
//! [`Trust`], for a frontend that renders it in the language of its user.
//!
//! Each message renders in English exactly as the type's `Display` writes it. The tests below
//! build one value of every variant and compare the two.
//!
//! What GnuPG says stays English.

use piko_i18n::{Arg, Localize, Message};

use crate::database::DatabaseRefusal;
use crate::decision::{Rejection, Status, Trust};
use crate::error::{Error, Operation};

impl Localize for DatabaseRefusal {
    fn message(&self) -> Message {
        match self {
            Self::Rejected { archive, rejection } => Message::new("sig-error-database-rejected")
                .arg("archive", archive.display().to_string())
                .arg("reason", rejection.message()),
            Self::Uncheckable { archive, .. } => Message::new("sig-error-database-uncheckable")
                .arg("archive", archive.display().to_string()),
        }
    }
}

impl Localize for Error {
    fn message(&self) -> Message {
        match self {
            Self::KeyringUnusable { home, reason } => Message::new("sig-error-keyring-unusable")
                .arg("home", home.display().to_string())
                .arg("reason", reason.as_str()),
            Self::Gpgme { path, action, message } => Message::new("sig-error-gpgme")
                .arg("action", action.message())
                .arg("path", path.display().to_string())
                .arg("message", message.as_str()),
            Self::NoResult { path } => {
                Message::new("sig-error-no-result").arg("path", path.display().to_string())
            }
        }
    }
}

impl Localize for Operation {
    fn message(&self) -> Message {
        Message::new(match self {
            Self::ReadSignature => "sig-op-read-signature",
            Self::ReadSignatureOf => "sig-op-read-signature-of",
            Self::ReadSignedFile => "sig-op-read-signed-file",
            Self::Verify => "sig-op-verify",
            Self::LookUpSigningKey => "sig-op-look-up-signing-key",
        })
    }
}

/// The key a rejection names: its fingerprint, with its owner when the keyring names one, or a
/// phrase for a key with no fingerprint.
fn key(fingerprint: Option<&String>, signer: Option<&str>) -> Arg {
    match (fingerprint, signer) {
        (None, _) => Message::new("sig-unnamed-key").into(),
        (Some(fingerprint), None) => Arg::from(fingerprint),
        (Some(fingerprint), Some(signer)) => Message::new("sig-named-key")
            .arg("fingerprint", fingerprint.as_str())
            .arg("owner", signer)
            .into(),
    }
}

impl Localize for Rejection {
    fn message(&self) -> Message {
        match self {
            Self::MissingRequired => Message::new("sig-rejection-missing-required"),
            Self::MarginalTrust { fingerprint, signer } => {
                Message::new("sig-rejection-marginal-trust")
                    .arg("key", key(fingerprint.as_ref(), signer.as_deref()))
            }
            Self::UnknownTrust { fingerprint, signer } => {
                Message::new("sig-rejection-unknown-trust")
                    .arg("key", key(fingerprint.as_ref(), signer.as_deref()))
            }
            Self::NeverTrust { fingerprint, signer } => Message::new("sig-rejection-never-trust")
                .arg("key", key(fingerprint.as_ref(), signer.as_deref())),
            Self::SignatureExpired => Message::new("sig-rejection-signature-expired"),
            Self::KeyUnknown { fingerprint } => Message::new("sig-rejection-key-unknown")
                .arg("key", key(fingerprint.as_ref(), None)),
            Self::KeyDisabled { fingerprint, signer } => Message::new("sig-rejection-key-disabled")
                .arg("key", key(fingerprint.as_ref(), signer.as_deref())),
            Self::KeyRevoked { fingerprint, signer } => Message::new("sig-rejection-key-revoked")
                .arg("key", key(fingerprint.as_ref(), signer.as_deref())),
            Self::WeakDigest { fingerprint, algorithm } => {
                Message::new("sig-rejection-weak-digest")
                    .arg("key", key(fingerprint.as_ref(), None))
                    .arg("algorithm", *algorithm)
            }
            Self::WeakKey { fingerprint, algorithm, bits } => {
                Message::new("sig-rejection-weak-key")
                    .arg("key", key(fingerprint.as_ref(), None))
                    .arg("algorithm", *algorithm)
                    .arg("bits", *bits)
            }
            Self::WeakPrimaryKey { fingerprint, algorithm, bits } => {
                Message::new("sig-rejection-weak-primary-key")
                    .arg("key", key(fingerprint.as_ref(), None))
                    .arg("algorithm", *algorithm)
                    .arg("bits", *bits)
            }
            Self::Invalid => Message::new("sig-rejection-invalid"),
        }
    }
}

impl Rejection {
    /// What the user can do about this refusal, as messages to show after it: none for most.
    ///
    /// An unknown key has two: one for a key of the distribution, whose keyring package brings
    /// it, and one for any other key, which the user has to check before trusting it.
    #[must_use]
    pub fn remedies(&self) -> Vec<Message> {
        match self {
            Self::KeyUnknown { .. } => vec![
                Message::new("sig-remedy-key-of-distribution"),
                Message::new("sig-remedy-key-of-other"),
            ],
            _ => Vec::new(),
        }
    }
}

impl Localize for Status {
    fn message(&self) -> Message {
        match self {
            Self::Valid => Message::new("sig-status-valid"),
            Self::KeyExpired => Message::new("sig-status-key-expired"),
            Self::SigExpired => Message::new("sig-status-signature-expired"),
            Self::KeyUnknown => Message::new("sig-status-key-unknown"),
            Self::KeyDisabled => Message::new("sig-status-key-disabled"),
            Self::KeyRevoked => Message::new("sig-status-key-revoked"),
            Self::WeakDigest { algorithm } => {
                Message::new("sig-status-weak-digest").arg("algorithm", *algorithm)
            }
            Self::WeakKey { algorithm, bits } => {
                Message::new("sig-status-weak-key").arg("algorithm", *algorithm).arg("bits", *bits)
            }
            Self::WeakPrimaryKey { algorithm, bits } => Message::new("sig-status-weak-primary-key")
                .arg("algorithm", *algorithm)
                .arg("bits", *bits),
            Self::Invalid => Message::new("sig-status-invalid"),
        }
    }
}

impl Localize for Trust {
    fn message(&self) -> Message {
        Message::new(match self {
            Self::Full => "sig-trust-full",
            Self::Marginal => "sig-trust-marginal",
            Self::Unknown => "sig-trust-unknown",
            Self::Never => "sig-trust-never",
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use piko_i18n::{Catalog, Language, Placeables};

    use super::*;

    /// One value of every variant of [`Error`], [`Rejection`], [`Status`] and [`Trust`], with
    /// arguments distinct from each other, so a message that swaps two variables renders
    /// differently from `Display`.
    fn every_message() -> Vec<(String, Message)> {
        let mut errors = vec![
            Error::KeyringUnusable {
                home: PathBuf::from("/etc/pacman.d/gnupg"),
                reason: "not a directory".to_owned(),
            },
            Error::NoResult { path: PathBuf::from("/a/core.db") },
        ];
        errors.extend(
            [
                Operation::ReadSignature,
                Operation::ReadSignatureOf,
                Operation::ReadSignedFile,
                Operation::Verify,
                Operation::LookUpSigningKey,
            ]
            .map(|action| Error::Gpgme {
                path: PathBuf::from("/a/core.db"),
                action,
                message: "bad data".to_owned(),
            }),
        );
        let named = || Some("0123456789ABCDEF".to_owned());
        let owner = || Some(Box::from("A B <a@example.invalid>"));
        let mut rejections = vec![
            Rejection::MissingRequired,
            Rejection::SignatureExpired,
            Rejection::Invalid,
            Rejection::WeakKey { fingerprint: named(), algorithm: "RSA", bits: 1024 },
            Rejection::WeakPrimaryKey { fingerprint: named(), algorithm: "RSA", bits: 1024 },
        ];
        for (fingerprint, signer) in [(named(), owner()), (named(), None), (None, None)] {
            rejections.extend([
                Rejection::MarginalTrust {
                    fingerprint: fingerprint.clone(),
                    signer: signer.clone(),
                },
                Rejection::UnknownTrust {
                    fingerprint: fingerprint.clone(),
                    signer: signer.clone(),
                },
                Rejection::NeverTrust { fingerprint: fingerprint.clone(), signer: signer.clone() },
                Rejection::KeyUnknown { fingerprint: fingerprint.clone() },
                Rejection::KeyDisabled { fingerprint: fingerprint.clone(), signer: signer.clone() },
                Rejection::KeyRevoked { fingerprint: fingerprint.clone(), signer: signer.clone() },
                Rejection::WeakDigest { fingerprint: fingerprint.clone(), algorithm: "SHA1" },
            ]);
        }
        // A match with no wildcard arm: a new variant fails to compile here until it has a
        // sample above.
        for error in &errors {
            match error {
                Error::KeyringUnusable { .. } | Error::Gpgme { .. } | Error::NoResult { .. } => {}
            }
        }
        for rejection in &rejections {
            match rejection {
                Rejection::MissingRequired
                | Rejection::MarginalTrust { .. }
                | Rejection::UnknownTrust { .. }
                | Rejection::NeverTrust { .. }
                | Rejection::SignatureExpired
                | Rejection::KeyUnknown { .. }
                | Rejection::KeyDisabled { .. }
                | Rejection::KeyRevoked { .. }
                | Rejection::WeakDigest { .. }
                | Rejection::WeakKey { .. }
                | Rejection::WeakPrimaryKey { .. }
                | Rejection::Invalid => {}
            }
        }
        let refusals = [
            DatabaseRefusal::Rejected {
                archive: PathBuf::from("/b/extra.db"),
                rejection: Rejection::Invalid,
            },
            DatabaseRefusal::Uncheckable {
                archive: PathBuf::from("/c/multilib.db"),
                source: Error::KeyringUnusable {
                    home: PathBuf::from("/etc/pacman.d/gnupg"),
                    reason: "not a directory".to_owned(),
                },
            },
        ];
        for refusal in &refusals {
            match refusal {
                DatabaseRefusal::Rejected { .. } | DatabaseRefusal::Uncheckable { .. } => {}
            }
        }
        let statuses = [
            Status::Valid,
            Status::KeyExpired,
            Status::SigExpired,
            Status::KeyUnknown,
            Status::KeyDisabled,
            Status::KeyRevoked,
            Status::WeakDigest { algorithm: "SHA1" },
            Status::WeakKey { algorithm: "RSA", bits: 1024 },
            Status::WeakPrimaryKey { algorithm: "RSA", bits: 1024 },
            Status::Invalid,
        ];
        for status in &statuses {
            match status {
                Status::Valid
                | Status::KeyExpired
                | Status::SigExpired
                | Status::KeyUnknown
                | Status::KeyDisabled
                | Status::KeyRevoked
                | Status::WeakDigest { .. }
                | Status::WeakKey { .. }
                | Status::WeakPrimaryKey { .. }
                | Status::Invalid => {}
            }
        }
        let trusts = [Trust::Full, Trust::Marginal, Trust::Unknown, Trust::Never];
        for trust in &trusts {
            match trust {
                Trust::Full | Trust::Marginal | Trust::Unknown | Trust::Never => {}
            }
        }
        let mut all: Vec<(String, Message)> =
            errors.iter().map(|each| (each.to_string(), each.message())).collect();
        all.extend(rejections.iter().map(|each| (each.to_string(), each.message())));
        all.extend(refusals.iter().map(|each| (each.to_string(), each.message())));
        all.extend(statuses.iter().map(|each| (each.to_string(), each.message())));
        all.extend(trusts.iter().map(|each| (each.to_string(), each.message())));
        all
    }

    #[test]
    fn the_english_catalog_renders_each_error_as_display_does() {
        let catalog = Catalog::new(Language::English, Placeables::Plain);
        for (display, message) in every_message() {
            assert_eq!(catalog.try_format(&message), Ok(display));
        }
    }

    #[test]
    fn every_language_renders_each_error() {
        for language in Language::ALL {
            let catalog = Catalog::new(*language, Placeables::Plain);
            for (_, message) in every_message() {
                let rendered = catalog.try_format(&message);
                assert!(rendered.is_ok(), "{language:?}: {rendered:?}");
            }
        }
    }

    #[test]
    fn an_unknown_key_alone_has_remedies_and_each_language_renders_them() {
        let remedies = Rejection::KeyUnknown { fingerprint: None }.remedies();
        assert_eq!(remedies.len(), 2);
        for language in Language::ALL {
            let catalog = Catalog::new(*language, Placeables::Plain);
            for remedy in &remedies {
                let rendered = catalog.try_format(remedy);
                assert!(rendered.is_ok(), "{language:?}: {rendered:?}");
            }
        }
        // A bad signature is not a missing key: importing one must not be proposed.
        assert!(Rejection::Invalid.remedies().is_empty());
    }
}
