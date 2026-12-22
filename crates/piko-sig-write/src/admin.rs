//! Creating a keyring, importing keys into it, and granting or revoking their trust.

use std::{
    fs::File,
    io::{Read as _, Write as _},
    os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use rustix::fs::OFlags;

use crate::{
    edit::ScriptedInteractor,
    error::{Error, Operation, Result},
};

/// The agent socket GnuPG binds inside a keyring directory, when no runtime directory is
/// available to hold it.
const AGENT_SOCKET: &str = "S.gpg-agent";

/// The longest agent socket path GnuPG will bind, in bytes.
///
/// `sockaddr_un::sun_path` is 108 bytes on Linux. GnuPG keeps a margin for the longer names it
/// derives from this one (`S.gpg-agent.extra`, `.browser`, `.ssh`). Measured by bisection
/// against GnuPG 2.4: 98 binds, 99 reports "socket name … is too long".
const MAX_AGENT_SOCKET_LEN: usize = 98;

/// The identity piko's own local signing key is generated and found under.
///
/// Distinct from pacman-key's own "Pacman Keyring Master Key <pacman@localhost>" so the two
/// tools' keys never collide inside a keyring shared between them.
pub(crate) const MASTER_KEY_USERID: &str = "piko Local Keyring Master Key <piko@localhost>";

/// A key's ownertrust: how much its own certifications of *other* keys should count towards their
/// validity.
///
/// Mirrors [`gpgme::Validity`]'s six levels; kept as piko's own type so no `gpgme` type crosses
/// this crate's public API.
///
/// This enum is exhaustive on purpose. A caller passes a level to
/// [`KeyringAdmin::set_owner_trust`], and GnuPG's ownertrust model has had these six levels
/// since its start.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OwnerTrust {
    /// No ownertrust has been assigned.
    Unknown,
    /// Explicitly recorded as "I don't know or won't say".
    Undefined,
    /// This key's certifications must never count.
    Never,
    /// This key's certifications count partially (GnuPG's default needs three marginal
    /// certifiers to reach full validity).
    Marginal,
    /// This key's certifications count fully on their own.
    Full,
    /// This key is trusted absolutely — normally reserved for keys piko holds the secret half
    /// of.
    Ultimate,
}

impl std::fmt::Display for OwnerTrust {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Unknown => "unknown",
            Self::Undefined => "undefined",
            Self::Never => "never",
            Self::Marginal => "marginal",
            Self::Full => "full",
            Self::Ultimate => "ultimate",
        })
    }
}

impl OwnerTrust {
    /// Parses `gpg --export-ownertrust`'s numeric code, which is also the `-trusted` file's `LEVEL`
    /// field: `1..=6`, as GnuPG 2.4.9 writes them.
    ///
    /// The interactive `trust` menu offers neither `Unknown` nor `Undefined`, the states of a key
    /// nobody has judged. An ownertrust dump holds them, so this parser accepts all six.
    pub(crate) fn from_file_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Unknown),
            2 => Some(Self::Undefined),
            3 => Some(Self::Never),
            4 => Some(Self::Marginal),
            5 => Some(Self::Full),
            6 => Some(Self::Ultimate),
            _ => None,
        }
    }

    /// The digit `--edit-key`'s `trust` subcommand's `edit_ownertrust.value` prompt expects.
    ///
    /// # Errors
    ///
    /// [`Error::Gpgme`] for [`Self::Unknown`]/[`Self::Undefined`]. GnuPG's interactive trust
    /// menu has no option that sets either. Both are only ever the *absence* of a trust
    /// judgement, not something `--edit-key` can be asked to produce.
    fn interactive_digit(self) -> Result<&'static str> {
        match self {
            Self::Never => Ok("2"),
            Self::Marginal => Ok("3"),
            Self::Full => Ok("4"),
            Self::Ultimate => Ok("5"),
            Self::Unknown | Self::Undefined => Err(Error::gpgme(
                PathBuf::new(),
                Operation::SetOwnertrustLevel,
                format!("{self:?} cannot be assigned through the trust menu"),
            )),
        }
    }
}

impl OwnerTrust {
    /// The order of the levels, from no judgement to absolute trust.
    pub(crate) const fn rank(self) -> u8 {
        match self {
            Self::Unknown => 0,
            Self::Undefined => 1,
            Self::Never => 2,
            Self::Marginal => 3,
            Self::Full => 4,
            Self::Ultimate => 5,
        }
    }

    /// The level GPGME reports for a key. It is not a `From` impl, so no `gpgme` type is part
    /// of this crate's interface.
    pub(crate) fn from_gpgme(validity: gpgme::Validity) -> Self {
        match validity {
            gpgme::Validity::Undefined => Self::Undefined,
            gpgme::Validity::Never => Self::Never,
            gpgme::Validity::Marginal => Self::Marginal,
            gpgme::Validity::Full => Self::Full,
            gpgme::Validity::Ultimate => Self::Ultimate,
            _ => Self::Unknown,
        }
    }
}

/// One key in the keyring, as reported by [`KeyringAdmin::list_keys`].
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct KeyInfo {
    /// The key's full fingerprint.
    pub fingerprint: String,
    /// Every user ID string (`"Name <email>"`), in keyring order. A byte that is not UTF-8 reads as
    /// U+FFFD: a user ID left out would hide who a key claims to be.
    pub user_ids: Vec<String>,
    /// How much this key's own certifications of other keys count.
    pub owner_trust: OwnerTrust,
    /// Whether the key has been disabled (`piko key delete`'s softer sibling).
    pub is_disabled: bool,
    /// Whether the key (or its primary user ID) has been revoked.
    pub is_revoked: bool,
    /// Whether the key has expired.
    pub is_expired: bool,
    /// How valid GnuPG holds the key, on the scale of ownertrust: the best level of its user
    /// IDs. A signature verifies under `TrustedOnly` only from a key of [`OwnerTrust::Full`]
    /// validity or more.
    pub validity: OwnerTrust,
    /// The algorithm of the primary key, as GnuPG names it: `rsa4096`, `ed25519`.
    pub algorithm: String,
    /// When the primary key was created, if GnuPG knows.
    pub created: Option<SystemTime>,
    /// When the primary key expires, or `None` when it never does.
    pub expires: Option<SystemTime>,
    /// Whether a key of this keyring with [`OwnerTrust::Ultimate`] ownertrust, the local master
    /// key, certified the primary user ID with a local signature, as [`KeyringAdmin::lsign`]
    /// does.
    pub locally_signed: bool,
}

/// A summary of one [`KeyringAdmin::import`] or [`KeyringAdmin::populate`] call.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub struct ImportSummary {
    /// Keys found in the imported material.
    pub considered: u32,
    /// Keys actually added or updated.
    pub imported: u32,
    /// Keys already present, identically.
    pub unchanged: u32,
    /// New certifications learned.
    pub new_signatures: u32,
    /// New revocations learned.
    pub new_revocations: u32,
}

impl ImportSummary {
    /// The counts GPGME reports for an import. It is not a `From` impl, so no `gpgme` type is
    /// part of this crate's interface.
    pub(crate) fn from_gpgme(result: &gpgme::ImportResult) -> Self {
        Self {
            considered: result.considered(),
            imported: result.imported(),
            unchanged: result.unchanged(),
            new_signatures: result.new_signatures(),
            new_revocations: result.new_revocations(),
        }
    }
}

/// What [`KeyringAdmin::init`] did.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct InitOutcome {
    /// Whether a new master signing key was generated. `false` means an existing one (from an
    /// earlier `init`) was kept.
    pub master_key_created: bool,
    /// Whether the new key replaces a master key that no longer has ultimate ownertrust, as after
    /// the loss of `trustdb.gpg`.
    ///
    /// Only ever `true` with [`Self::master_key_created`]. The keyring then trusts no key until
    /// [`KeyringAdmin::populate`] runs again, and [`KeyringAdmin::lsign`] for each key the user
    /// added. The old key stays in the keyring, with no effect.
    pub master_key_replaced: bool,
    /// Whether an existing master key carried an expiry date that this call removed.
    ///
    /// Always `false` when [`Self::master_key_created`] is `true`: a new key is generated
    /// without one.
    pub master_key_expiry_removed: bool,
}

/// Administers a GnuPG keyring: creates it, imports keys, and grants or revokes their trust.
///
/// Holds only the path, the same design [`piko_sig::Keyring`] uses and for the same reason. A
/// GPGME context is not `Sync`, so one is opened per operation rather than cached.
#[derive(Clone, Debug)]
pub struct KeyringAdmin {
    home: PathBuf,
}

impl KeyringAdmin {
    /// Builds an [`Error::Gpgme`], naming the socket-path limit when that limit is what stopped an
    /// agent from starting.
    ///
    /// GPGME reports every such failure as `No agent running`, because `gpg-agent` writes the real
    /// reason to a stderr GPGME discards.
    ///
    /// GnuPG binds the agent socket in `/run/user/<uid>/gnupg` when that directory exists, and in
    /// the keyring home when it does not: in a container, or in a user namespace mapped to root.
    /// [`MAX_AGENT_SOCKET_LEN`] then bounds the path.
    ///
    /// The check runs only after GnuPG has already refused, never before. A long keyring path is
    /// perfectly usable whenever the standard socket directory exists.
    fn agent_error(&self, action: Operation, source: &gpgme::Error) -> Error {
        let mut message = source.to_string();
        if source.code() == gpgme::Error::NO_AGENT.code() {
            let socket = self.home.join(AGENT_SOCKET);
            let length = socket.as_os_str().as_encoded_bytes().len();
            if length > MAX_AGENT_SOCKET_LEN {
                message = format!(
                    "{message}; the agent socket {} would be {length} bytes, over the {} \
                     GnuPG binds, so no agent can start here. Use a shorter --gpgdir.",
                    socket.display(),
                    MAX_AGENT_SOCKET_LEN,
                );
            }
        }
        Error::Gpgme { path: self.home.clone(), action, message }
    }

    /// Creates `home` (mode `0755`) if it does not exist yet. It then generates piko's local
    /// master signing key inside it, if none exists yet.
    ///
    /// Idempotent: calling this again against an already-initialized keyring changes nothing and
    /// reports `master_key_created: false`. The one exception is an existing master key that
    /// carries an expiry date, which this call removes, and reports in
    /// [`InitOutcome::master_key_expiry_removed`]. An expired master key leaves every key it
    /// signed without a trust path.
    ///
    /// A master key that lost its ultimate ownertrust is replaced by a new one, reported in
    /// [`InitOutcome::master_key_replaced`]. Its trust is not given back: after the loss of
    /// `trustdb.gpg`, nothing tells piko's key from an imported secret key with the same user ID,
    /// and ultimate ownertrust makes a key decide which packages verify.
    ///
    /// This call sets the mode only on a directory it created itself. An existing keyring keeps its
    /// current mode.
    ///
    /// An existing keyring must be one no other user could change, as [`Self::open`] requires.
    /// The test runs before this call writes a file or starts GnuPG.
    ///
    /// The master key is RSA-4096, certify-capable, and has no expiry. It carries no passphrase,
    /// because this keyring must be usable by an unattended `piko install`, exactly like pacman's
    /// own keyring. It exists only to locally sign ([`Self::lsign`]) other keys. piko never uses
    /// it to sign a document.
    ///
    /// # Errors
    ///
    /// [`Error::Gpgme`] if the directory cannot be created, or key generation fails.
    /// [`Error::KeyringUnusable`] if another user could change the keyring.
    pub fn init(home: impl AsRef<Path>) -> Result<(Self, InitOutcome)> {
        let home = home.as_ref().to_path_buf();
        if create_keyring_dir(&home)? {
            set_mode(&home, KEYRING_DIR_MODE, Operation::SetKeyringDirMode)?;
        }
        // Before anything is written, and before GnuPG reads a `gpg.conf` another user wrote.
        piko_sig::ensure_trusted_keyring(&home)?;
        // Before any GPGME context opens. An existing `pubring.gpg` is what makes GnuPG use the
        // legacy keyring format rather than create `pubring.kbx` beside it. `pacman-key` reads
        // only the former.
        write_layout(&home)?;

        let admin = Self { home };
        let mut context = admin.context()?;

        let mut outcome = InitOutcome {
            master_key_created: false,
            master_key_replaced: false,
            master_key_expiry_removed: false,
        };
        match admin.find_master_key(&mut context)? {
            Some(master) => {
                outcome.master_key_expiry_removed =
                    admin.clear_master_expiry(&mut context, &master)?;
            }
            None => {
                outcome.master_key_replaced = !admin.own_secret_keys(&mut context)?.is_empty();
                // GnuPG refuses a second key with the same user ID, unless `FORCE` is set.
                let replacing = if outcome.master_key_replaced {
                    gpgme::CreateKeyFlags::FORCE
                } else {
                    gpgme::CreateKeyFlags::empty()
                };
                // `NOEXPIRE` is required, not implied by the zero duration.
                // `gpgme_op_createkey` reads an expiry of zero as "GnuPG's default", three
                // years in GnuPG 2.4, and only the flag asks for none.
                context
                    .create_key_with_flags(
                        MASTER_KEY_USERID,
                        "rsa4096",
                        Duration::ZERO,
                        gpgme::CreateKeyFlags::CERT
                            | gpgme::CreateKeyFlags::NOPASSWD
                            | gpgme::CreateKeyFlags::NOEXPIRE
                            | replacing,
                    )
                    .map_err(|source| admin.agent_error(Operation::GenerateMasterKey, &source))?;
                outcome.master_key_created = true;
            }
        }

        // `pacman-key` runs `gpg --update-trustdb` for the same reason. `check_keyring` refuses
        // a keyring whose `trustdb.gpg` it cannot read, and a fresh home has none until
        // something writes trust.
        let trustdb = admin.home.join(TRUSTDB);
        if !piko_db::fs_util::exists_no_follow(&trustdb) {
            admin.update_trustdb()?;
        }
        // Over an existing keyring too: GnuPG creates this file at `0600` whenever it is absent, and
        // no other user can then verify a signature.
        if piko_db::fs_util::exists_no_follow(&trustdb) {
            set_mode(&trustdb, READABLE_MODE, Operation::SetTrustDbMode)?;
        }

        Ok((admin, outcome))
    }

    /// Removes `master`'s expiry date, if it has one. Returns whether it had one.
    ///
    /// The master key is the root of every trust path in the keyring. Past its expiry date, GnuPG
    /// stops using it as an ultimately trusted key. Every key it locally signed then falls to
    /// unknown validity, and `TrustedOnly` refuses every package.
    ///
    /// A key created with an expiry of zero and without `GPGME_CREATE_NOEXPIRE` carries GnuPG's
    /// default expiry. So an existing master key is checked here, not assumed to be permanent.
    /// `pacman-key --init` generates its own master key with `Expire-Date: 0`.
    ///
    /// # Errors
    ///
    /// [`Error::Gpgme`] if GnuPG refuses to change the expiry date.
    fn clear_master_expiry(
        &self,
        context: &mut gpgme::Context,
        master: &gpgme::Key,
    ) -> Result<bool> {
        if master.primary_key().is_none_or(|primary| primary.never_expires()) {
            return Ok(false);
        }
        // Zero means "never" to `gpgme_op_setexpire`. No subkey is named, so only the primary
        // key changes; `init` generates a master key with no subkeys.
        context
            .set_expire(master, Duration::ZERO, std::iter::empty::<&str>())
            .map_err(|source| self.agent_error(Operation::RemoveMasterKeyExpiry, &source))?;
        Ok(true)
    }

    /// Opens an already-initialized keyring for administration.
    ///
    /// The keyring must be one no other user could change: not the directory, not a directory
    /// on the way to it, and not anything directly in it, which must hold no symbolic link
    /// either. [`piko_sig::Keyring::open`] applies the same rule to a reader. Every operation
    /// here runs GnuPG, and GnuPG starts the program that the keyring's `gpg.conf` names as its
    /// agent. A keyring that fails the test is repaired with `chown`, `chmod` and `rm`, not with
    /// GnuPG.
    ///
    /// # Errors
    ///
    /// [`Error::KeyringUnusable`] if `home` is not a directory, if another user could change it
    /// or anything directly in it, if it holds a symbolic link, or if GPGME cannot reach it.
    pub fn open(home: impl AsRef<Path>) -> Result<Self> {
        let home = home.as_ref().to_path_buf();
        if !home.is_dir() {
            return Err(Error::KeyringUnusable { home, reason: "not a directory".to_owned() });
        }
        piko_sig::ensure_trusted_keyring(&home)?;
        let admin = Self { home };
        drop(admin.context()?);
        Ok(admin)
    }

    /// The keyring directory.
    #[must_use]
    pub fn home(&self) -> &Path {
        &self.home
    }

    pub(crate) fn context(&self) -> Result<gpgme::Context> {
        Ok(piko_sig::open_context(&self.home)?)
    }

    /// Finds piko's own master key: a secret key with its fixed identity and ultimate ownertrust.
    ///
    /// GnuPG gives ultimate ownertrust to the key it generates, and to no key it imports. So the
    /// level tells piko's key from a secret key that came in an imported file under the same user
    /// ID. A master key that lost it, with `trustdb.gpg`, makes no other key valid.
    pub(crate) fn find_master_key(
        &self,
        context: &mut gpgme::Context,
    ) -> Result<Option<gpgme::Key>> {
        Ok(self
            .own_secret_keys(context)?
            .into_iter()
            .find(|key| OwnerTrust::from_gpgme(key.owner_trust()) == OwnerTrust::Ultimate))
    }

    /// Every secret key with the identity of piko's master key, whatever its ownertrust.
    fn own_secret_keys(&self, context: &mut gpgme::Context) -> Result<Vec<gpgme::Key>> {
        let candidates = context
            .find_secret_keys(["piko@localhost"])
            .map_err(|source| Error::gpgme(&self.home, Operation::SearchMasterKey, source))?;
        // `find_secret_keys` matches substrings across every user ID field, not just email. So
        // require the exact identity. An unrelated key mentioning "piko@localhost" in a comment
        // can then never be mistaken for piko's own master key.
        let mut own = Vec::new();
        for candidate in candidates {
            let candidate = self.readable(candidate)?;
            if candidate.user_ids().any(|uid| uid.id().ok() == Some(MASTER_KEY_USERID)) {
                own.push(candidate);
            }
        }
        Ok(own)
    }

    /// As [`Self::find_master_key`], failing with [`Error::NoMasterKey`] instead of `None`.
    pub(crate) fn master_key(&self, context: &mut gpgme::Context) -> Result<gpgme::Key> {
        self.find_master_key(context)?.ok_or_else(|| Error::NoMasterKey { home: self.home.clone() })
    }

    /// Imports OpenPGP key material from `path` (armored or binary).
    ///
    /// # Errors
    ///
    /// [`Error::Gpgme`] if `path` cannot be read or does not hold key material GnuPG accepts.
    pub fn import(&self, path: &Path) -> Result<ImportSummary> {
        // The open refuses a FIFO or device node rather than blocking on it or reading it
        // without end.
        let file = piko_db::fs_util::open_following_symlinks(path)
            .map_err(|source| Error::gpgme(path, Operation::Read, source))?;
        self.import_file(file, path)
    }

    /// Imports OpenPGP key material from `file`, already opened from `path` and checked by the
    /// caller.
    ///
    /// # Errors
    ///
    /// [`Error::Gpgme`] if `file` cannot be read or does not hold key material GnuPG accepts.
    pub(crate) fn import_file(&self, file: std::fs::File, path: &Path) -> Result<ImportSummary> {
        let mut context = self.context()?;
        // Streamed, not loaded: `gpgme::Data::load` allocates the whole file up front, and the
        // file is as large as its writer chose.
        let describe = |message: String| Error::Gpgme {
            path: path.to_path_buf(),
            action: Operation::Read,
            message,
        };
        let data = gpgme::Data::from_seekable_reader(file)
            .map_err(|wrapped| describe(wrapped.error().to_string()))?;
        let result =
            context.import(data).map_err(|source| Error::gpgme(path, Operation::Import, source))?;
        Ok(ImportSummary::from_gpgme(&result))
    }

    /// Locally (non-exportably) certifies `fingerprint`'s primary user ID with piko's master key.
    ///
    /// A no-op if it is already certified. It then returns `false` rather than sign again. So a
    /// caller counting how many keys it *newly* signed, as [`Self::populate`] does, need not
    /// re-derive "already signed" itself.
    ///
    /// Certifying only the primary user ID, not every one a key carries, is
    /// [`gpgme_op_keysign`]'s own default with no user IDs named. That was measured to hold even
    /// when every user ID is passed explicitly, so it is not merely an unset parameter.
    ///
    /// It is also sufficient. A key's validity for verifying a signature is decided by the *best*
    /// certification path any of its user IDs has. It is not decided by all of them at once. That
    /// is why
    /// `piko key verify` reports full trust for packages from a key whose secondary user IDs were
    /// never separately signed.
    ///
    /// [`gpgme_op_keysign`]: https://www.gnupg.org/documentation/manuals/gpgme/Signing-Keys.html
    ///
    /// # Errors
    ///
    /// [`Error::NoMasterKey`] if [`Self::init`] was never run. [`Error::KeyNotFound`] if
    /// `fingerprint` is not in the keyring.
    pub fn lsign(&self, fingerprint: &str) -> Result<bool> {
        let mut context = self.context()?;
        // GPGME does not fetch a key's certifications by default. `UserId::signatures()` is
        // silently empty without this. The idempotency check below would then always say "not yet
        // signed", and pile up a duplicate local signature on every `populate`.
        context
            .set_key_list_mode(gpgme::KeyListMode::LOCAL | gpgme::KeyListMode::SIGS)
            .map_err(|source| Error::gpgme(&self.home, Operation::SetKeyListMode, source))?;
        let master = self.master_key(&mut context)?;
        let target = self.get_key(&mut context, fingerprint)?;

        // `UserId::signature` returns only a usable certification. It already drops a bad
        // one, a revocation, and one whose status is not `NO_ERROR` (`gpgme-0.11.0`
        // `keys.rs:622`). Its presence alone answers "already signed".
        let already_signed =
            target.user_ids().next().is_some_and(|uid| uid.signature(&master).is_some());
        if already_signed {
            return Ok(false);
        }

        context
            .add_signer(&master)
            .map_err(|source| self.agent_error(Operation::SelectSigner, &source))?;
        context
            .sign_key_with_flags(
                &target,
                std::iter::empty::<String>(),
                Duration::ZERO,
                gpgme::KeySigningFlags::LOCAL,
            )
            .map_err(|source| self.agent_error(Operation::LocallySign, &source))?;
        Ok(true)
    }

    /// Sets ownertrust on `fingerprint`.
    ///
    /// A no-op if the key already carries `level`. It then returns `false` rather than setting it
    /// again, as [`Self::lsign`] and [`Self::disable`] do.
    ///
    /// Each call that is not a no-op drives a whole `gpgme_op_interact` session. `populate` calls
    /// this once per `-trusted` line on every run. So an already-populated keyring runs none of
    /// those sessions: on a five-key fixture, a second `populate` takes 112 ms with this check
    /// and 295 ms without. The no-op is also what makes `PopulateSummary::trust_set` count keys
    /// the call changed, rather than lines it read.
    ///
    /// # Errors
    ///
    /// [`Error::KeyNotFound`] if `fingerprint` is not in the keyring. [`Error::Gpgme`] if `level`
    /// is [`OwnerTrust::Unknown`] or [`OwnerTrust::Undefined`]. Neither is settable through
    /// GnuPG's trust menu.
    pub fn set_owner_trust(&self, fingerprint: &str, level: OwnerTrust) -> Result<bool> {
        let digit = level.interactive_digit()?;
        let mut context = self.context()?;
        let target = self.get_key(&mut context, fingerprint)?;
        if OwnerTrust::from_gpgme(target.owner_trust()) == level {
            return Ok(false);
        }
        let script = ScriptedInteractor::set_owner_trust(digit, level == OwnerTrust::Ultimate);
        self.interact(&mut context, &target, script, Operation::SetOwnertrust)?;
        Ok(true)
    }

    /// Runs `script` through one `gpg --edit-key` session on `target`. `action` names the
    /// operation if it fails.
    fn interact(
        &self,
        context: &mut gpgme::Context,
        target: &gpgme::Key,
        script: ScriptedInteractor,
        action: Operation,
    ) -> Result<()> {
        let output = gpgme::Data::new()
            .map_err(|source| Error::gpgme(&self.home, Operation::AllocateBuffer, source))?;
        context
            .interact(target, script, output)
            .map_err(|source| Error::gpgme(&self.home, action, source))
    }

    /// Disables `fingerprint`: no signature it makes is accepted, and it makes no other key valid.
    /// The key stays in the keyring.
    ///
    /// GnuPG's `disable` gives only the first half. GnuPG still counts the certifications of a
    /// disabled key as long as the key has ownertrust, so a key that certifies others keeps them
    /// valid. This call therefore also lowers an ownertrust of [`OwnerTrust::Marginal`] or more to
    /// [`OwnerTrust::Never`]. It does that first: a call that stops between the two leaves less
    /// trust, not more.
    ///
    /// A no-op if the key is already disabled with no such ownertrust. It then returns `false`, for
    /// the same counting reason [`Self::lsign`] does.
    ///
    /// # Errors
    ///
    /// [`Error::KeyNotFound`] if `fingerprint` is not in the keyring.
    pub fn disable(&self, fingerprint: &str) -> Result<bool> {
        let mut context = self.context()?;
        let target = self.get_key(&mut context, fingerprint)?;
        let trusted =
            OwnerTrust::from_gpgme(target.owner_trust()).rank() > OwnerTrust::Never.rank();
        if trusted {
            let digit = OwnerTrust::Never.interactive_digit()?;
            let script = ScriptedInteractor::set_owner_trust(digit, false);
            self.interact(&mut context, &target, script, Operation::SetOwnertrust)?;
        }
        let enabled = !target.is_disabled();
        if enabled {
            let script = ScriptedInteractor::disable();
            self.interact(&mut context, &target, script, Operation::Disable)?;
        }
        Ok(trusted || enabled)
    }

    pub(crate) fn is_disabled(&self, fingerprint: &str) -> Result<bool> {
        let mut context = self.context()?;
        Ok(self.get_key(&mut context, fingerprint)?.is_disabled())
    }

    /// Deletes the public key `fingerprint`.
    ///
    /// `allow_secret` must be `true` to also delete a matching secret key. That covers piko's own
    /// master key, so it is never removed by accident.
    ///
    /// piko decides this refusal, rather than GnuPG. GPGME rejects the same case on its own,
    /// but reports only `GPG_ERR_CONFLICT`. That message names neither the key nor the next
    /// step. This method searches the secret keyring first, and returns
    /// [`Error::SecretKeyRefused`] instead.
    ///
    /// The cost of the mistake is why the refusal is explicit. piko's master key signs every
    /// local certification in the keyring. A deleted master key therefore leaves every key
    /// [`Self::lsign`] certified without a trust path.
    ///
    /// # Errors
    ///
    /// [`Error::KeyNotFound`] if `fingerprint` is not in the keyring.
    /// [`Error::SecretKeyRefused`] if the key has a secret key and `allow_secret` is `false`.
    pub fn delete(&self, fingerprint: &str, allow_secret: bool) -> Result<()> {
        let mut context = self.context()?;
        let target = self.get_key(&mut context, fingerprint)?;
        let mut flags = gpgme::DeleteKeyFlags::empty();
        if allow_secret {
            flags |= gpgme::DeleteKeyFlags::ALLOW_SECRET;
        } else if self.has_secret_key(&mut context, &target)? {
            return Err(Error::SecretKeyRefused {
                home: self.home.clone(),
                keyid: fingerprint.to_owned(),
            });
        }
        context
            .delete_key_with_flags(&target, flags)
            .map_err(|source| Error::gpgme(&self.home, Operation::Delete, source))
    }

    /// Every public key currently in the keyring.
    ///
    /// # Errors
    ///
    /// [`Error::Gpgme`] if GnuPG cannot be run.
    pub fn list_keys(&self) -> Result<Vec<KeyInfo>> {
        self.find_keys(&[])
    }

    /// Every public key that matches one of `patterns`.
    ///
    /// An empty `patterns` matches every key, so this is also what [`Self::list_keys`] calls.
    ///
    /// GnuPG does the matching, through `gpgme_op_keylist_ext`. A pattern is a fingerprint, a short
    /// or long key ID, an email address, or a user ID substring. `gpg --list-keys` accepts the same
    /// set, and treats hex case-insensitively. A filter over [`Self::list_keys`] does not match as
    /// GnuPG does.
    ///
    /// Unlike [`Self::describe_key`], an ambiguous pattern is not an error here. It lists every key
    /// it matches, as `gpg --list-keys` does.
    ///
    /// # Errors
    ///
    /// [`Error::Gpgme`] if GnuPG cannot be run.
    pub fn find_keys(&self, patterns: &[String]) -> Result<Vec<KeyInfo>> {
        let mut context = self.context()?;
        // The certifications tell a key the master key signed from one it did not.
        context
            .set_key_list_mode(gpgme::KeyListMode::LOCAL | gpgme::KeyListMode::SIGS)
            .map_err(|source| Error::gpgme(&self.home, Operation::SetKeyListMode, source))?;
        let keys = context
            .find_keys(patterns.iter().map(String::as_str))
            .map_err(|source| Error::gpgme(&self.home, Operation::ListKeys, source))?;
        let keys = keys.map(|key| self.readable(key)).collect::<Result<Vec<_>>>()?;
        // A listing of every key already holds the master keys. A listing by pattern can hold some
        // of them and not the others.
        let masters = if patterns.is_empty() {
            keys.iter().filter_map(master_key_id).collect()
        } else {
            self.master_key_ids()?
        };
        keys.iter().map(|key| self.describe_among(key, &masters)).collect()
    }

    /// The [`master_key_id`] of every key of the keyring that has one.
    ///
    /// The listing leaves out the certifications, which nothing here reads. With them, a listing by
    /// pattern over pacman's keyring takes 0.40 s instead of 0.24 s.
    fn master_key_ids(&self) -> Result<Vec<String>> {
        let mut context = self.context()?;
        let mut ids = Vec::new();
        for key in context
            .keys()
            .map_err(|source| Error::gpgme(&self.home, Operation::ListKeys, source))?
        {
            ids.extend(master_key_id(&self.readable(key)?));
        }
        Ok(ids)
    }

    /// Resolves one key by `keyid`, then describes it.
    ///
    /// `keyid` is a fingerprint, a short or long key ID, an email address, or any other pattern
    /// GnuPG accepts.
    ///
    /// Use this lookup to show a user which key an operation will change. It calls the same key
    /// resolver every mutating operation here calls. A caller that filters [`Self::list_keys`]
    /// instead runs a second resolver, and the two can name different keys.
    ///
    /// # Errors
    ///
    /// [`Error::KeyNotFound`] if `keyid` matches no key, and [`Error::KeyAmbiguous`] if it matches
    /// more than one.
    pub fn describe_key(&self, keyid: &str) -> Result<KeyInfo> {
        let mut context = self.context()?;
        context
            .set_key_list_mode(gpgme::KeyListMode::LOCAL | gpgme::KeyListMode::SIGS)
            .map_err(|source| Error::gpgme(&self.home, Operation::SetKeyListMode, source))?;
        let key = self.get_key(&mut context, keyid)?;
        let masters = self.master_key_ids()?;
        self.describe_among(&key, &masters)
    }

    /// Unwraps one entry of a GPGME key listing.
    ///
    /// A listing can yield an error in place of a key. Such an entry, dropped, silently truncates
    /// the answer: [`Self::find_master_key`] would report no master key, and [`Self::init`] would
    /// then generate a second one.
    ///
    /// # Errors
    ///
    /// [`Error::Gpgme`] carrying what GnuPG said.
    fn readable(&self, entry: std::result::Result<gpgme::Key, gpgme::Error>) -> Result<gpgme::Key> {
        entry.map_err(|source| Error::gpgme(&self.home, Operation::ReadKey, source))
    }

    /// Describes `key`, listed with its certifications. `masters` are the long key IDs of
    /// [`Self::master_key_ids`].
    fn describe_among(&self, key: &gpgme::Key, masters: &[String]) -> Result<KeyInfo> {
        let fingerprint = key
            .fingerprint()
            .map_err(|_| Error::gpgme(&self.home, Operation::ReadFingerprint, "not valid UTF-8"))?;
        let primary = key.primary_key();
        let validity = key
            .user_ids()
            .map(|uid| OwnerTrust::from_gpgme(uid.validity()))
            .max_by_key(|level| level.rank())
            .unwrap_or(OwnerTrust::Unknown);
        // A local signature is not exportable. `UserId::signatures` lists every certification,
        // so one the master key made with `lsign` is told apart by that flag and its signer.
        let locally_signed = key.user_ids().next().is_some_and(|uid| {
            uid.signatures().any(|signature| {
                !signature.is_exportable()
                    && !signature.is_revocation()
                    && !signature.is_invalid()
                    && !signature.is_expired()
                    && signature.signer_key_id().is_ok_and(|id| masters.iter().any(|m| m == id))
            })
        });
        Ok(KeyInfo {
            fingerprint: fingerprint.to_owned(),
            user_ids: key.user_ids().map(|uid| uid.to_string()).collect(),
            owner_trust: OwnerTrust::from_gpgme(key.owner_trust()),
            is_disabled: key.is_disabled(),
            is_revoked: key.is_revoked(),
            is_expired: key.is_expired(),
            validity,
            algorithm: primary
                .as_ref()
                .and_then(|primary| primary.algorithm_name().ok())
                .unwrap_or_default(),
            created: primary.as_ref().and_then(gpgme::Subkey::creation_time),
            expires: primary.as_ref().and_then(gpgme::Subkey::expiration_time),
            locally_signed,
        })
    }

    /// Forces GnuPG to recompute key validity from the current trust database (`gpg
    /// --check-trustdb`'s effect).
    ///
    /// GPGME exposes no dedicated operation for this. GnuPG's own trust model already recomputes
    /// validity whenever keys are queried. So a full listing achieves the same thing natively,
    /// without shelling out to `gpg --check-trustdb`.
    ///
    /// # Errors
    ///
    /// [`Error::Gpgme`] if GnuPG cannot be run.
    pub fn update_trustdb(&self) -> Result<()> {
        let mut context = self.context()?;
        let keys = context
            .keys()
            .map_err(|source| Error::gpgme(&self.home, Operation::ListKeys, source))?;
        // Walked, not collected. [`Self::list_keys`] would allocate a `KeyInfo` per key, with a
        // `String` per user ID, and drop all of it. GnuPG recomputes validity as it produces
        // each key. The walk alone is therefore the whole effect.
        for key in keys {
            drop(self.readable(key)?);
        }
        Ok(())
    }

    /// Looks up `keyid`, a fingerprint or any other key identifier GnuPG accepts.
    ///
    /// Only GPGME's `EOF` means that no key matches. Any other failure is GnuPG's own, and
    /// [`Self::populate`] depends on the difference: it skips a missing key, and stops on a failure.
    ///
    /// # Errors
    ///
    /// [`Error::KeyNotFound`] if no key matches, [`Error::KeyAmbiguous`] if more than one does, and
    /// [`Error::Gpgme`] if GnuPG could not answer.
    fn get_key(&self, context: &mut gpgme::Context, keyid: &str) -> Result<gpgme::Key> {
        context.get_key(keyid).map_err(|source| {
            let home = self.home.clone();
            let keyid = keyid.to_owned();
            if source.code() == gpgme::Error::EOF.code() {
                Error::KeyNotFound { home, keyid }
            } else if source.code() == gpgme::Error::AMBIGUOUS_NAME.code() {
                Error::KeyAmbiguous { home, keyid }
            } else {
                Error::gpgme(home, Operation::LookUpKey, source)
            }
        })
    }

    fn has_secret_key(&self, context: &mut gpgme::Context, key: &gpgme::Key) -> Result<bool> {
        let fingerprint = key
            .fingerprint()
            .map_err(|_| Error::gpgme(&self.home, Operation::ReadFingerprint, "not valid UTF-8"))?;
        match context.get_secret_key(fingerprint) {
            Ok(_) => Ok(true),
            Err(source) if source.code() == gpgme::Error::EOF.code() => Ok(false),
            Err(source) => Err(Error::gpgme(&self.home, Operation::LookUpKey, source)),
        }
    }
}

/// The long key ID of `key` when it has ultimate ownertrust: its local signature then makes another
/// key valid.
fn master_key_id(key: &gpgme::Key) -> Option<String> {
    let ultimate = OwnerTrust::from_gpgme(key.owner_trust()) == OwnerTrust::Ultimate;
    ultimate.then(|| key.id().ok().map(str::to_owned)).flatten()
}

/// The trust database `pacman-key`'s `check_keyring` insists on reading.
const TRUSTDB: &str = "trustdb.gpg";

/// The mode `pacman-key --init` gives the keyring directory (`pacman-key.sh.in:225`).
const KEYRING_DIR_MODE: u32 = 0o755;

/// The mode `pacman-key --init` gives `pubring.gpg` and `trustdb.gpg`
/// (`pacman-key.sh.in:231`).
const READABLE_MODE: u32 = 0o644;

/// The empty files `pacman-key --init` lays down, with the mode it gives each
/// (`pacman-key.sh.in:228-232`).
///
/// `pubring.gpg` carries the layout decision. GnuPG 2.1 and later create `pubring.kbx` instead,
/// unless a `pubring.gpg` is already there. `pacman-key` tests `-r pubring.gpg` and refuses the
/// keyring outright when it is absent. So a keyring without one is a keyring `pacman-key` cannot
/// read at all.
///
/// `secring.gpg` is a GnuPG 1.x artifact that 2.1 and later ignore; private keys live in
/// `private-keys-v1.d`. `pacman-key` still creates it, and an empty file mode `0600` costs
/// nothing.
const LAYOUT_FILES: &[(&str, u32)] = &[("pubring.gpg", READABLE_MODE), ("secring.gpg", 0o600)];

/// The `gpg.conf` options `pacman-key --init` adds (`pacman-key.sh.in:238-246`).
///
/// `no-self-sigs-only` is left out. `pacman-key` adds it only for GnuPG 2.2.17 and later. And an
/// option GnuPG does not recognize makes *every* later invocation fail rather than warn.
/// The gate costs a version parse for a keyserver option piko never reaches: `piko key` has no
/// `--recv-keys` or `--refresh-keys`.
const GPG_CONF_OPTIONS: &[&str] = &[
    "no-greeting",
    "no-permission-warning",
    "keyserver-options timeout=10",
    "keyserver-options import-clean",
];

/// The `gpg-agent.conf` option `pacman-key --init` adds (`pacman-key.sh.in:252`).
const GPG_AGENT_CONF_OPTIONS: &[&str] = &["disable-scdaemon"];

/// Lays down the files `pacman-key --init` creates beside the keys, if they are absent.
///
/// A file another tool wrote is left exactly as it is, mode included, for the reason
/// [`create_keyring_dir`] gives about the directory itself. Only what this call creates gets
/// a mode from piko. `trustdb.gpg` is not one of these files: [`KeyringAdmin::init`] sets its mode.
fn write_layout(home: &Path) -> Result<()> {
    for (name, mode) in LAYOUT_FILES {
        let path = home.join(name);
        // `create_new` is `O_EXCL`, which never follows a symlink. The mode is then set on the
        // descriptor just created, not on the path, which could be swapped in between.
        match no_follow(File::options().write(true).create_new(true)).open(&path) {
            Ok(file) => fchmod(&file, &path, *mode, Operation::SetKeyringFileMode)?,
            Err(source) if source.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(source) => {
                return Err(Error::gpgme(path, Operation::CreateKeyringFile, source));
            }
        }
    }

    ensure_conf_options(&home.join("gpg.conf"), GPG_CONF_OPTIONS)?;
    ensure_conf_options(&home.join("gpg-agent.conf"), GPG_AGENT_CONF_OPTIONS)
}

/// The largest `gpg.conf` or `gpg-agent.conf` [`ensure_conf_options`] reads.
///
/// Both files hold a handful of short option lines. A file past this size is not one GnuPG
/// wrote or a user edited, and reading it whole is how an unbounded read starts.
const MAX_CONF_BYTES: u64 = 1024 * 1024;

/// Appends every option of `options` that `path` does not already carry.
///
/// This is `add_gpg_conf_option` (`pacman-key.sh.in:173`). It matches an option already present
/// in any of three shapes: bare, commented out, or followed by a value. So a user who wrote
/// `# no-greeting` or changed a timeout keeps their line, and a repeated `init` appends nothing.
///
/// A file whose last line has no newline gets one before the first option, so that line and
/// the option stay two lines. `add_gpg_conf_option` joins them.
///
/// The file is read and appended through one descriptor, opened `O_NOFOLLOW | O_NONBLOCK` and
/// `fstat`-checked, the properties `piko_db::fs_util` enforces for a read. That module opens
/// read-only, and a second open for the append could land on a different file. A symlink is
/// refused rather than followed, unlike `pacman-key`: `init` runs as root, and a link planted
/// in a keyring directory another user can write to would otherwise create or extend any file
/// on the system.
fn ensure_conf_options(path: &Path, options: &[&str]) -> Result<()> {
    let describe =
        |action: Operation| move |source: std::io::Error| Error::gpgme(path, action, source);

    let (mut file, created) = match no_follow(File::options().read(true).append(true)).open(path) {
        Ok(file) => (file, false),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => {
            let file = no_follow(File::options().read(true).append(true).create_new(true))
                .open(path)
                .map_err(describe(Operation::CreateConfFile))?;
            (file, true)
        }
        Err(source) => return Err(describe(Operation::OpenConfFile)(source)),
    };
    ensure_regular(&file, path)?;

    let mut current = String::new();
    (&file)
        .take(MAX_CONF_BYTES.saturating_add(1))
        .read_to_string(&mut current)
        .map_err(describe(Operation::ReadConfFile))?;
    if current.len() as u64 > MAX_CONF_BYTES {
        return Err(Error::gpgme(
            path,
            Operation::ReadConfFile,
            format!("it is larger than {MAX_CONF_BYTES} bytes"),
        ));
    }

    let mut appended = String::new();
    for option in options {
        if current.lines().chain(appended.lines()).any(|line| carries_option(line, option)) {
            continue;
        }
        appended.push_str(option);
        appended.push('\n');
    }
    // A last line with no newline would take the first option as its own tail:
    // `trust-model pgp` becomes `trust-model pgpno-greeting`, which GnuPG refuses at every
    // later call. The newline goes in the same write as the options.
    if !appended.is_empty() && !current.is_empty() && !current.ends_with('\n') {
        appended.insert(0, '\n');
    }

    file.write_all(appended.as_bytes()).map_err(describe(Operation::WriteConfFile))?;
    if created {
        fchmod(&file, path, READABLE_MODE, Operation::SetConfFileMode)?;
    }
    Ok(())
}

/// Whether `line` already carries `option`, in any of the shapes `add_gpg_conf_option`
/// accepts.
///
/// Its regular expression is `^[[:space:]#]*<option>([[:space:]].*)*$`. That is any run of spaces
/// and `#` first, then the option, then either nothing or a space and anything.
fn carries_option(line: &str, option: &str) -> bool {
    let bare = line.trim_start_matches([' ', '\t', '#']);
    match bare.strip_prefix(option) {
        Some("") => true,
        Some(rest) => rest.starts_with([' ', '\t']),
        None => false,
    }
}

/// Adds `O_NOFOLLOW | O_NONBLOCK` to `options`: a final symlink is refused, and a FIFO does not
/// block the open.
fn no_follow(options: &mut std::fs::OpenOptions) -> &mut std::fs::OpenOptions {
    options.custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits().cast_signed())
}

fn ensure_regular(file: &File, path: &Path) -> Result<()> {
    let is_file = file.metadata().is_ok_and(|metadata| metadata.is_file());
    if is_file {
        return Ok(());
    }
    Err(Error::gpgme(path, Operation::UseKeyringFile, "it is not a regular file"))
}

/// Sets `path`'s mode through a descriptor, never through the path.
///
/// `chmod(2)` follows a final symlink. `init` runs as root, so a `trustdb.gpg -> /etc/shadow`
/// link in a keyring directory another user can write to would make that file world-readable.
/// The path is opened `O_NOFOLLOW`, and the mode goes to the descriptor with `fchmod(2)`.
/// Only a regular file or a directory is changed.
fn set_mode(path: &Path, mode: u32, action: Operation) -> Result<()> {
    let file = no_follow(File::options().read(true))
        .open(path)
        .map_err(|source| Error::gpgme(path, action, source))?;
    let usable = file.metadata().is_ok_and(|metadata| metadata.is_file() || metadata.is_dir());
    if !usable {
        return Err(Error::gpgme(path, action, "it is neither a regular file nor a directory"));
    }
    fchmod(&file, path, mode, action)
}

fn fchmod(file: &File, path: &Path, mode: u32, action: Operation) -> Result<()> {
    file.set_permissions(std::fs::Permissions::from_mode(mode))
        .map_err(|source| Error::gpgme(path, action, source))
}

/// Creates `home`. Returns `true` if this call created it, and `false` if it already existed.
///
/// [`KeyringAdmin::init`] reads that answer before it sets [`KEYRING_DIR_MODE`]. Only a directory
/// piko created itself gets a mode from piko. An existing keyring keeps its own.
///
/// The mode is `pacman-key --init`'s `0755` (`pacman-key.sh.in:225`), not something stricter. The
/// default `home` is `/etc/pacman.d/gnupg`, a directory piko shares with pacman rather than owns.
/// pacman keeps `pubring.gpg` and `trustdb.gpg` world-readable on purpose, so `--list-keys` and
/// `--verify` work for an unprivileged user. `check_keyring` (`pacman-key.sh.in:262`) refuses the
/// keyring when either stops being readable. A private keyring is not a stricter version of this
/// one. It is one the rest of the system cannot use. Secret key material stays private either
/// way, because GnuPG keeps it in `private-keys-v1.d`, which it creates `0700` itself.
///
/// An existing symlink to a directory counts as existing. pacman-key tests for existence, not for
/// a directory. Its own comment gives the reason: "someone may want to use a symlink here".
fn create_keyring_dir(home: &Path) -> Result<bool> {
    let describe = |source: std::io::Error| Error::gpgme(home, Operation::CreateKeyringDir, source);
    match std::fs::create_dir(home) {
        Ok(()) => Ok(true),
        Err(source) if source.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        // A missing parent, not a missing leaf. `create_dir_all` creates the whole chain.
        // The leaf is still new, so it still gets piko's mode.
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(home).map_err(describe)?;
            Ok(true)
        }
        Err(source) => Err(describe(source)),
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;
    use crate::throwaway::{ThrowawayAdmin, private_dir};

    /// `pacman-key`'s `check_keyring` (`pacman-key.sh.in:262`) refuses a keyring whose
    /// `pubring.gpg` or `trustdb.gpg` it cannot read. Without both, `archlinux-keyring`'s
    /// `.INSTALL` scriptlet takes its `pacman-key -l` guard as a no and populates nothing. A new
    /// root then ends up with an empty keyring, and cannot verify any later package.
    #[test]
    fn init_lays_down_the_layout_pacman_key_insists_on() {
        let Some(admin) = ThrowawayAdmin::new() else { return };
        let home = admin.home().to_path_buf();
        for name in ["pubring.gpg", "secring.gpg", "gpg.conf", "gpg-agent.conf"] {
            std::fs::remove_file(home.join(name)).ok();
        }

        KeyringAdmin::init(&home).unwrap();

        let mode =
            |name: &str| std::fs::metadata(home.join(name)).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode("pubring.gpg"), READABLE_MODE);
        assert_eq!(mode("secring.gpg"), 0o600);
        assert_eq!(mode(TRUSTDB), READABLE_MODE);
        assert_eq!(mode("gpg.conf"), READABLE_MODE);
        assert_eq!(mode("gpg-agent.conf"), READABLE_MODE);
    }

    /// The directory is shared with pacman, which needs it readable. A keyring only piko can
    /// open is one `pacman-key` refuses.
    ///
    /// `init` sets the mode before it opens GnuPG, so the mode is checked whether or not the
    /// key generation that follows succeeds here. Only a directory `init` creates gets the
    /// mode, so this is the one test here that pays for a real RSA-4096 key.
    #[test]
    fn a_keyring_piko_creates_is_readable_by_everyone() {
        let parent = tempfile::tempdir().unwrap();
        let home = parent.path().join("gnupg");

        drop(KeyringAdmin::init(&home));

        let mode = std::fs::metadata(&home).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, KEYRING_DIR_MODE);
    }

    /// A second `init` must append nothing, and must leave a line the user edited alone.
    #[test]
    fn conf_options_are_added_once_and_never_over_an_existing_line() {
        let dir = tempfile::tempdir().unwrap();
        let conf = dir.path().join("gpg.conf");
        std::fs::write(&conf, "# no-greeting\nkeyserver-options timeout=99\n").unwrap();

        ensure_conf_options(&conf, GPG_CONF_OPTIONS).unwrap();
        let after_first = std::fs::read_to_string(&conf).unwrap();
        ensure_conf_options(&conf, GPG_CONF_OPTIONS).unwrap();

        assert_eq!(std::fs::read_to_string(&conf).unwrap(), after_first);
        // Commented out counts as present, exactly as `add_gpg_conf_option` reads it.
        assert_eq!(after_first.lines().filter(|l| l.contains("no-greeting")).count(), 1);
        // `add_gpg_conf_option` matches the whole option *and its value*, so a different
        // value is a different option and both lines end up present. GnuPG takes the last
        // one. This is `pacman-key`'s own behavior, reproduced rather than improved on.
        assert!(after_first.contains("keyserver-options timeout=99"), "{after_first}");
        assert!(after_first.contains("keyserver-options timeout=10"), "{after_first}");
        assert!(after_first.contains("no-permission-warning"), "{after_first}");
    }

    /// The hint fires only on `NO_AGENT`, and only when the keyring's own path is what prevents a
    /// socket. Both halves matter. A long keyring path is fine wherever the runtime socket
    /// directory exists. A hint that fired on length alone would blame a working keyring.
    #[test]
    fn a_missing_agent_names_the_socket_limit_only_when_the_path_is_the_cause() {
        let long = PathBuf::from("/").join("x".repeat(MAX_AGENT_SOCKET_LEN));
        let admin = KeyringAdmin { home: long.clone() };
        assert!(
            long.join(AGENT_SOCKET).as_os_str().as_encoded_bytes().len() > MAX_AGENT_SOCKET_LEN,
            "the fixture must exceed the limit"
        );

        let named = admin.agent_error(Operation::GenerateMasterKey, &gpgme::Error::NO_AGENT);
        let other = admin.agent_error(Operation::GenerateMasterKey, &gpgme::Error::GENERAL);

        assert!(named.to_string().contains("would be"), "{named}");
        assert!(named.to_string().contains("S.gpg-agent"), "{named}");
        assert!(!other.to_string().contains("would be"), "{other}");
    }

    #[test]
    fn a_missing_agent_under_a_short_path_adds_no_hint() {
        let admin = KeyringAdmin { home: PathBuf::from("/tmp/k") };

        let error = admin.agent_error(Operation::LocallySign, &gpgme::Error::NO_AGENT);

        assert!(!error.to_string().contains("would be"), "{error}");
    }

    /// A second, unrelated keyring holding one ed25519 key, with no secret material in
    /// the [`ThrowawayAdmin`]'s keyring. It is a "foreign" key to import, sign, and trust. It
    /// stands in for a vendor's packager key the way `archlinux.gpg`'s keys stand in for real
    /// ones.
    fn foreign_public_key() -> Option<(tempfile::TempPath, String)> {
        let home = private_dir()?;
        let mut context = piko_sig::open_context(home.path()).ok()?;
        let generated = context
            .create_key_with_flags(
                "foreign test key <foreign@example.invalid>",
                "ed25519",
                Duration::ZERO,
                gpgme::CreateKeyFlags::SIGN | gpgme::CreateKeyFlags::NOPASSWD,
            )
            .ok()?;
        let fingerprint = generated.fingerprint().ok()?.to_owned();
        let key = context.get_key(&fingerprint).ok()?;
        let mut exported = gpgme::Data::new().ok()?;
        context.export_keys([&key], gpgme::ExportMode::empty(), &mut exported).ok()?;
        // Outside the keyring, which is removed here: its agent exits with it.
        let path = tempfile::NamedTempFile::new().ok()?.into_temp_path();
        std::fs::write(&path, exported.try_into_bytes()?).ok()?;
        Some((path, fingerprint))
    }

    /// As [`foreign_public_key`], but with a second user ID.
    ///
    /// Guards a narrow case. An `already_signed` check that requires *every* user ID to carry a
    /// certification can never be satisfied. Certifying only ever covers the primary one. That is
    /// measured; see [`KeyringAdmin::lsign`]'s doc comment. Every `populate` then re-signs the
    /// same key.
    ///
    /// This test pins the intended behavior, but does not on its own prove it. False
    /// idempotency shows up only across separate processes, each with a fresh `gpg-agent`
    /// interaction — not within one already-warmed-up test process. Run `piko key lsign-key`
    /// twice from a shell to see that half.
    fn foreign_public_key_with_two_uids() -> Option<(tempfile::TempPath, String)> {
        let home = private_dir()?;
        let mut context = piko_sig::open_context(home.path()).ok()?;
        let generated = context
            .create_key_with_flags(
                "foreign multi-uid key <foreign@example.invalid>",
                "ed25519",
                Duration::ZERO,
                gpgme::CreateKeyFlags::SIGN | gpgme::CreateKeyFlags::NOPASSWD,
            )
            .ok()?;
        let fingerprint = generated.fingerprint().ok()?.to_owned();
        let key = context.get_key(&fingerprint).ok()?;
        context.add_uid(&key, "foreign multi-uid key (second) <foreign2@example.invalid>").ok()?;
        let key = context.get_key(&fingerprint).ok()?;
        assert_eq!(key.user_ids().count(), 2, "fixture must actually carry two user IDs");
        let mut exported = gpgme::Data::new().ok()?;
        context.export_keys([&key], gpgme::ExportMode::empty(), &mut exported).ok()?;
        // Outside the keyring, which is removed here: its agent exits with it.
        let path = tempfile::NamedTempFile::new().ok()?.into_temp_path();
        std::fs::write(&path, exported.try_into_bytes()?).ok()?;
        Some((path, fingerprint))
    }

    #[test]
    fn lsign_converges_on_a_key_with_more_than_one_user_id() {
        let Some(admin) = ThrowawayAdmin::new() else { return };
        let Some((foreign_path, fingerprint)) = foreign_public_key_with_two_uids() else { return };
        admin.import(&foreign_path).unwrap();

        assert!(admin.lsign(&fingerprint).unwrap(), "the first lsign should be new");
        assert!(!admin.lsign(&fingerprint).unwrap(), "the second lsign should be a no-op");
        assert!(!admin.lsign(&fingerprint).unwrap(), "a third call must stay a no-op too");
    }

    #[test]
    fn a_key_can_be_imported_signed_trusted_disabled_and_deleted() {
        let Some(admin) = ThrowawayAdmin::new() else { return };
        let Some((foreign_path, fingerprint)) = foreign_public_key() else { return };

        let imported = admin.import(&foreign_path).unwrap();
        assert_eq!(imported.imported, 1);

        // Not yet trusted: no lsign, no ownertrust.
        let before = admin.list_keys().unwrap();
        let foreign = before.iter().find(|key| key.fingerprint == fingerprint).unwrap();
        assert_eq!(foreign.owner_trust, OwnerTrust::Unknown);

        assert!(admin.lsign(&fingerprint).unwrap(), "the first lsign should be new");
        assert!(!admin.lsign(&fingerprint).unwrap(), "the second lsign should be a no-op");

        admin.set_owner_trust(&fingerprint, OwnerTrust::Full).unwrap();
        let trusted = admin.list_keys().unwrap();
        let foreign = trusted.iter().find(|key| key.fingerprint == fingerprint).unwrap();
        assert_eq!(foreign.owner_trust, OwnerTrust::Full);
        assert!(!foreign.is_disabled);

        assert!(admin.disable(&fingerprint).unwrap(), "the first disable should be new");
        let disabled = admin.list_keys().unwrap();
        assert!(disabled.iter().find(|key| key.fingerprint == fingerprint).unwrap().is_disabled);
        assert!(!admin.disable(&fingerprint).unwrap(), "the second disable should be a no-op");

        admin.delete(&fingerprint, false).unwrap();
        let after = admin.list_keys().unwrap();
        assert!(after.iter().all(|key| key.fingerprint != fingerprint));
    }

    /// A vendor's master key and a packager key it certifies, exported to one file: the file, then
    /// the fingerprint of each.
    fn vendor_keys() -> Option<(tempfile::TempPath, String, String)> {
        let home = private_dir()?;
        let mut context = piko_sig::open_context(home.path()).ok()?;
        let mut keys = Vec::new();
        for (user_id, usage) in [
            ("vendor master <master@example.invalid>", gpgme::CreateKeyFlags::CERT),
            ("packager <packager@example.invalid>", gpgme::CreateKeyFlags::SIGN),
        ] {
            let flags = usage | gpgme::CreateKeyFlags::NOPASSWD;
            let generated =
                context.create_key_with_flags(user_id, "ed25519", Duration::ZERO, flags).ok()?;
            let fingerprint = generated.fingerprint().ok()?.to_owned();
            keys.push((context.get_key(&fingerprint).ok()?, fingerprint));
        }
        let [(master, master_fingerprint), (packager, packager_fingerprint)] =
            <[_; 2]>::try_from(keys).ok()?;
        context.add_signer(&master).ok()?;
        context
            .sign_key_with_flags(
                &packager,
                std::iter::empty::<String>(),
                Duration::ZERO,
                gpgme::KeySigningFlags::empty(),
            )
            .ok()?;
        let mut exported = gpgme::Data::new().ok()?;
        context
            .export_keys([&master, &packager], gpgme::ExportMode::empty(), &mut exported)
            .ok()?;
        let path = tempfile::NamedTempFile::new().ok()?.into_temp_path();
        std::fs::write(&path, exported.try_into_bytes()?).ok()?;
        Some((path, master_fingerprint, packager_fingerprint))
    }

    /// GnuPG counts the certifications of a disabled key as long as it has ownertrust. A vendor
    /// master key that `-revoked` names would then still make packager keys valid.
    #[test]
    fn a_disabled_key_makes_no_other_key_valid() {
        let Some(admin) = ThrowawayAdmin::new() else { return };
        let Some((path, master, packager)) = vendor_keys() else { return };
        admin.import(&path).unwrap();
        admin.lsign(&master).unwrap();
        admin.set_owner_trust(&master, OwnerTrust::Full).unwrap();
        let validity = |fingerprint: &str| admin.describe_key(fingerprint).unwrap().validity;
        assert_eq!(validity(&packager), OwnerTrust::Full, "the master key certifies the packager");

        assert!(admin.disable(&master).unwrap());
        assert_eq!(admin.describe_key(&master).unwrap().owner_trust, OwnerTrust::Never);
        assert_eq!(validity(&packager), OwnerTrust::Unknown);
        assert!(!admin.disable(&master).unwrap(), "the second call changes nothing");

        // A key that is disabled and still has ownertrust, as `pacman-key --populate` leaves it.
        admin.set_owner_trust(&master, OwnerTrust::Full).unwrap();
        assert_eq!(validity(&packager), OwnerTrust::Full);
        assert!(admin.disable(&master).unwrap(), "the ownertrust still has to go");
        assert_eq!(validity(&packager), OwnerTrust::Unknown);
    }

    /// Ultimate is the one level GnuPG asks an extra confirmation for. No other test drives
    /// that prompt, so this is what checks `edit_ownertrust.set_ultimate.okay`'s own name.
    #[test]
    fn ultimate_answers_gnupgs_extra_confirmation() {
        let Some(admin) = ThrowawayAdmin::new() else { return };
        let Some((foreign_path, fingerprint)) = foreign_public_key() else { return };
        admin.import(&foreign_path).unwrap();

        assert!(admin.set_owner_trust(&fingerprint, OwnerTrust::Ultimate).unwrap());

        let keys = admin.list_keys().unwrap();
        let foreign = keys.iter().find(|key| key.fingerprint == fingerprint).unwrap();
        assert_eq!(foreign.owner_trust, OwnerTrust::Ultimate);
    }

    /// `set_owner_trust` joins `lsign` and `disable` in reporting whether it changed anything.
    /// A second call must drive no `gpgme_op_interact` session at all.
    #[test]
    fn set_owner_trust_is_idempotent() {
        let Some(admin) = ThrowawayAdmin::new() else { return };
        let Some((foreign_path, fingerprint)) = foreign_public_key() else { return };
        admin.import(&foreign_path).unwrap();

        assert!(
            admin.set_owner_trust(&fingerprint, OwnerTrust::Full).unwrap(),
            "first is a change"
        );
        assert!(
            !admin.set_owner_trust(&fingerprint, OwnerTrust::Full).unwrap(),
            "the second call must find the level already set"
        );
        // A different level is still a change.
        assert!(admin.set_owner_trust(&fingerprint, OwnerTrust::Marginal).unwrap());
    }

    #[test]
    fn lsign_and_set_owner_trust_refuse_a_key_that_is_not_in_the_keyring() {
        let Some(admin) = ThrowawayAdmin::new() else { return };
        let absent = "0".repeat(40);
        let err = admin.lsign(&absent).unwrap_err();
        assert!(matches!(err, Error::KeyNotFound { .. }), "{err:?}");
        let err = admin.set_owner_trust(&absent, OwnerTrust::Full).unwrap_err();
        assert!(matches!(err, Error::KeyNotFound { .. }), "{err:?}");
    }

    /// A `gpg.conf` GnuPG refuses makes every lookup fail. The answer is that failure: "the key is
    /// not in the keyring" sends the user to import a key that is there, and `populate` would
    /// record the key as a skipped line.
    #[test]
    fn a_gnupg_failure_is_never_reported_as_a_missing_key() {
        let Some(admin) = ThrowawayAdmin::new() else { return };
        let Some((foreign_path, fingerprint)) = foreign_public_key() else { return };
        admin.import(&foreign_path).unwrap();
        let conf = admin.home().join("gpg.conf");
        std::fs::write(&conf, "not-an-option-gnupg-knows\n").unwrap();

        for error in [
            admin.describe_key(&fingerprint).unwrap_err(),
            admin.disable(&fingerprint).unwrap_err(),
            admin.set_owner_trust(&fingerprint, OwnerTrust::Full).unwrap_err(),
            admin.delete(&fingerprint, false).unwrap_err(),
        ] {
            assert!(
                matches!(error, Error::Gpgme { action: Operation::LookUpKey, .. }),
                "{error:?}"
            );
        }
    }

    /// An identifier that names two keys names neither. The error says so, and does not claim that
    /// the keyring holds no such key.
    #[test]
    fn an_identifier_two_keys_match_is_ambiguous() {
        let Some(admin) = ThrowawayAdmin::new() else { return };
        for _ in 0..2 {
            let Some((foreign_path, _)) = foreign_public_key() else { return };
            admin.import(&foreign_path).unwrap();
        }

        let error = admin.describe_key("foreign@example.invalid").unwrap_err();
        assert!(matches!(error, Error::KeyAmbiguous { .. }), "{error:?}");
    }

    #[test]
    fn set_owner_trust_refuses_unknown_and_undefined() {
        assert!(OwnerTrust::Unknown.interactive_digit().is_err());
        assert!(OwnerTrust::Undefined.interactive_digit().is_err());
        assert_eq!(OwnerTrust::Never.interactive_digit().unwrap(), "2");
        assert_eq!(OwnerTrust::Marginal.interactive_digit().unwrap(), "3");
        assert_eq!(OwnerTrust::Full.interactive_digit().unwrap(), "4");
        assert_eq!(OwnerTrust::Ultimate.interactive_digit().unwrap(), "5");
    }

    #[test]
    fn file_code_round_trips_every_level() {
        for (code, level) in [
            (1, OwnerTrust::Unknown),
            (2, OwnerTrust::Undefined),
            (3, OwnerTrust::Never),
            (4, OwnerTrust::Marginal),
            (5, OwnerTrust::Full),
            (6, OwnerTrust::Ultimate),
        ] {
            assert_eq!(OwnerTrust::from_file_code(code), Some(level));
        }
        assert_eq!(OwnerTrust::from_file_code(0), None);
        assert_eq!(OwnerTrust::from_file_code(7), None);
    }

    /// `update_trustdb` returns nothing, so all there is to check is that the walk succeeds.
    #[test]
    fn update_trustdb_walks_the_keyring() {
        let Some(admin) = ThrowawayAdmin::new() else { return };
        let Some((foreign_path, _)) = foreign_public_key() else { return };
        admin.import(&foreign_path).unwrap();

        admin.update_trustdb().unwrap();
        assert_eq!(admin.list_keys().unwrap().len(), 2, "the walk must not change the keyring");
    }

    #[test]
    fn open_refuses_a_missing_directory() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("absent");
        let err = KeyringAdmin::open(&missing).unwrap_err();
        assert!(matches!(err, Error::KeyringUnusable { .. }), "{err:?}");
    }

    #[test]
    fn init_is_idempotent() {
        let Some(admin) = ThrowawayAdmin::new() else { return };
        // `init` against an already-initialized keyring must find it, rather than generate a
        // second master key. `fast_admin`'s own ed25519 key stands in for a real one here.
        let (_, outcome) = KeyringAdmin::init(admin.home()).unwrap();
        assert!(!outcome.master_key_created, "{outcome:?}");
    }

    /// Without `trustdb.gpg`, the master key is still there and makes no key valid. It must not read
    /// as a master key: `lsign` would call a key "already signed" that no signature verifies from.
    #[test]
    fn a_master_key_that_lost_its_trust_is_not_the_master_key() {
        let Some(admin) = ThrowawayAdmin::new() else { return };
        let Some((foreign_path, fingerprint)) = foreign_public_key() else { return };
        admin.import(&foreign_path).unwrap();
        assert!(admin.lsign(&fingerprint).unwrap());

        std::fs::remove_file(admin.home().join(TRUSTDB)).unwrap();

        let error = admin.lsign(&fingerprint).unwrap_err();
        assert!(matches!(error, Error::NoMasterKey { .. }), "{error:?}");
    }

    /// The identity alone proves nothing: whoever wrote an imported file chose the user IDs in it.
    /// Only the key GnuPG generated here has ultimate ownertrust.
    #[test]
    fn an_imported_secret_key_with_piko_s_identity_is_not_the_master_key() {
        let Some(planted) = ThrowawayAdmin::new() else { return };
        let mut context = planted.context().unwrap();
        let key = planted.master_key(&mut context).unwrap();
        let mut exported = gpgme::Data::new().unwrap();
        context.export_keys([&key], gpgme::ExportMode::SECRET, &mut exported).unwrap();
        let file = tempfile::NamedTempFile::new().unwrap().into_temp_path();
        std::fs::write(&file, exported.try_into_bytes().unwrap()).unwrap();

        let Some(home) = private_dir() else { return };
        let admin = KeyringAdmin::open(home.path()).unwrap();
        admin.import(&file).unwrap();
        let mut context = admin.context().unwrap();
        assert_eq!(admin.own_secret_keys(&mut context).unwrap().len(), 1, "the key is imported");

        assert!(admin.find_master_key(&mut context).unwrap().is_none());
    }

    /// A symlink planted as a keyring configuration file is refused. Nothing outside the
    /// keyring is created, extended, or re-moded, whether the link dangles or names an existing
    /// file. `init` runs as root; followed, either link writes wherever its owner points it.
    #[test]
    fn init_refuses_a_symlinked_configuration_file_and_touches_nothing_outside() {
        let Some(admin) = ThrowawayAdmin::new() else { return };
        let home = admin.home().to_path_buf();
        let outside = tempfile::tempdir().unwrap();
        let victim = outside.path().join("victim");
        std::fs::write(&victim, "secret\n").unwrap();
        std::fs::set_permissions(&victim, std::fs::Permissions::from_mode(0o600)).unwrap();
        let dangling = outside.path().join("created-by-init");

        for (name, target) in [("gpg.conf", &dangling), ("gpg-agent.conf", &victim)] {
            for file in ["gpg.conf", "gpg-agent.conf"] {
                std::fs::remove_file(home.join(file)).ok();
            }
            std::os::unix::fs::symlink(target, home.join(name)).unwrap();

            let err = KeyringAdmin::init(&home).unwrap_err();
            assert!(matches!(err, Error::KeyringUnusable { .. }), "{name}: {err:?}");
            std::fs::remove_file(home.join(name)).unwrap();
        }

        assert!(!dangling.exists(), "init created a file through a dangling link");
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "secret\n");
        let mode = std::fs::metadata(&victim).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    /// The open itself refuses a link, whatever tested the keyring before it. A link that
    /// appears after that test must still create nothing and extend nothing outside.
    #[test]
    fn a_symlinked_configuration_file_is_never_written_through() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let victim = outside.path().join("victim");
        std::fs::write(&victim, "secret\n").unwrap();
        let dangling = outside.path().join("created-by-init");

        for (name, target) in [("gpg.conf", &dangling), ("gpg-agent.conf", &victim)] {
            let link = dir.path().join(name);
            std::os::unix::fs::symlink(target, &link).unwrap();
            let err = ensure_conf_options(&link, GPG_CONF_OPTIONS).unwrap_err();
            assert!(matches!(err, Error::Gpgme { .. }), "{name}: {err:?}");
        }

        assert!(!dangling.exists(), "a file was created through a dangling link");
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "secret\n");
    }

    /// GnuPG starts the agent that `gpg.conf` names. A keyring another user could change is
    /// therefore refused before `init` writes a file and before any operation starts GnuPG.
    #[test]
    fn a_keyring_another_user_could_change_is_refused_before_gnupg_runs() {
        let chmod = |path: &Path, mode: u32| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        let home = tempfile::tempdir().unwrap();
        let conf = home.path().join("gpg.conf");
        std::fs::write(&conf, "agent-program /nonexistent/planted\n").unwrap();

        chmod(&conf, 0o644);
        chmod(home.path(), 0o777);
        let from_init = KeyringAdmin::init(home.path()).unwrap_err();
        let from_open = KeyringAdmin::open(home.path()).unwrap_err();
        chmod(home.path(), 0o700);
        for error in [&from_init, &from_open] {
            assert!(
                matches!(error, Error::KeyringUnusable { reason, .. }
                    if reason.contains("writable by its group or others")),
                "{error:?}"
            );
        }

        chmod(&conf, 0o666);
        for error in [
            KeyringAdmin::init(home.path()).unwrap_err(),
            KeyringAdmin::open(home.path()).unwrap_err(),
        ] {
            assert!(
                matches!(&error, Error::KeyringUnusable { reason, .. }
                    if reason.contains("gpg.conf")),
                "{error:?}"
            );
        }

        let entries: Vec<_> = std::fs::read_dir(home.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries, ["gpg.conf"], "a refused init must write nothing");
        assert_eq!(
            std::fs::read_to_string(&conf).unwrap(),
            "agent-program /nonexistent/planted\n",
            "a refused init must not extend the configuration"
        );
    }

    /// A last line with no newline stays a line of its own. Joined to the first option, it
    /// becomes an option GnuPG does not know, and every later call fails.
    #[test]
    fn an_option_is_never_joined_to_an_unterminated_last_line() {
        let dir = tempfile::tempdir().unwrap();
        let conf = dir.path().join("gpg.conf");
        std::fs::write(&conf, "trust-model pgp").unwrap();

        ensure_conf_options(&conf, GPG_CONF_OPTIONS).unwrap();
        let after_first = std::fs::read_to_string(&conf).unwrap();
        ensure_conf_options(&conf, GPG_CONF_OPTIONS).unwrap();

        assert!(after_first.starts_with("trust-model pgp\nno-greeting\n"), "{after_first}");
        assert_eq!(std::fs::read_to_string(&conf).unwrap(), after_first);

        // Nothing to append means nothing is written, the newline included.
        let complete = dir.path().join("gpg-agent.conf");
        std::fs::write(&complete, "disable-scdaemon").unwrap();
        ensure_conf_options(&complete, GPG_AGENT_CONF_OPTIONS).unwrap();
        assert_eq!(std::fs::read_to_string(&complete).unwrap(), "disable-scdaemon");
    }

    /// `trustdb.gpg` is re-moded on every `init`, including one over an existing keyring. A
    /// link planted there must not carry the `0644` to the file it names.
    #[test]
    fn init_does_not_remode_the_target_of_a_symlinked_trust_database() {
        let Some(admin) = ThrowawayAdmin::new() else { return };
        let home = admin.home().to_path_buf();
        KeyringAdmin::init(&home).unwrap();
        let outside = tempfile::tempdir().unwrap();
        let victim = outside.path().join("trustdb.gpg");
        // A copy of the real trust database, so GnuPG itself can still read through the link.
        std::fs::copy(home.join(TRUSTDB), &victim).unwrap();
        std::fs::set_permissions(&victim, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::remove_file(home.join(TRUSTDB)).unwrap();
        std::os::unix::fs::symlink(&victim, home.join(TRUSTDB)).unwrap();

        assert!(KeyringAdmin::init(&home).is_err(), "a symlinked trust database was accepted");

        let mode = std::fs::metadata(&victim).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "init changed the mode of a file outside the keyring");
    }

    #[test]
    fn set_mode_does_not_follow_a_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let victim = dir.path().join("victim");
        std::fs::write(&victim, "").unwrap();
        std::fs::set_permissions(&victim, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&victim, &link).unwrap();

        assert!(set_mode(&link, READABLE_MODE, Operation::SetKeyringFileMode).is_err());
        let mode = std::fs::metadata(&victim).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    fn master_never_expires(admin: &KeyringAdmin) -> bool {
        let mut context = admin.context().unwrap();
        let master = admin.find_master_key(&mut context).unwrap().unwrap();
        master.primary_key().unwrap().never_expires()
    }

    /// `fast_admin` generates its key the way a zero duration without `NOEXPIRE` does, so it
    /// carries GnuPG's default expiry. `init` must remove it once, and report that it did.
    #[test]
    fn init_removes_an_expiry_date_from_an_existing_master_key() {
        let Some(admin) = ThrowawayAdmin::new() else { return };
        assert!(!master_never_expires(&admin), "the fixture must start with an expiring key");

        let (_, first) = KeyringAdmin::init(admin.home()).unwrap();
        assert!(first.master_key_expiry_removed, "{first:?}");
        assert!(master_never_expires(&admin), "the master key still expires after init");

        let (_, second) = KeyringAdmin::init(admin.home()).unwrap();
        assert!(!second.master_key_expiry_removed, "a second init must change nothing");
    }

    /// `import` streams its file through the audited door. A FIFO is refused rather than
    /// opened for a read that blocks until a writer appears.
    #[test]
    fn import_refuses_a_fifo_without_blocking() {
        let Some(admin) = ThrowawayAdmin::new() else { return };
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("keys.gpg");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .is_ok_and(|status| status.success());
        if !made {
            return;
        }
        let err = admin.import(&fifo).unwrap_err();
        assert!(matches!(err, Error::Gpgme { .. }), "{err:?}");
    }

    /// `init` reports an existing keyring as unchanged. It must therefore leave the mode
    /// alone. The default keyring is pacman's own, at mode `0755`. See [`create_keyring_dir`].
    #[test]
    fn init_does_not_remode_an_existing_keyring() {
        let Some(admin) = ThrowawayAdmin::new() else { return };
        std::fs::set_permissions(admin.home(), std::fs::Permissions::from_mode(0o755)).unwrap();

        KeyringAdmin::init(admin.home()).unwrap();

        let mode = std::fs::metadata(admin.home()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755, "an existing keyring's mode is its owner's business");
    }

    /// `init` sets the directory's mode only when this answer says the directory is new.
    #[test]
    fn create_keyring_dir_reports_whether_it_created_the_directory() {
        let parent = tempfile::tempdir().unwrap();
        // Two levels deep, so this exercises the `create_dir_all` branch.
        let home = parent.path().join("missing").join("gnupg");
        assert!(create_keyring_dir(&home).unwrap(), "a fresh directory must report as created");
        assert!(home.is_dir());
        assert!(!create_keyring_dir(&home).unwrap(), "the second call must report as existing");
    }

    /// A keyring shared with pacman-key has two keys with ultimate ownertrust. A pattern that lists
    /// one of them must not hide what the other one signed.
    #[test]
    fn a_local_signature_is_reported_whatever_the_patterns() {
        let Some(admin) = ThrowawayAdmin::new() else { return };
        let Some((foreign_path, fingerprint)) = foreign_public_key() else { return };
        admin.import(&foreign_path).unwrap();
        admin.lsign(&fingerprint).unwrap();
        let pacman = "pacman@localhost";
        admin
            .context()
            .unwrap()
            .create_key_with_flags(
                format!("Pacman Keyring Master Key <{pacman}>"),
                "ed25519",
                Duration::ZERO,
                gpgme::CreateKeyFlags::CERT | gpgme::CreateKeyFlags::NOPASSWD,
            )
            .unwrap();

        for patterns in
            [vec![], vec![fingerprint.clone()], vec![fingerprint.clone(), pacman.into()]]
        {
            let keys = admin.find_keys(&patterns).unwrap();
            let foreign = keys.iter().find(|key| key.fingerprint == fingerprint).unwrap();
            assert!(foreign.locally_signed, "{patterns:?}");
        }
    }

    /// An old key can have a user ID in Latin-1. It is listed all the same: the confirmation of
    /// `piko key lsign-key` would otherwise name no owner.
    #[test]
    fn a_user_id_that_is_not_utf_8_is_listed() {
        use std::process::{Command, Stdio};
        let Some(home) = private_dir() else { return };
        // `--charset utf-8` makes GnuPG store the byte as it is given.
        let Ok(mut gpg) = Command::new("gpg")
            .arg("--homedir")
            .arg(home.path())
            .args(["--batch", "--charset", "utf-8", "--generate-key"])
            .stdin(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            return;
        };
        let parameters = b"%no-protection\nKey-Type: eddsa\nKey-Curve: ed25519\nKey-Usage: sign\n\
            Name-Real: J\xf6rg\nName-Email: j@example.invalid\nExpire-Date: 0\n%commit\n";
        gpg.stdin.take().unwrap().write_all(parameters).unwrap();
        if !gpg.wait().unwrap().success() {
            return;
        }

        let keys = KeyringAdmin::open(home.path()).unwrap().list_keys().unwrap();
        let user_ids: Vec<_> = keys.iter().flat_map(|key| &key.user_ids).collect();
        assert_eq!(user_ids, ["J\u{fffd}rg <j@example.invalid>"]);
    }

    /// `describe_key` must resolve every identifier GnuPG resolves. The CLI's confirmation
    /// prompt must name the same key `lsign` and `delete` will change.
    #[test]
    fn describe_key_resolves_the_same_identifiers_the_operations_do() {
        let Some(admin) = ThrowawayAdmin::new() else { return };
        let Some((foreign_path, fingerprint)) = foreign_public_key() else { return };
        admin.import(&foreign_path).unwrap();

        let by_fingerprint = admin.describe_key(&fingerprint).unwrap();
        assert_eq!(by_fingerprint.fingerprint, fingerprint);

        // An email address. GnuPG resolves it, but no fingerprint contains it as text.
        let by_email = admin.describe_key("foreign@example.invalid").unwrap();
        assert_eq!(by_email.fingerprint, fingerprint);

        // A hex slice from the middle of a fingerprint is not a key ID. It must not resolve.
        let middle = fingerprint.get(8..16).unwrap();
        let err = admin.describe_key(middle).unwrap_err();
        assert!(matches!(err, Error::KeyNotFound { .. }), "{err:?}");
    }
}
