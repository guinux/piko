//! Resource limits applied while reading databases, archives and system files.
//!
//! Every file is read into memory before it is parsed: neither piko's readers nor the `alpm-mtree`
//! crate offers a streaming API. So a database directory is an untrusted input that can dictate an
//! allocation, and each read is bounded.
//!
//! Each default comes from a measurement of a real Arch installation, which the field's
//! documentation gives. The headroom differs with the source:
//!
//! - A factor of 8 to 256 for the files of a local entry. A `files` limit below 2 MiB, which looks
//!   reasonable, would refuse a real package (`code`).
//! - A factor of 5 to 7 for the size of a repository archive. More would allow archives that are no
//!   plausible database.
//! - A factor of several hundred for a small system file, which costs little even at its limit.
//!
//! # A byte bound does not bound what a parse builds
//!
//! A relation line of two bytes (`a` and a newline) becomes an 88-byte `RelationOrSoname` plus its
//! own allocation. So 64 MiB of `desc` text parses into 3.7 GiB, from an archive of 59 KiB. The
//! entries a parse builds are therefore counted too, across the whole archive
//! ([`Limits::repo_max_relations`], [`Limits::repo_max_paths`]), and the length of a file list is
//! checked before its parse ([`Limits::repo_entry_paths`]).

use std::fmt;

const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;

/// Identifies which limit was exceeded, for error reporting.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[non_exhaustive]
pub enum Limit {
    /// The maximum size of one `desc`: the file of a local entry, or a member of a repository
    /// archive.
    Desc,
    /// The maximum size of an entry's `files` file.
    Files,
    /// The maximum on-disk (possibly compressed) size of an entry's `mtree` file.
    MtreeCompressed,
    /// The maximum size of an entry's `mtree` file after decompression.
    MtreeInflated,
    /// The maximum size of the `ALPM_DB_VERSION` file.
    SchemaVersion,
    /// The maximum on-disk (compressed) size of a repository database archive.
    RepoCompressed,
    /// The maximum total size of a repository database archive after decompression.
    RepoInflated,
    /// The maximum size of a single `files` member inside a repository archive.
    RepoEntry,
    /// The maximum total size of the `desc` members of one repository archive.
    RepoDescs,
    /// The maximum size of one tar extension header inside a repository archive: a GNU long
    /// name or a PAX record list.
    RepoExtension,
    /// The maximum size of a `pacman.conf` file, or any file it `Include`s.
    PacmanConf,
    /// The maximum size of an alpm `.hook` file.
    ///
    /// Separate from [`Self::PacmanConf`] even though the grammar is shared. A hook directory
    /// is written to by every package that ships one. The population of files behind this
    /// bound is much larger and much less curated than the single configuration file behind
    /// that one.
    Hook,
    /// The maximum size of the kernel's mount table.
    MountTable,
    /// The maximum size of a transaction journal.
    Journal,
    /// The maximum size of a keyring's trust list, `<name>-trusted` or `<name>-revoked`.
    KeyringList,
    /// The maximum size of a time zone file: `/etc/localtime`, or the file `TZ` names.
    TimeZone,
    /// The maximum size of a file that describes a running process, such as `/proc/<pid>/maps`.
    Process,
}

impl Limit {
    /// The human-readable name of this limit, as it appears in error messages.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Desc => "desc",
            Self::Files => "files",
            Self::MtreeCompressed => "compressed mtree",
            Self::MtreeInflated => "inflated mtree",
            Self::SchemaVersion => "schema version file",
            Self::RepoCompressed => "compressed repository archive",
            Self::RepoInflated => "inflated repository archive",
            Self::RepoEntry => "repository archive member",
            Self::RepoDescs => "repository archive desc total",
            Self::RepoExtension => "repository archive extension header",
            Self::PacmanConf => "pacman.conf file",
            Self::Hook => "hook file",
            Self::MountTable => "mount table",
            Self::Journal => "transaction journal",
            Self::KeyringList => "keyring trust list",
            Self::TimeZone => "time zone file",
            Self::Process => "process file",
        }
    }
}

impl fmt::Display for Limit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Bounds on the resources a single local database may consume.
///
/// Use [`Limits::default`] unless you have a specific reason not to. The defaults are
/// generous enough for any real system.
///
/// ```
/// use piko_db::Limits;
///
/// // Tighten the mtree bound on a memory-constrained system.
/// let limits = Limits { mtree_inflated_bytes: 32 * 1024 * 1024, ..Limits::default() };
/// assert_eq!(limits.desc_bytes, Limits::default().desc_bytes);
/// ```
// Deliberately *not* `#[non_exhaustive]`. Functional update syntax
// (`Limits { desc_bytes: .., ..Default::default() }`) is the intended way to adjust one
// bound, and `#[non_exhaustive]` forbids it outside this crate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Limits {
    /// Maximum size in bytes of one `desc`, in a local entry or in a repository archive. The
    /// largest observed is 4 KiB in an entry, and 31 KB in `extra`.
    pub desc_bytes: u64,
    /// Maximum size in bytes of a `files` file. The largest observed is 2.0 MiB (`code`).
    pub files_bytes: u64,
    /// Maximum on-disk size in bytes of an `mtree` file, before decompression. The largest
    /// observed is 833 KiB.
    pub mtree_compressed_bytes: u64,
    /// Maximum size in bytes of an `mtree` file after decompression.
    ///
    /// This is the bound that makes a compression bomb in the database harmless. The
    /// `alpm-mtree` crate inflates gzip internally with no bound of its own. So
    /// [`crate::local::LocalPackage`] performs the decompression itself against this limit and
    /// never hands a compressed stream to the parser.
    pub mtree_inflated_bytes: u64,
    /// Maximum size in bytes of the `ALPM_DB_VERSION` file.
    pub schema_version_bytes: u64,
    /// Maximum number of entries a database directory may contain.
    ///
    /// Exceeding this is a hard error rather than a diagnostic. A directory this large is
    /// not a plausible package database, and continuing would mean an unbounded allocation.
    ///
    /// This counts **packages**, not directory entries. A stray file, a symlink or a
    /// badly-named directory consumes no budget. A database holding exactly this many
    /// packages opens regardless of what else sits next to them (`ALPM_DB_VERSION` always
    /// does). Those are bounded by [`Limits::max_diagnostics`] instead.
    pub max_entries: usize,
    /// Maximum number of diagnostics a single open may collect, after which further ones are
    /// counted but not stored.
    ///
    /// A directory of a million badly-named entries yields a million diagnostics and no package, so
    /// [`Limits::max_entries`] and [`Limits::repo_max_packages`] do not bound them. Exceeding this
    /// is *not* an error: a database that is otherwise readable stays readable, and the overflow is
    /// reported as a count (`diagnostics_dropped`).
    pub max_diagnostics: usize,
    /// Maximum on-disk (compressed) size in bytes of a repository database archive.
    ///
    /// Checked before decompression begins. The largest observed is `extra.files`, at 50 MB.
    pub repo_compressed_bytes: u64,
    /// Maximum total size in bytes of a repository database archive after decompression.
    ///
    /// The decoder in [`crate::compression`] has no size cap of its own. So this is the bound
    /// that makes a decompression bomb in a repository archive harmless. A counting reader
    /// wrapped around the decoder enforces it; see `repo::archive::BoundedReader`.
    ///
    /// Defaults to exactly [`u32::MAX`]. The files arena indexes paths with `u32` offsets
    /// into a single `String` (measured 556 MiB against ~800 MiB for `Vec<PathBuf>` on
    /// `extra`). So this is also the hard ceiling that arithmetic can address, not just a
    /// size policy. The largest observed is `extra.files`, at 581 MB.
    pub repo_inflated_bytes: u64,
    /// Maximum size in bytes of a single `files` member inside a repository archive. The largest
    /// observed is the one of `gstreamer-docs`, at 12.7 MB. [`Limits::desc_bytes`] bounds a `desc`
    /// member.
    pub repo_entry_bytes: u64,
    /// Maximum total size in bytes of the `desc` members of a repository archive.
    ///
    /// An open database keeps the text of each package's `desc`, to back the fields it parses on
    /// demand. [`Limits::repo_inflated_bytes`] leaves room for the file lists, which a `desc` never
    /// needs, so it would let an archive of a few hundred KiB keep 4 GiB.
    ///
    /// Exceeding this is a hard error ([`crate::Error::LimitExceeded`]).
    ///
    /// Measured on the machine this was developed against: 18.2 MB in `extra`. The default leaves
    /// a headroom of 14.
    pub repo_descs_bytes: u64,
    /// Maximum size in bytes of one tar extension header inside a repository archive: a GNU
    /// long name, a GNU long link name, or a PAX record list.
    ///
    /// Such a header gives the next member a path too long for its own header. It is read
    /// whole before the member it describes, so [`Limits::repo_entry_bytes`] does not bound
    /// it. The size the header declares is tested before it is read.
    ///
    /// A member path is `<name>-<version>/desc` or `<name>-<version>/files`. The longest one
    /// in this machine's repositories is 88 bytes, and `repo-add` writes no extension header
    /// for a path that fits the 255 bytes of a `ustar` header. The default is far above both.
    pub repo_extension_bytes: u64,
    /// Maximum number of packages a repository database archive may name.
    ///
    /// The `desc` members and the `files` members are counted apart, and each one counts, whether
    /// it parses or not. An empty `files` member still costs an entry of the file-list index.
    ///
    /// Exceeding this is a hard error, for the same reason as [`Limits::max_entries`]. It is
    /// detected **during** the archive walk rather than after it. The bound exists to stop
    /// the allocation, so it must fire before every `desc` in an oversized archive is parsed.
    ///
    /// Measured on the machine this was developed against: 15 364 packages in `extra`. The default
    /// leaves a headroom of 8. An entry of the file-list index takes about 500 bytes, and an empty
    /// member compresses to a few, so a bound of a million would let an archive of 7 MiB take
    /// 506 MiB.
    pub repo_max_packages: usize,
    /// Maximum number of relation entries a repository database archive may carry, across all
    /// its packages.
    ///
    /// A relation entry is one value line of `%DEPENDS%`, `%PROVIDES%`, `%CONFLICTS%`,
    /// `%REPLACES%` or `%GROUPS%`. Each one becomes a parsed value of about 100 bytes, from as
    /// little as two bytes of text. So [`Limits::repo_descs_bytes`] and
    /// [`Limits::repo_inflated_bytes`] do not bound the memory these values take, and
    /// [`Limits::repo_compressed_bytes`] bounds it even less.
    ///
    /// Each entry is counted before it is parsed, so the bound stops the allocation rather than
    /// reporting it. `%DEPENDS%` is counted at open time too, although its parse is deferred: the
    /// count then covers every value the database can ever build.
    ///
    /// Exceeding this is a hard error ([`crate::Error::TooManyRelations`]), for the same reason
    /// as [`Limits::repo_max_packages`].
    ///
    /// Measured on the machine this was developed against: 86 910 entries in `extra`, and 1654
    /// in its largest package (`texlive-latexextra`). The default leaves a headroom of 24 and
    /// bounds the parsed values to about 250 MiB.
    pub repo_max_relations: usize,
    /// Maximum number of file-list paths a repository database archive may carry, across all
    /// its packages.
    ///
    /// The files arena stores each path's bytes once, plus a 4-byte offset that
    /// [`Limits::repo_inflated_bytes`] does not count. A path of one byte then costs five. This
    /// bound caps the offsets at 128 MiB.
    ///
    /// Exceeding this is a hard error ([`crate::Error::TooManyPaths`]).
    ///
    /// Measured on the machine this was developed against: 7 720 161 paths in `extra.files`.
    /// The default leaves a headroom of 4. It must stay at or below [`u32::MAX`], the most
    /// paths the arena can address.
    pub repo_max_paths: usize,
    /// Maximum number of lines in a single `files` member of a repository archive.
    ///
    /// The reader sorts and checks a member as one borrowed `&str` per line, 16 bytes each,
    /// before piko copies the paths into the files arena. The lines are counted before that
    /// parse, so the bound stops the allocation. The count includes the `%FILES%` header line.
    ///
    /// Exceeding this is a hard error ([`crate::Error::TooManyEntryPaths`]).
    ///
    /// Measured on the machine this was developed against: 140 183 lines in the largest member
    /// (`gstreamer-docs`). The default leaves a headroom of 7 and bounds that parse to about
    /// 16 MiB, plus the set of paths its checks build.
    pub repo_entry_paths: usize,
    /// Maximum size in bytes of a `pacman.conf` file, or any file it `Include`s. A stock
    /// `/etc/pacman.conf` is 2.8 KB.
    pub pacman_conf_bytes: u64,
    /// Maximum size in bytes of an alpm `.hook` file. The largest of 45 installed ones is 638
    /// bytes.
    pub hook_bytes: u64,
    /// Maximum size in bytes of the kernel's mount table.
    ///
    /// The table is read once per disk-space check, to decide which filesystem each path a
    /// transaction writes belongs to. Its length is the number of mounts in this namespace,
    /// which this machine does not control: a container host can publish thousands. 29
    /// mounts take 2.7 KB.
    pub mount_table_bytes: u64,
    /// Maximum size in bytes of a transaction journal, `<dbpath>/piko-journal`.
    ///
    /// A step takes about 110 bytes, so 16 MiB holds well over a hundred thousand steps.
    pub journal_bytes: u64,
    /// Maximum size in bytes of a keyring's trust list, `<name>-trusted` or `<name>-revoked`.
    ///
    /// 1 MiB holds more than 20,000 fingerprints.
    pub keyring_list_bytes: u64,
    /// Maximum size in bytes of a time zone file: `/etc/localtime`, or the file `TZ` names.
    ///
    /// 1 MiB holds hundreds of times the largest zone in `/usr/share/zoneinfo`.
    pub time_zone_bytes: u64,
    /// Maximum size in bytes of a file that describes a running process, such as
    /// `/proc/<pid>/maps`.
    ///
    /// The largest `maps` of a desktop session is 217 KiB. The kernel lists at most 65530 areas
    /// by default, about 100 bytes each.
    pub process_bytes: u64,
    /// Maximum number of candidate packages a single planning run may consider.
    ///
    /// One candidate per installed package plus one per package in every configured
    /// repository. This bounds the whole problem the solver is handed, not any one database.
    /// [`Limits::repo_max_packages`] already bounds each repository on its own. Nothing
    /// bounds their *sum*, and the sum is what a solver allocates against.
    ///
    /// Measured on the machine this was developed against: 1157 installed packages, plus
    /// 15 200 across `core` and `extra`. So the default leaves roughly two orders of
    /// magnitude of headroom over a large real system.
    ///
    /// This is a count rather than a byte size. So like [`Limits::max_entries`] it is
    /// reported through its own error ([`crate::Error::TooManySolvables`]) rather than
    /// through [`Limit`], which enumerates only the size bounds.
    pub solve_max_solvables: usize,
    /// Maximum number of conflicts the solver may resolve before giving up.
    ///
    /// This is what makes the search terminate. A hostile repository can craft a clause set
    /// with pathological backtracking behavior. "Takes forever" is not an acceptable outcome
    /// for a package manager, so the search is bounded, and exceeding the bound raises
    /// [`crate::Error::SolveBudgetExhausted`].
    ///
    /// Counted in conflicts rather than in elapsed time, so a run is reproducible. The same
    /// databases and the same targets either solve or fail identically on a fast machine and
    /// a slow one.
    ///
    /// Real dependency graphs need almost none. A plan that reproduces libalpm's greedy
    /// descent resolves zero by definition, so the default is set for headroom rather than
    /// tuned.
    pub solve_max_conflicts: usize,
    /// Maximum number of clauses a single encoding may emit.
    ///
    /// Bounds the compiled problem itself, which grows with the *product* of the reachable
    /// candidates and their relations, not with either alone. A repository whose packages
    /// each conflict with every other would emit a quadratic number of clauses from a linear
    /// number of packages. Neither [`Limits::solve_max_solvables`] nor
    /// [`Limits::repo_max_packages`] would notice.
    ///
    /// Enforced while clauses are emitted, not afterwards. An encoding crafted to explode is
    /// stopped, not merely reported once complete.
    pub solve_max_clauses: usize,
    /// Maximum number of packages one planning pass may look up for the dependencies and the
    /// conflicts.
    ///
    /// A dependency is compared with each package of its name and each `%PROVIDES%` entry of that
    /// name. Each package that satisfies it becomes a literal of one clause. So
    /// [`Limits::solve_max_clauses`] does not bound this work, nor the memory it takes: a
    /// repository of 16 000 packages that all provide and all need one name gives 16 000 clauses
    /// of 16 000 literals each, which is 1 GiB and more than a minute.
    ///
    /// Counted before each lookup, so a lookup past the bound does not run.
    ///
    /// Measured on the machine this was developed against: a request for all 15 624 packages of
    /// `core` and `extra` at once needs fewer than 131 072 lookups, so the default leaves a factor
    /// of 16.
    pub solve_max_lookups: usize,
    /// Maximum number of package names one glob target may expand to.
    ///
    /// A pattern rewrites one command-line target into the names it selects. Without a bound,
    /// `piko install '*'` would hand the encoder every package a repository carries.
    ///
    /// Checked while the names accumulate, not once the scan has finished. So an oversized pattern
    /// costs one comparison per candidate rather than a full expansion and a solve, and the refusal
    /// carries no total.
    ///
    /// Neither [`Limits::solve_max_solvables`] nor [`Limits::solve_max_clauses`] stands in for
    /// this. The first bounds the universe rather than the request. The second fires only once the
    /// targets are in hand and their reachable cone is computed.
    ///
    /// The default clears the largest `%GROUPS%` group, `pro-audio` with 283 members, and refuses
    /// `python-*`, which names 2099 packages.
    ///
    /// A count, so like [`Limits::solve_max_solvables`] it is reported through its own error rather
    /// than through [`Limit`], which enumerates only the size bounds.
    pub glob_max_expansion: usize,
    /// Maximum number of supporting facts one explanation prints.
    ///
    /// An unsatisfiable core names one clause per frustrated requirement. A dependency with
    /// five hundred providers, each needing a version that is not there, puts five hundred
    /// lines in front of a reader who needs three.
    ///
    /// The bound covers the supporting detail only — what the installed set holds in place,
    /// the requirements at issue, and the notes saying why nothing answers them. The facts
    /// naming what was asked for and what contradicts it are kept whatever the count, because
    /// an explanation trimmed down to neither of those names nothing at all.
    ///
    /// Exceeding it is deliberately not an error, for the reason
    /// [`Limits::max_diagnostics`] is not: an explanation reports on a failure that has
    /// already happened. The overflow is counted rather than dropped in silence
    /// ([`Derivation::facts_dropped`](crate::solve::Derivation::facts_dropped)).
    ///
    /// Measured on the machine this was developed against: a core of 3 clauses for every
    /// failure a real transaction produced, and 42 for a fan-out of 40 providers built to
    /// stress it. So the default clears both with room to spare.
    pub explain_max_facts: usize,
    /// Maximum number of single-constraint changes an explanation tries before proposing one.
    ///
    /// Each candidate constraint is taken out of the compiled problem and the rest is solved
    /// again, so a proposed change is one that demonstrably leaves a solution rather than a
    /// guess. Only constraints in the unsatisfiable core are candidates, which is what keeps
    /// the count small.
    ///
    /// Exceeding it is not an error, for the reason [`Limits::explain_max_facts`] is not. The
    /// overflow is counted
    /// ([`Diagnosis::probes_dropped`](crate::solve::Diagnosis::probes_dropped)).
    ///
    /// A probe costs one copy of the compiled problem plus one solve. Measured on the machine
    /// this was developed against: 18 418 clauses copied, and a solve of about 1 ms, against
    /// the 10 to 105 ms the encode it avoids would cost. Both sit on a path that has already
    /// failed.
    pub explain_max_probes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            desc_bytes: MIB,
            files_bytes: 16 * MIB,
            mtree_compressed_bytes: 16 * MIB,
            mtree_inflated_bytes: 256 * MIB,
            schema_version_bytes: KIB,
            max_entries: 1 << 20,
            max_diagnostics: 4096,
            repo_compressed_bytes: 256 * MIB,
            repo_inflated_bytes: u64::from(u32::MAX),
            repo_entry_bytes: 64 * MIB,
            repo_descs_bytes: 256 * MIB,
            repo_extension_bytes: 64 * KIB,
            repo_max_packages: 1 << 17,
            repo_max_relations: 1 << 21,
            repo_max_paths: 1 << 25,
            repo_entry_paths: 1 << 20,
            pacman_conf_bytes: MIB,
            hook_bytes: MIB,
            mount_table_bytes: 4 * MIB,
            journal_bytes: 16 * MIB,
            keyring_list_bytes: MIB,
            time_zone_bytes: MIB,
            process_bytes: 16 * MIB,
            solve_max_solvables: 1 << 21,
            solve_max_conflicts: 1 << 20,
            solve_max_clauses: 1 << 24,
            solve_max_lookups: 1 << 21,
            glob_max_expansion: 512,
            explain_max_facts: 64,
            explain_max_probes: 64,
        }
    }
}

impl Limits {
    /// The configured maximum for `limit`, in bytes.
    ///
    /// Public because `piko-db-write` reads through [`crate::fs_util`] and must pass the same
    /// bound the reader would have used. Looking the value up, rather than hardcoding one,
    /// keeps a writer's read subject to the same policy as a reader's.
    #[must_use]
    pub const fn get(&self, limit: Limit) -> u64 {
        match limit {
            Limit::Desc => self.desc_bytes,
            Limit::Files => self.files_bytes,
            Limit::MtreeCompressed => self.mtree_compressed_bytes,
            Limit::MtreeInflated => self.mtree_inflated_bytes,
            Limit::SchemaVersion => self.schema_version_bytes,
            Limit::RepoCompressed => self.repo_compressed_bytes,
            Limit::RepoInflated => self.repo_inflated_bytes,
            Limit::RepoEntry => self.repo_entry_bytes,
            Limit::RepoDescs => self.repo_descs_bytes,
            Limit::RepoExtension => self.repo_extension_bytes,
            Limit::PacmanConf => self.pacman_conf_bytes,
            Limit::Hook => self.hook_bytes,
            Limit::MountTable => self.mount_table_bytes,
            Limit::Journal => self.journal_bytes,
            Limit::KeyringList => self.keyring_list_bytes,
            Limit::TimeZone => self.time_zone_bytes,
            Limit::Process => self.process_bytes,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The defaults must accommodate the largest files observed on a real system. A
    /// regression here would make piko reject a legitimately installed package.
    #[test]
    fn defaults_accommodate_observed_real_world_sizes() {
        let limits = Limits::default();
        assert!(limits.desc_bytes > 31 * KIB, "largest observed desc is 31 KB (extra)");
        assert!(limits.repo_descs_bytes > 18 * MIB, "the desc members of extra are 18.2 MB");
        assert!(limits.files_bytes > 2 * MIB, "largest observed files is 2.0 MiB (code)");
        assert!(
            limits.mtree_compressed_bytes > MIB,
            "largest observed mtree is 833 KiB compressed"
        );
        assert!(limits.max_entries > 1166, "a real system has ~1166 entries");
        assert!(limits.max_diagnostics > 0, "a zero cap would silently discard every diagnostic");
        assert!(
            limits.repo_compressed_bytes > 50 * MIB,
            "largest observed repo archive (extra.files) is 50 MB compressed"
        );
        assert!(
            limits.repo_inflated_bytes > 581 * MIB,
            "largest observed repo archive (extra.files) is 581 MB inflated"
        );
        assert!(
            limits.repo_entry_bytes > 13 * MIB,
            "largest observed archive member (gstreamer-docs) is 12.7 MB"
        );
        assert!(limits.repo_max_packages > 15_364, "extra.db has 15 364 packages");
        assert!(
            limits.repo_max_packages <= 1 << 17,
            "an empty files member costs about 500 bytes, from a few in the archive"
        );
        assert!(limits.repo_max_relations > 86_910, "extra.db has 86 910 relation entries");
        assert!(limits.repo_max_paths > 7_720_161, "extra.files has 7 720 161 paths");
        assert!(
            u32::try_from(limits.repo_max_paths).is_ok(),
            "the files arena addresses paths with u32 indices"
        );
        assert!(
            limits.repo_entry_paths > 140_183,
            "the largest files member (gstreamer-docs) has 140 183 lines"
        );
        assert!(limits.pacman_conf_bytes > 3 * KIB, "largest observed pacman.conf is 2.8 KB");
        assert!(
            limits.glob_max_expansion > 283,
            "the largest observed %GROUPS% group (pro-audio) has 283 members"
        );
        assert!(
            limits.glob_max_expansion < 1243,
            "a real system has 1243 installed packages; `piko remove '*'` must not expand"
        );
        assert_eq!(
            limits.repo_inflated_bytes,
            u64::from(u32::MAX),
            "this is also the arena's u32 offset ceiling, not just a size policy"
        );
    }

    #[test]
    fn get_returns_the_matching_field() {
        let limits = Limits::default();
        assert_eq!(limits.get(Limit::Desc), limits.desc_bytes);
        assert_eq!(limits.get(Limit::Files), limits.files_bytes);
        assert_eq!(limits.get(Limit::MtreeCompressed), limits.mtree_compressed_bytes);
        assert_eq!(limits.get(Limit::MtreeInflated), limits.mtree_inflated_bytes);
        assert_eq!(limits.get(Limit::SchemaVersion), limits.schema_version_bytes);
        assert_eq!(limits.get(Limit::RepoCompressed), limits.repo_compressed_bytes);
        assert_eq!(limits.get(Limit::RepoInflated), limits.repo_inflated_bytes);
        assert_eq!(limits.get(Limit::RepoEntry), limits.repo_entry_bytes);
        assert_eq!(limits.get(Limit::RepoDescs), limits.repo_descs_bytes);
        assert_eq!(limits.get(Limit::RepoExtension), limits.repo_extension_bytes);
        assert_eq!(limits.get(Limit::PacmanConf), limits.pacman_conf_bytes);
    }

    #[test]
    fn limit_names_are_stable() {
        assert_eq!(Limit::Desc.to_string(), "desc");
        assert_eq!(Limit::MtreeInflated.to_string(), "inflated mtree");
        assert_eq!(Limit::RepoInflated.to_string(), "inflated repository archive");
        assert_eq!(Limit::PacmanConf.to_string(), "pacman.conf file");
    }
}
