//! Errors from signature verification.

use std::path::PathBuf;

/// A [`Result`](std::result::Result) with this crate's [`Error`].
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// The GnuPG operation an [`Error::Gpgme`] names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Operation {
    /// Reading a detached signature.
    ReadSignature,
    /// Reading the signature of a file.
    ReadSignatureOf,
    /// Reading the file a signature covers.
    ReadSignedFile,
    /// Verifying a signature.
    Verify,
    /// Looking up the key that made a signature.
    LookUpSigningKey,
}

impl std::fmt::Display for Operation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::ReadSignature => "read the signature",
            Self::ReadSignatureOf => "read the signature of",
            Self::ReadSignedFile => "read the signed file",
            Self::Verify => "verify",
            Self::LookUpSigningKey => "look up the signing key of",
        })
    }
}

/// piko could not get an answer, as opposed to a file simply failing verification.
///
/// An untrusted signature is not an error. It is [`crate::Verdict::Rejected`], an answer the caller
/// asked for.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The keyring directory cannot be used.
    #[error("the keyring at {} cannot be used: {reason}", home.display())]
    KeyringUnusable {
        /// The GnuPG home directory that was tried.
        home: PathBuf,
        /// Why it could not be used.
        reason: String,
    },

    /// GnuPG could not carry out an operation.
    ///
    /// Carries GPGME's message as text rather than its error type. The type is not `Send`,
    /// and a caller that wants to react to a specific code should read a
    /// [`crate::Verdict`] instead.
    #[error("failed to {action} {}: {message}", path.display())]
    Gpgme {
        /// The file involved.
        path: PathBuf,
        /// What was being attempted.
        action: Operation,
        /// What GnuPG said, as text.
        message: String,
    },

    /// GnuPG was given a signature, and stopped before it judged it.
    ///
    /// The signature may be good or bad. A user who cannot write the keyring meets this when
    /// GnuPG has to recompute the validity of the keys, which `piko key updatedb` does as root.
    #[error(
        "GnuPG stopped before it judged the signature of {}; run `piko key updatedb` as root, \
         then try again",
        path.display()
    )]
    NoResult {
        /// The file the signature covers.
        path: PathBuf,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A transaction hands errors between threads. A bound that is not asserted is one that
    /// quietly disappears. This is also why `Gpgme` carries a `String`.
    #[test]
    fn error_is_send_sync_static() {
        const fn assert_send_sync<T: Send + Sync + 'static>() {}
        assert_send_sync::<Error>();
    }

    #[test]
    fn a_keyring_error_names_the_directory() {
        let error = Error::KeyringUnusable {
            home: PathBuf::from("/etc/pacman.d/gnupg"),
            reason: "not a directory".to_owned(),
        };
        assert!(error.to_string().contains("/etc/pacman.d/gnupg"), "{error}");
    }
}
