//! Whether a set of signature results satisfies a `SigLevel`.
//!
//! A pure function over values, separate from anything that talks to GnuPG. That is the same
//! reason `piko-txn`'s extraction decision is separate from extraction itself. This rule
//! decides whether piko will install code onto a system. So it has to be readable, and
//! enumerable in tests without a keyring.
//!
//! Transcribed from `_alpm_check_pgp_helper` (`signing.c:803`). libalpm spreads the same rule
//! across two functions. `_alpm_check_pgp_helper` decides, and `_alpm_process_siglist`
//! explains. The outcome travels as an `int` that is `-1` for every kind of failure.

use std::time::SystemTime;

use piko_db::config::SigLevel;

/// What GnuPG concluded about one signature.
///
/// Mirrors `alpm_sigstatus_t`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Status {
    /// The signature is cryptographically good.
    Valid,
    /// Good, but the signing key has since expired.
    ///
    /// Deliberately distinct from [`Status::Valid`] so it can be reported differently while
    /// being judged identically. See [`decide`].
    KeyExpired,
    /// The signature itself carried an expiry date that has passed.
    SigExpired,
    /// The signing key is not in the keyring.
    KeyUnknown,
    /// The signing key is present but disabled.
    ///
    /// GnuPG does not report this in a signature's status. It is read off the key.
    KeyDisabled,
    /// The signing key has been revoked.
    ///
    /// libalpm has no status for this and reports it as [`Status::Invalid`]. It is kept
    /// apart here because the remedy differs: a revoked key needs a new key, while an invalid
    /// signature suggests a corrupt or tampered file.
    KeyRevoked,
    /// The signature verifies, but over a digest too weak to bind it to the file: MD5, SHA-1,
    /// RIPEMD-160, or another GnuPG names as such, or none at all.
    ///
    /// A collision in the digest lets one signature cover two files, so a good status proves
    /// less than it says. GnuPG accepts a SHA-1 data signature, and libalpm reads no digest.
    WeakDigest {
        /// The digest's name, as GnuPG spells it.
        algorithm: &'static str,
    },
    /// The signature verifies, but the key that made it is too weak to trust: DSA of any size,
    /// ElGamal, or RSA shorter than 2048 bits.
    ///
    /// Whoever can factor or solve the key can sign as its owner. GnuPG reports a signature from
    /// such a key as good, and libalpm reads no key algorithm.
    WeakKey {
        /// The key's algorithm, as GnuPG spells it.
        algorithm: &'static str,
        /// The key's length in bits.
        bits: usize,
    },
    /// The signature verifies, and the subkey that made it is strong enough, but the primary key
    /// above that subkey is too weak to trust. The limits are those of [`Status::WeakKey`].
    ///
    /// The primary key certifies its subkeys. Whoever breaks it can add a signing subkey of their
    /// own, and GnuPG gives that subkey the validity of the whole key.
    WeakPrimaryKey {
        /// The primary key's algorithm, as GnuPG spells it.
        algorithm: &'static str,
        /// The primary key's length in bits.
        bits: usize,
    },
    /// The signature does not verify.
    Invalid,
}

/// How much the keyring trusts the signing key.
///
/// Mirrors `alpm_sigvalidity_t`, which GnuPG computes from the web of trust in `trustdb.gpg`.
/// piko does not compute this itself. That is the whole reason it verifies through GPGME.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Trust {
    /// Fully trusted. Every correctly-configured Arch keyring reaches this for packager keys.
    Full,
    /// Marginally trusted.
    Marginal,
    /// The key is known but its trust has not been established.
    Unknown,
    /// The key is explicitly distrusted.
    Never,
}

/// One signature over a file, as the keyring reports it.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct SignatureOutcome {
    /// Whether it verified.
    pub status: Status,
    /// How far the signing key is trusted.
    pub trust: Trust,
    /// The signing key's fingerprint, when GnuPG reported one.
    pub fingerprint: Option<String>,
    /// The primary user ID of the signing key, when the keyring holds the key.
    ///
    /// The owner of the key wrote it, so it proves nothing: it helps a user recognize the key, and
    /// the fingerprint names it. It is escaped by [`fn@piko_db::printable`], so a message can show
    /// it as it is.
    pub signer: Option<Box<str>>,
    /// When the signature was made, as the signature itself records it.
    ///
    /// This time is inside the signed data, so nobody without the key can change it. That makes
    /// it the one date about a signed repository database that a mirror cannot forge.
    /// `None` when GnuPG reported no time.
    pub created: Option<SystemTime>,
}

/// The newest creation time among the good signatures in `signatures`.
///
/// Only a signature that verified (a valid one, or a valid one whose key has since expired)
/// is counted. A bad signature proves nothing, so its time proves nothing either. Call this on
/// signatures that [`decide`] accepted.
#[must_use]
pub(crate) fn newest_creation(signatures: &[SignatureOutcome]) -> Option<SystemTime> {
    signatures
        .iter()
        .filter(|signature| matches!(signature.status, Status::Valid | Status::KeyExpired))
        .filter_map(|signature| signature.created)
        .max()
}

/// What a `SigLevel` asks of one kind of file.
///
/// `SigLevel` carries the package and database policies in one bitmask. This is one of them,
/// already selected, so the decision below cannot read the wrong half.
///
/// The fields are public and the struct is exhaustive on purpose. They are the four bits that
/// libalpm's `SigLevel` defines for one scope, and a caller builds a policy from them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Policy {
    /// Whether signatures are checked at all. `false` is `SigLevel = Never`.
    pub check: bool,
    /// Whether a missing signature is acceptable (`...Optional`).
    pub optional: bool,
    /// Whether marginal trust is acceptable (`TrustAll` sets this).
    pub marginal_ok: bool,
    /// Whether unknown trust is acceptable (`TrustAll` sets this).
    pub unknown_ok: bool,
}

impl Policy {
    /// The policy an unresolved level gets: a signature is required, from a fully trusted key.
    ///
    /// [`SigLevel::USE_DEFAULT`] means "not set here; inherit from the enclosing scope". Only
    /// the configuration knows that scope, so a level that still carries the sentinel states
    /// no policy at all. Its other bits are clear, and read as bits they say
    /// `SigLevel = Never`. A caller that passes one took a raw configuration field in place
    /// of `Options::effective_local_file_sig_level`, its remote counterpart, or
    /// `RepositoryConfig::effective_sig_level`. The strictest policy turns that mistake into
    /// a refused file, where the bits alone turn it into an unsigned install.
    const UNRESOLVED: Self =
        Self { check: true, optional: false, marginal_ok: false, unknown_ok: false };

    /// The policy `level` states for package files.
    ///
    /// `level` is a resolved level. One that still carries [`SigLevel::USE_DEFAULT`] gets the
    /// strictest policy, never the "no check" its clear bits spell: a required signature from
    /// a fully trusted key.
    #[must_use]
    pub fn for_package(level: SigLevel) -> Self {
        if level.contains(SigLevel::USE_DEFAULT) {
            return Self::UNRESOLVED;
        }
        Self {
            check: level.contains(SigLevel::PACKAGE),
            optional: level.contains(SigLevel::PACKAGE_OPTIONAL),
            marginal_ok: level.contains(SigLevel::PACKAGE_MARGINAL_OK),
            unknown_ok: level.contains(SigLevel::PACKAGE_UNKNOWN_OK),
        }
    }

    /// The policy `level` states for repository databases.
    ///
    /// As [`Self::for_package`], a level that still carries [`SigLevel::USE_DEFAULT`] gets the
    /// strictest policy.
    #[must_use]
    pub fn for_database(level: SigLevel) -> Self {
        if level.contains(SigLevel::USE_DEFAULT) {
            return Self::UNRESOLVED;
        }
        Self {
            check: level.contains(SigLevel::DATABASE),
            optional: level.contains(SigLevel::DATABASE_OPTIONAL),
            marginal_ok: level.contains(SigLevel::DATABASE_MARGINAL_OK),
            unknown_ok: level.contains(SigLevel::DATABASE_UNKNOWN_OK),
        }
    }
}

/// Why a file was refused.
///
/// A refusal that turns on who made the signature names the owner of the key in `signer`. One over
/// a weak digest or a weak key does not: the fingerprint and the algorithm are what matter there.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Rejection {
    /// The policy requires a signature and there was none.
    MissingRequired,
    /// The signing key is only marginally trusted.
    MarginalTrust {
        /// The key, when known.
        fingerprint: Option<String>,
        /// Who the key belongs to. See [`SignatureOutcome::signer`].
        signer: Option<Box<str>>,
    },
    /// The signing key's trust has not been established.
    UnknownTrust {
        /// The key, when known.
        fingerprint: Option<String>,
        /// Who the key belongs to. See [`SignatureOutcome::signer`].
        signer: Option<Box<str>>,
    },
    /// The signing key is explicitly distrusted.
    NeverTrust {
        /// The key, when known.
        fingerprint: Option<String>,
        /// Who the key belongs to. See [`SignatureOutcome::signer`].
        signer: Option<Box<str>>,
    },
    /// The signature carried an expiry date that has passed.
    SignatureExpired,
    /// The signing key is not in the keyring.
    KeyUnknown {
        /// The key GnuPG was looking for, when it said.
        fingerprint: Option<String>,
    },
    /// The signing key is disabled.
    KeyDisabled {
        /// The key.
        fingerprint: Option<String>,
        /// Who the key belongs to. See [`SignatureOutcome::signer`].
        signer: Option<Box<str>>,
    },
    /// The signing key has been revoked.
    KeyRevoked {
        /// The key.
        fingerprint: Option<String>,
        /// Who the key belongs to. See [`SignatureOutcome::signer`].
        signer: Option<Box<str>>,
    },
    /// The signature is made over a digest too weak to trust. See [`Status::WeakDigest`].
    WeakDigest {
        /// The key.
        fingerprint: Option<String>,
        /// The digest's name, as GnuPG spells it.
        algorithm: &'static str,
    },
    /// The signing key is too weak to trust. See [`Status::WeakKey`].
    WeakKey {
        /// The key.
        fingerprint: Option<String>,
        /// The key's algorithm, as GnuPG spells it.
        algorithm: &'static str,
        /// The key's length in bits.
        bits: usize,
    },
    /// The primary key of the signing key is too weak to trust. See [`Status::WeakPrimaryKey`].
    WeakPrimaryKey {
        /// The signing key, not its primary key.
        fingerprint: Option<String>,
        /// The primary key's algorithm, as GnuPG spells it.
        algorithm: &'static str,
        /// The primary key's length in bits.
        bits: usize,
    },
    /// The signature does not verify.
    Invalid,
}

impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Valid => f.write_str("valid"),
            Self::KeyExpired => f.write_str("valid, but the signing key has expired"),
            Self::SigExpired => f.write_str("expired"),
            Self::KeyUnknown => f.write_str("the signing key is not in the keyring"),
            Self::KeyDisabled => f.write_str("the signing key is disabled"),
            Self::KeyRevoked => f.write_str("the signing key is revoked"),
            Self::WeakDigest { algorithm } => write!(f, "weak digest {algorithm}"),
            Self::WeakKey { algorithm, bits } => {
                write!(f, "weak signing key, {bits}-bit {algorithm}")
            }
            Self::WeakPrimaryKey { algorithm, bits } => {
                write!(f, "weak primary key, {bits}-bit {algorithm}")
            }
            Self::Invalid => f.write_str("invalid"),
        }
    }
}

impl std::fmt::Display for Trust {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Full => "full",
            Self::Marginal => "marginal",
            Self::Unknown => "unknown",
            Self::Never => "never",
        })
    }
}

impl std::fmt::Display for Rejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        /// Renders a key for a message, with its owner when the keyring names one, or a stand-in
        /// when GnuPG named no key.
        fn key(fingerprint: Option<&String>, signer: Option<&str>) -> String {
            match (fingerprint, signer) {
                (None, _) => "an unnamed key".to_owned(),
                (Some(fingerprint), None) => fingerprint.clone(),
                (Some(fingerprint), Some(signer)) => format!("{fingerprint} ({signer})"),
            }
        }
        match self {
            Self::MissingRequired => f.write_str("it is not signed"),
            Self::MarginalTrust { fingerprint, signer } => {
                write!(
                    f,
                    "the signature from {} is only marginally trusted",
                    key(fingerprint.as_ref(), signer.as_deref())
                )
            }
            Self::UnknownTrust { fingerprint, signer } => {
                write!(
                    f,
                    "the signature from {} is of unknown trust",
                    key(fingerprint.as_ref(), signer.as_deref())
                )
            }
            Self::NeverTrust { fingerprint, signer } => {
                write!(
                    f,
                    "the signature from {} must never be trusted",
                    key(fingerprint.as_ref(), signer.as_deref())
                )
            }
            Self::SignatureExpired => f.write_str("the signature has expired"),
            Self::KeyUnknown { fingerprint } => {
                write!(
                    f,
                    "the signing key {} is not in the keyring",
                    key(fingerprint.as_ref(), None)
                )
            }
            Self::KeyDisabled { fingerprint, signer } => {
                write!(
                    f,
                    "the signing key {} is disabled",
                    key(fingerprint.as_ref(), signer.as_deref())
                )
            }
            Self::KeyRevoked { fingerprint, signer } => {
                write!(
                    f,
                    "the signing key {} has been revoked",
                    key(fingerprint.as_ref(), signer.as_deref())
                )
            }
            Self::WeakDigest { fingerprint, algorithm } => write!(
                f,
                "the signature from {} uses the weak digest {algorithm}",
                key(fingerprint.as_ref(), None)
            ),
            Self::WeakKey { fingerprint, algorithm, bits } => write!(
                f,
                "the signing key {} is a {bits}-bit {algorithm} key, which is too weak",
                key(fingerprint.as_ref(), None)
            ),
            Self::WeakPrimaryKey { fingerprint, algorithm, bits } => write!(
                f,
                "the signing key {} belongs to a {bits}-bit {algorithm} primary key, which is too \
                 weak",
                key(fingerprint.as_ref(), None)
            ),
            Self::Invalid => f.write_str("the signature is invalid"),
        }
    }
}

/// Whether a file may be used.
///
/// This enum is exhaustive on purpose. A third answer would change what every caller must do
/// with a file. It must break the build of each caller, not fall into a wildcard arm.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Verdict {
    /// It may. Carries whether anything was actually checked, which is what
    /// `%VALIDATION%` records.
    Accepted {
        /// Whether a signature was verified, as opposed to the policy not asking.
        verified: bool,
    },
    /// It may not, for this reason.
    Rejected(Rejection),
}

/// Decides whether `signatures` satisfy `policy`.
///
/// Every signature must pass. The first that does not decides the verdict.
///
/// # Two things a first reading of `signing.c` gets wrong
///
/// - **An expired key is not a rejection by itself.** `ALPM_SIGSTATUS_KEY_EXPIRED` falls
///   through into the same branch as `ALPM_SIGSTATUS_VALID` (`signing.c:830`), so it is judged
///   on trust alone. Only an expired signature (`SIG_EXPIRED`) is fatal whatever the trust.
///
///   In practice the trust decides, and it is not full. GnuPG 2.4 reports no trust status for
///   a signature from an expired key or an expired signing subkey, so GPGME reads its validity
///   as unknown. `TrustedOnly` refuses it, and `TrustAll` accepts it. Nothing compares the
///   signature's creation time with the key's expiry: GnuPG tests the expiry against the
///   current time, and the signer chooses the creation time. So "the signature was made while
///   the key was valid" is not a property this rule can rely on. A key that must stop signing
///   has to be revoked or disabled.
/// - **Every signature must pass, not just one of them.** libalpm's loop is
///   `for(num = 0; !ret && num < count; num++)`. It stops at the first failure and returns it.
///   A file carrying two signatures, one good and one invalid, is rejected. "Any valid
///   signature is enough" is the intuitive reading, and the insecure one.
#[must_use]
pub fn decide(signatures: &[SignatureOutcome], policy: Policy) -> Verdict {
    if !policy.check {
        // `SigLevel = Never`. Nothing was asked for, so nothing was verified. Saying
        // `verified: false` here is what keeps `%VALIDATION%` honest.
        return Verdict::Accepted { verified: false };
    }

    if signatures.is_empty() {
        return if policy.optional {
            Verdict::Accepted { verified: false }
        } else {
            Verdict::Rejected(Rejection::MissingRequired)
        };
    }

    for signature in signatures {
        let fingerprint = signature.fingerprint.clone();
        let signer = signature.signer.clone();
        match signature.status {
            // A signature from an expired key is judged on trust alone, as `signing.c:830`
            // does by falling through.
            Status::Valid | Status::KeyExpired => match signature.trust {
                Trust::Full => {}
                Trust::Marginal if policy.marginal_ok => {}
                Trust::Unknown if policy.unknown_ok => {}
                Trust::Marginal => {
                    return Verdict::Rejected(Rejection::MarginalTrust { fingerprint, signer });
                }
                Trust::Unknown => {
                    return Verdict::Rejected(Rejection::UnknownTrust { fingerprint, signer });
                }
                Trust::Never => {
                    return Verdict::Rejected(Rejection::NeverTrust { fingerprint, signer });
                }
            },
            Status::SigExpired => return Verdict::Rejected(Rejection::SignatureExpired),
            Status::KeyUnknown => {
                return Verdict::Rejected(Rejection::KeyUnknown { fingerprint });
            }
            Status::KeyDisabled => {
                return Verdict::Rejected(Rejection::KeyDisabled { fingerprint, signer });
            }
            Status::KeyRevoked => {
                return Verdict::Rejected(Rejection::KeyRevoked { fingerprint, signer });
            }
            Status::WeakDigest { algorithm } => {
                return Verdict::Rejected(Rejection::WeakDigest { fingerprint, algorithm });
            }
            Status::WeakKey { algorithm, bits } => {
                return Verdict::Rejected(Rejection::WeakKey { fingerprint, algorithm, bits });
            }
            Status::WeakPrimaryKey { algorithm, bits } => {
                return Verdict::Rejected(Rejection::WeakPrimaryKey {
                    fingerprint,
                    algorithm,
                    bits,
                });
            }
            Status::Invalid => return Verdict::Rejected(Rejection::Invalid),
        }
    }

    Verdict::Accepted { verified: true }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;

    fn made_at(status: Status, seconds: u64) -> SignatureOutcome {
        SignatureOutcome {
            status,
            trust: Trust::Full,
            fingerprint: None,
            signer: None,
            created: UNIX_EPOCH.checked_add(Duration::from_secs(seconds)),
        }
    }

    /// Only a good signature dates the file. A newer time on an invalid signature must not win.
    #[test]
    fn the_newest_creation_counts_good_signatures_only() {
        let signatures = [
            made_at(Status::Valid, 100),
            made_at(Status::KeyExpired, 200),
            made_at(Status::Invalid, 900),
        ];
        assert_eq!(newest_creation(&signatures), UNIX_EPOCH.checked_add(Duration::from_secs(200)));
        assert_eq!(newest_creation(&[]), None);
    }

    /// pacman's default for packages on a stock Arch system: Required, TrustedOnly.
    const REQUIRED_TRUSTED: Policy =
        Policy { check: true, optional: false, marginal_ok: false, unknown_ok: false };

    fn signature(status: Status, trust: Trust) -> SignatureOutcome {
        SignatureOutcome {
            status,
            trust,
            fingerprint: Some("ABC123".to_owned()),
            signer: Some("A B <a@example.invalid>".into()),
            created: None,
        }
    }

    /// A weak digest refuses the file whatever the trust and the policy, and names the digest.
    #[test]
    fn a_weak_digest_is_refused_whatever_the_trust() {
        let sigs = [signature(Status::WeakDigest { algorithm: "SHA1" }, Trust::Full)];
        let trust_all = Policy { marginal_ok: true, unknown_ok: true, ..REQUIRED_TRUSTED };
        let optional = Policy { optional: true, ..trust_all };
        for policy in [REQUIRED_TRUSTED, trust_all, optional] {
            assert_eq!(
                decide(&sigs, policy),
                Verdict::Rejected(Rejection::WeakDigest {
                    fingerprint: Some("ABC123".to_owned()),
                    algorithm: "SHA1",
                })
            );
        }
        assert_eq!(newest_creation(&[made_at(Status::WeakDigest { algorithm: "MD5" }, 9)]), None);
    }

    /// A weak key refuses the file whatever the trust and the policy, and names the key.
    #[test]
    fn a_weak_key_is_refused_whatever_the_trust() {
        let weak = Status::WeakKey { algorithm: "DSA", bits: 1024 };
        let sigs = [signature(weak, Trust::Full)];
        let trust_all = Policy { marginal_ok: true, unknown_ok: true, ..REQUIRED_TRUSTED };
        let optional = Policy { optional: true, ..trust_all };
        for policy in [REQUIRED_TRUSTED, trust_all, optional] {
            assert_eq!(
                decide(&sigs, policy),
                Verdict::Rejected(Rejection::WeakKey {
                    fingerprint: Some("ABC123".to_owned()),
                    algorithm: "DSA",
                    bits: 1024,
                })
            );
        }
        assert_eq!(newest_creation(&[made_at(weak, 9)]), None);
    }

    /// A weak primary key is as fatal as a weak signing key, whatever the trust.
    #[test]
    fn a_weak_primary_key_is_refused_whatever_the_trust() {
        let weak = Status::WeakPrimaryKey { algorithm: "RSA", bits: 1024 };
        let trust_all = Policy { marginal_ok: true, unknown_ok: true, ..REQUIRED_TRUSTED };
        for policy in [REQUIRED_TRUSTED, trust_all, Policy { optional: true, ..trust_all }] {
            assert_eq!(
                decide(&[signature(weak, Trust::Full)], policy),
                Verdict::Rejected(Rejection::WeakPrimaryKey {
                    fingerprint: Some("ABC123".to_owned()),
                    algorithm: "RSA",
                    bits: 1024,
                })
            );
        }
        assert_eq!(newest_creation(&[made_at(weak, 9)]), None);
    }

    #[test]
    fn a_fully_trusted_signature_is_accepted() {
        let sigs = [signature(Status::Valid, Trust::Full)];
        assert_eq!(decide(&sigs, REQUIRED_TRUSTED), Verdict::Accepted { verified: true });
    }

    /// libalpm's fall-through: the expired status alone refuses nothing. The trust decides.
    #[test]
    fn an_expired_key_is_judged_on_trust_not_rejected() {
        let sigs = [signature(Status::KeyExpired, Trust::Full)];
        assert_eq!(decide(&sigs, REQUIRED_TRUSTED), Verdict::Accepted { verified: true });
    }

    /// The trust GnuPG actually reports for an expired key is unknown, not full. So
    /// `TrustedOnly` refuses the signature, and only a policy that accepts unknown trust takes
    /// it.
    #[test]
    fn an_expired_key_with_the_trust_gnupg_reports_follows_the_unknown_trust_flag() {
        let sigs = [signature(Status::KeyExpired, Trust::Unknown)];
        assert!(matches!(
            decide(&sigs, REQUIRED_TRUSTED),
            Verdict::Rejected(Rejection::UnknownTrust { .. })
        ));
        let trust_all = Policy { marginal_ok: true, unknown_ok: true, ..REQUIRED_TRUSTED };
        assert_eq!(decide(&sigs, trust_all), Verdict::Accepted { verified: true });
    }

    /// An expired signature is fatal, unlike an expired key. The two are one character apart
    /// in `signing.c` and opposite in effect.
    #[test]
    fn an_expired_signature_is_rejected() {
        let sigs = [signature(Status::SigExpired, Trust::Full)];
        assert_eq!(decide(&sigs, REQUIRED_TRUSTED), Verdict::Rejected(Rejection::SignatureExpired));
    }

    #[test]
    fn an_unsigned_file_is_rejected_when_required_and_accepted_when_optional() {
        assert_eq!(decide(&[], REQUIRED_TRUSTED), Verdict::Rejected(Rejection::MissingRequired));

        let optional = Policy { optional: true, ..REQUIRED_TRUSTED };
        assert_eq!(decide(&[], optional), Verdict::Accepted { verified: false });
    }

    /// `SigLevel = Never` accepts without checking, and must not claim it verified anything.
    #[test]
    fn a_disabled_policy_accepts_without_claiming_verification() {
        let never = Policy { check: false, ..REQUIRED_TRUSTED };
        assert_eq!(decide(&[], never), Verdict::Accepted { verified: false });
        // Even a bad signature is not consulted, matching libalpm.
        let sigs = [signature(Status::Invalid, Trust::Never)];
        assert_eq!(decide(&sigs, never), Verdict::Accepted { verified: false });
    }

    #[test]
    fn marginal_and_unknown_trust_follow_their_flags() {
        let marginal = [signature(Status::Valid, Trust::Marginal)];
        assert!(matches!(
            decide(&marginal, REQUIRED_TRUSTED),
            Verdict::Rejected(Rejection::MarginalTrust { .. })
        ));
        let ok = Policy { marginal_ok: true, ..REQUIRED_TRUSTED };
        assert_eq!(decide(&marginal, ok), Verdict::Accepted { verified: true });

        let unknown = [signature(Status::Valid, Trust::Unknown)];
        assert!(matches!(
            decide(&unknown, REQUIRED_TRUSTED),
            Verdict::Rejected(Rejection::UnknownTrust { .. })
        ));
        let ok = Policy { unknown_ok: true, ..REQUIRED_TRUSTED };
        assert_eq!(decide(&unknown, ok), Verdict::Accepted { verified: true });
    }

    /// `Never` trust is refused however permissive the policy is. There is no flag for it.
    #[test]
    fn explicit_distrust_cannot_be_relaxed() {
        let sigs = [signature(Status::Valid, Trust::Never)];
        let permissive =
            Policy { optional: true, marginal_ok: true, unknown_ok: true, check: true };
        assert!(matches!(
            decide(&sigs, permissive),
            Verdict::Rejected(Rejection::NeverTrust { .. })
        ));
    }

    /// The security-critical one: all signatures must pass, not any.
    #[test]
    fn one_bad_signature_rejects_the_file_however_many_good_ones_there_are() {
        let sigs = [
            signature(Status::Valid, Trust::Full),
            signature(Status::Invalid, Trust::Full),
            signature(Status::Valid, Trust::Full),
        ];
        assert_eq!(decide(&sigs, REQUIRED_TRUSTED), Verdict::Rejected(Rejection::Invalid));
    }

    #[test]
    fn an_unknown_key_is_rejected_and_names_it() {
        let sigs = [signature(Status::KeyUnknown, Trust::Unknown)];
        assert_eq!(
            decide(&sigs, REQUIRED_TRUSTED),
            Verdict::Rejected(Rejection::KeyUnknown { fingerprint: Some("ABC123".to_owned()) })
        );
    }

    /// A disabled or revoked key is refused however far it is trusted, and whatever the policy
    /// relaxes. GnuPG reports both with the key's usual validity, often `Full`.
    #[test]
    fn a_disabled_or_revoked_key_is_refused_even_when_fully_trusted() {
        let permissive =
            Policy { check: true, optional: true, marginal_ok: true, unknown_ok: true };
        let disabled = [signature(Status::KeyDisabled, Trust::Full)];
        assert!(matches!(
            decide(&disabled, permissive),
            Verdict::Rejected(Rejection::KeyDisabled { .. })
        ));
        let revoked = [signature(Status::KeyRevoked, Trust::Full)];
        assert!(matches!(
            decide(&revoked, permissive),
            Verdict::Rejected(Rejection::KeyRevoked { .. })
        ));
    }

    /// `Optional` relaxes only absence. A signature that is present and bad is still fatal.
    #[test]
    fn optional_does_not_excuse_a_present_but_invalid_signature() {
        let optional = Policy { optional: true, ..REQUIRED_TRUSTED };
        let sigs = [signature(Status::Invalid, Trust::Full)];
        assert_eq!(decide(&sigs, optional), Verdict::Rejected(Rejection::Invalid));
    }

    /// The sentinel means "inherit", and its other bits are clear. Read as bits, it is
    /// `SigLevel = Never`: a frontend that passes a raw configuration field would install an
    /// unsigned file. Both scopes hold it to the strictest policy, whatever else it carries.
    #[test]
    fn an_unresolved_level_gets_the_strictest_policy_not_no_check() {
        let relaxed = SigLevel::USE_DEFAULT
            | SigLevel::PACKAGE_OPTIONAL
            | SigLevel::PACKAGE_UNKNOWN_OK
            | SigLevel::DATABASE_OPTIONAL
            | SigLevel::DATABASE_MARGINAL_OK;
        for level in [SigLevel::USE_DEFAULT, relaxed] {
            assert_eq!(Policy::for_package(level), REQUIRED_TRUSTED);
            assert_eq!(Policy::for_database(level), REQUIRED_TRUSTED);
        }
        assert_eq!(
            decide(&[], Policy::for_package(SigLevel::USE_DEFAULT)),
            Verdict::Rejected(Rejection::MissingRequired)
        );
        // The zero value is a resolved `SigLevel = Never`, and still asks for nothing.
        assert!(!Policy::for_package(SigLevel::default()).check);
        assert!(!Policy::for_database(SigLevel::default()).check);
    }

    #[test]
    fn policies_read_their_own_half_of_the_siglevel() {
        // Package half set, database half clear.
        let level = SigLevel::PACKAGE | SigLevel::PACKAGE_OPTIONAL;
        assert!(Policy::for_package(level).check);
        assert!(Policy::for_package(level).optional);
        assert!(!Policy::for_database(level).check);
    }
}
