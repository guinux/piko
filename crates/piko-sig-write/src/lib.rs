//! Administers a GnuPG keyring: creates it, imports keys into it, and grants them trust.
//!
//! This is a separate crate from `piko-sig`, not a module inside it, so a verifier cannot link
//! an administrator. `piko-txn`'s `Transaction::verify` has no legitimate need to import a key
//! or edit trust. A crate boundary turns that from a code-review question into a compile error
//! — the same rule `piko-db-write` already applies to `piko-db`.
//!
//! The dependency runs one way. This crate calls `piko_sig::ensure_trusted_keyring` to refuse a
//! keyring another user could change, and `piko_sig::open_context` to bind a GPGME context to
//! a directory. Both are identical on the two sides of the split. It otherwise never
//! references `piko-sig`'s verification path, except in [`fn@verify`]. `piko-sig` never
//! references this crate.
//!
//! # A keyring another user could change is refused
//!
//! [`KeyringAdmin::init`] and [`KeyringAdmin::open`] apply the rule
//! [`piko_sig::Keyring::open`] applies, before GnuPG starts. GnuPG reads `gpg.conf` from the
//! keyring and starts the agent it names, so an administrator that ran over such a keyring
//! would run another user's program with its own privileges.
//!
//! # Why GPGME, never a `gpg` subprocess
//!
//! `piko-sig` chose GPGME over a pure-Rust OpenPGP library because `SigLevel`'s `TrustedOnly`
//! is defined in terms of GnuPG's own trust computation, and a pure-Rust parse of a real
//! keyring silently dropped every subkey. That same reasoning rules out the other common
//! shortcut: `pacman-key` itself is a shell script driving the `gpg` binary as a subprocess.
//! This crate does not do that. Every operation here — key generation, import, local signing,
//! ownertrust, disabling a key — goes through `gpgme`'s C API bindings, the same library
//! `piko-sig` already links, so administering a keyring adds no new binary dependency and no
//! subprocess/argv attack surface.
//!
//! # Stability
//!
//! Each public item has one path, from the crate root. Two rules say which types a later
//! release can extend without a breaking change:
//!
//! - **A result, a report, a diagnostic or a failure is `#[non_exhaustive]`:**
//!   [`ImportSummary`], [`InitOutcome`], [`KeyInfo`], [`ListedKey`], [`Origin`], [`Overview`],
//!   [`PopulateSummary`], [`Verification`], [`Error`]. A later release can add a variant or a field. Match it with a wildcard arm.
//! - **A decision, and a closed set, are exhaustive.** A new variant changes what every caller
//!   must do, so it must break the build of each caller: [`OwnerTrust`].
//!
//! # Example
//!
//! Bootstrapping a keyring the way `pacman-key --init` plus `--populate` does: create the
//! layout and the master key, import a vendor's keys, then locally sign one so GnuPG treats it
//! as trusted.
//!
//! ```rust,no_run
//! use std::path::Path;
//!
//! use piko_sig_write::KeyringAdmin;
//!
//! // Idempotent: an already-initialized keyring is left alone.
//! let (admin, outcome) = KeyringAdmin::init("/etc/pacman.d/gnupg")?;
//! if outcome.master_key_created {
//!     println!("generated a new master signing key");
//! }
//!
//! let summary = admin.import(Path::new("/usr/share/pacman/keyrings/archlinux.gpg"))?;
//! println!("{} of {} keys imported", summary.imported, summary.considered);
//!
//! // Certifying with the master key is what turns a merely present key into a trusted one.
//! // Any of the fingerprints `list_keys` returns would do here.
//! for key in admin.list_keys()? {
//!     if admin.lsign(&key.fingerprint)? {
//!         println!("{} locally signed", key.fingerprint);
//!     }
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # What is not here
//!
//! No keyserver or WKD lookups (`gpg --recv-keys`/`--refresh-keys`), and no interactive trust
//! editing (`gpg --edit-key`'s REPL). Both need a human or a network in the loop that this
//! crate deliberately does not assume, and `piko key` offers neither.

mod admin;
mod edit;
mod error;
mod error_message;
mod overview;
mod populate;
#[cfg(test)]
mod throwaway;
mod verify;

pub use admin::{ImportSummary, InitOutcome, KeyInfo, KeyringAdmin, OwnerTrust};
pub use error::{Error, Operation, Result};
pub use overview::{DEFAULT_KEYRINGS_DIR, ListedKey, Origin, Overview};
pub use populate::{PopulateSummary, SideFile, SkippedLine, discover_keyrings};
pub use verify::{Verification, verify};
