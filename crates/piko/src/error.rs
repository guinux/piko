//! The error type every subcommand dispatch path propagates.
//!
//! The CLI has failures of its own, which no library crate has a type for. One enum with a `From`
//! for each source keeps [`crate::main`]'s dispatch at `?` throughout, and a rejection says what it
//! is: a refused `core.db` does not read as an I/O error.
//!
//! Rendering is [`crate::output::report`]'s job. It prints this and then walks
//! [`std::error::Error::source`]. That is why the variants that wrap another error keep it as a
//! `#[source]` rather than folding it into their own message.

use std::path::PathBuf;

/// Anything that stops a `piko` subcommand before it can print its answer.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A database, an archive, or a configuration file could not be read.
    ///
    /// This is transparent. `piko_db::Error` already names the path and the operation, and
    /// its own `source` chain carries the reason. Wrapping it in a second message would only
    /// repeat one of them.
    #[error(transparent)]
    Db(#[from] piko_db::Error),

    /// The `pacman.conf` a subcommand cannot proceed without could not be read.
    ///
    /// Distinct from [`Error::Db`] because it is not a read failure the caller can retry
    /// differently. See [`crate::context::require_pacman_config`] for which subcommands can
    /// fall back to a default instead, and which cannot.
    #[error(transparent)]
    Config(#[from] crate::context::ConfigUnavailable),

    /// A `--repo` argument is not a syntactically valid repository name.
    #[error("{}", crate::i18n::tr!("error-invalid-repo-name", name = .name.as_str()))]
    InvalidRepoName {
        /// What was typed.
        name: String,
    },

    /// A repository archive's signature was refused, or could not be checked.
    ///
    /// Its own variant, never a `piko_db::Error`: the refusal is not an I/O error, and "failed
    /// to open core.db" would name the wrong failure. [`crate::output::describe`] renders it in
    /// the language of the user.
    #[error(transparent)]
    DatabaseRefused(piko_sig::DatabaseRefusal),

    /// A command that writes to a system path was run by a user that is not root.
    ///
    /// See [`crate::privilege`] for which paths count as the system's.
    #[error("{}", crate::i18n::tr!(
        "error-not-root",
        command = *.command,
        path = .path.display().to_string(),
        flags = .flags.as_str()
    ))]
    NotRoot {
        /// The subcommand, as typed.
        command: &'static str,
        /// The system path the command would change.
        path: PathBuf,
        /// The flags that name paths the user can own instead, in the language of the user.
        flags: String,
    },

    /// The handler that stops a download or a commit cleanly on a signal could not start.
    ///
    /// The command stops, see [`crate::signal::install_cancel_handler`].
    #[error("{}", crate::i18n::tr!("error-signal-handler"))]
    SignalHandler(#[source] std::io::Error),
}
