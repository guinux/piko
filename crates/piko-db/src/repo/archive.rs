//! The audited archive core: everything that touches a repository archive's raw bytes.
//!
//! Everything that reads a repository archive goes through [`walk`], exactly as
//! [`crate::fs_util`] is the single audited door for the local database. This module enforces
//! three properties:
//!
//! 1. **Magic-byte sniffing, not extension detection.** The real files are named `core.db` —
//!    extension `"db"`, which is not a compression suffix at all. Sniffing the header is both
//!    necessary and stronger than trusting the name. [`crate::compression`] does it, and
//!    decodes gzip, zstd and xz only.
//! 2. **Bounded decompression.** The decoder caps nothing but zstd's window and xz's
//!    dictionary.
//!    [`BoundedReader`] wraps it and records the overrun in the shared [`Bounds`]. That record
//!    is what tells a limit violation apart from a genuinely corrupt archive after `tar` fails.
//! 3. **`tar::Archive` driven directly, not through `alpm-compress::TarballReader`.**
//!    `TarballReader`'s field is concretely `Archive<CompressionDecoder>`, not generic over
//!    `Read`. So a bounding wrapper cannot be inserted into it. Its `read_entry` also re-calls
//!    `entries()` on every invocation. `tar` refuses that once the stream has moved past position
//!    0, which is impossible to satisfy against a decompressor. So `entries()` is called exactly
//!    once here.

use std::{
    borrow::Cow,
    collections::HashSet,
    io::Read as _,
    path::{Component, Path, PathBuf},
    str::Utf8Error,
    sync::Arc,
};

use alpm_types::Name;

use crate::{
    compression::{self, BoundedReader, Bounds, Decoder},
    entry_name::{EntryName, EntryNameError},
    error::{Error, IoAction, Result},
    fs_util,
    limits::{Limit, Limits},
};

/// One parsed `desc` or `files` member from a repository archive.
pub(crate) enum ArchiveItem {
    /// A `<name>-<version>/desc` member.
    Desc { entry: EntryName, text: MemberText },
    /// A `<name>-<version>/files` member.
    Files { entry: EntryName, text: MemberText },
}

/// The text of one member, or why it is not UTF-8.
///
/// A member that is not UTF-8 is one bad package, like a member that does not parse. So it goes to
/// the caller, which reports it, and it does not fail the walk.
pub(crate) type MemberText = std::result::Result<String, Utf8Error>;

/// Why a tar member was not turned into an [`ArchiveItem`].
pub(crate) enum SkipReason {
    /// The member's path is not valid UTF-8.
    NonUtf8Path,
    /// The path is not `<name>-<version>/desc` or `<name>-<version>/files`.
    UnexpectedShape,
    /// The first path component is not a valid entry name.
    InvalidEntryName(EntryNameError),
    /// The member is a symlink, hard link, device node or FIFO, not a regular file.
    NotARegularFile,
    /// The same member path appeared more than once in the archive.
    Duplicate,
}

/// A tar member that was not turned into an [`ArchiveItem`], for diagnostic reporting.
pub(crate) struct Skipped {
    /// The member's path as it appeared in the archive, or a placeholder if it was not
    /// valid UTF-8.
    pub(crate) path: String,
    pub(crate) reason: SkipReason,
}

/// Opens, decompresses and walks a repository archive exactly once.
///
/// `on_item` is called for every valid `desc` or `files` member. `on_skip` is called for every
/// member that was not one, with the reason. Directory members are skipped with no callback at
/// all. Those are the `<name>-<version>/` entries themselves. The local database applies the same
/// silent skip to `ALPM_DB_VERSION`.
///
/// `on_item` returns a `Result`, unlike `on_skip`, because a caller-side resource limit (the
/// files arena's byte cap, say) can fire there. Such a failure must abort the whole open, the
/// same way [`Error::TooManyEntries`] aborts the local database's scan. It must not be
/// downgraded to a diagnostic that lets the walk continue.
///
/// Returns the newest member modification time, with the same meaning as
/// [`newest_member_time`]. It costs nothing here, because every header is read anyway.
///
/// # Errors
///
/// - [`Error::UnsupportedCompression`] if the archive's header does not match gzip, zstd, xz
///   or an uncompressed tar.
/// - [`Error::LimitExceeded`] if the archive's compressed size, its total inflated size, or a
///   single member's size exceeds the configured [`Limits`].
/// - [`Error::TooManyEntries`] if more than [`Limits::repo_max_packages`] packages have a `desc`
///   member, or a `files` member.
/// - [`Error::Io`] for any other read failure, including a malformed tar stream.
/// - Whatever `on_item` returns, on the first failure.
pub(crate) fn walk(
    path: &Path,
    limits: &Limits,
    mut on_item: impl FnMut(ArchiveItem) -> Result<()>,
    mut on_skip: impl FnMut(Skipped),
) -> Result<Option<u64>> {
    let (mut archive, bounds) = open_bounded(path, limits)?;
    let classify = |source: std::io::Error| classify_io_error(path, source, &bounds, limits);

    let entries = raw_entries(&mut archive).map_err(classify)?;
    let mut newest = NewestMember::default();
    // Keyed on the *parsed* identity, rather than on the raw path string. That identity is the
    // entry directory name plus which member it is. A path spelled differently but denoting the
    // same member, with an interior `.` component say, would slip past a raw-string key. The
    // duplicate check would then disagree with the identity everything downstream uses.
    let mut seen_descs: HashSet<Box<str>> = HashSet::new();
    let mut seen_files: HashSet<Box<str>> = HashSet::new();

    let mut extensions = Extensions::default();

    for entry in entries {
        let mut entry = entry.map_err(classify)?;
        if extensions.absorb(&mut entry, path, &bounds, limits)? {
            continue;
        }
        let long_path = extensions.take_path();
        newest.observe(entry.header());

        // The header is consulted before the path is materialised. So the directory member
        // every package contributes costs no allocation at all: one skipped allocation per
        // package across the whole archive.
        if entry.header().entry_type() == tar::EntryType::Directory {
            continue;
        }
        let is_regular = entry.header().entry_type() == tar::EntryType::Regular;

        // Classified while the borrow on `entry` is live. The outcome is owned, which ends that
        // borrow so the member can be read below. The full path string is built only for a member
        // that is about to be reported. An accepted one never allocates it.
        let classified = match member_path(&entry, long_path.as_deref()) {
            None => Classified::NonUtf8,
            Some(raw) => classify_member(&raw, is_regular),
        };

        let (entry_name, member) = match classified {
            Classified::Accepted { entry_name, member } => (entry_name, member),
            Classified::NonUtf8 => {
                on_skip(Skipped {
                    path: "<non-utf8 path>".to_owned(),
                    reason: SkipReason::NonUtf8Path,
                });
                continue;
            }
            Classified::Rejected { path: raw_path, reason } => {
                on_skip(Skipped { path: raw_path, reason });
                continue;
            }
        };

        let seen = match member {
            Member::Desc => &mut seen_descs,
            Member::Files => &mut seen_files,
        };
        if !seen.insert(entry_name.as_str().into()) {
            on_skip(Skipped {
                path: format!("{}/{}", entry_name.as_str(), member.as_str()),
                reason: SkipReason::Duplicate,
            });
            continue;
        }
        // Each member costs the caller an entry even when it is empty or does not parse, so the
        // count covers them all. Detected here, so the rest of an oversized archive is never
        // decompressed or parsed.
        if seen.len() > limits.repo_max_packages {
            return Err(Error::TooManyEntries {
                path: path.to_path_buf(),
                max: limits.repo_max_packages,
            });
        }

        let text = read_member(&mut entry, member, &entry_name, path, &bounds, limits)?;

        on_item(match member {
            Member::Desc => ArchiveItem::Desc { entry: entry_name, text },
            Member::Files => ArchiveItem::Files { entry: entry_name, text },
        })?;
    }

    Ok(newest.value())
}

/// Returns the newest modification time of any member of the archive at `path`, in seconds
/// since the Unix epoch.
///
/// This reads tar headers only. No member body is buffered, and no `desc` is parsed. The walk
/// still inflates the whole stream, because a compressed tar has no index, so it is bounded
/// exactly as [`walk`] is: [`Limits::repo_compressed_bytes`] before decompression, and
/// [`Limits::repo_inflated_bytes`] during it. The inflated bound also bounds the number of
/// members, because each one costs at least one 512-byte header.
///
/// `None` means that no member carries a non-zero time. A reproducible archive builder can
/// write every member at time zero, and that is no evidence of when the archive was made.
///
/// # Errors
///
/// As [`walk`], except that no member is read, so no bound on a member ever applies.
pub(crate) fn newest_member_time(path: &Path, limits: &Limits) -> Result<Option<u64>> {
    let (mut archive, bounds) = open_bounded(path, limits)?;
    let classify = |source: std::io::Error| classify_io_error(path, source, &bounds, limits);
    let mut newest = NewestMember::default();
    for entry in raw_entries(&mut archive).map_err(classify)? {
        let entry = entry.map_err(classify)?;
        // An extension header is not a member, and its body is passed over, never read.
        if !is_extension(entry.header()) {
            newest.observe(entry.header());
        }
    }
    Ok(newest.value())
}

/// The newest member modification time seen so far in one archive walk.
///
/// `repo-add` writes each new entry at the time it runs, and it keeps the time of every entry
/// it copies from the previous archive. So the newest member is the time of the last
/// publication that added a package. Every member counts, directories included, and a header
/// whose time field does not parse is passed over rather than failing the walk.
#[derive(Default)]
struct NewestMember(u64);

impl NewestMember {
    fn observe(&mut self, header: &tar::Header) {
        if let Ok(time) = header.mtime() {
            self.0 = self.0.max(time);
        }
    }

    fn value(&self) -> Option<u64> {
        (self.0 > 0).then_some(self.0)
    }
}

/// Opens `path`, checks its compressed size, sniffs its compression, and wraps the decoder in
/// a [`BoundedReader`].
///
/// Returns the tar reader and the flag a decoding bound trips on overrun. `classify_io_error`
/// reads that flag to tell a limit violation apart from a corrupt archive.
fn open_bounded(
    path: &Path,
    limits: &Limits,
) -> Result<(tar::Archive<BoundedReader<Decoder>>, Arc<Bounds>)> {
    let mut file = fs_util::open_following_symlinks(path)?;

    let compressed_len =
        file.metadata().map_err(|source| Error::io(path, IoAction::Metadata, source))?.len();
    if compressed_len > limits.repo_compressed_bytes {
        return Err(Error::LimitExceeded {
            path: path.to_path_buf(),
            limit: Limit::RepoCompressed,
            max: limits.repo_compressed_bytes,
        });
    }

    let format = sniff_file(&mut file, path)?;
    // Each caller parses what it reads, and most read to the end, so the decoding overlaps it.
    let decoder = Decoder::ahead(file, format)
        .map_err(|source| Error::io(path, IoAction::Decompress, source))?;

    // A repository archive declares no size, so only the fixed limit applies.
    let bounds = Bounds::new(u64::MAX);
    let bounded = BoundedReader::new(decoder, limits.repo_inflated_bytes, Arc::clone(&bounds));
    Ok((tar::Archive::new(bounded), bounds))
}

/// Which of an entry directory's two metadata members a tar member is.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum Member {
    Desc,
    Files,
}

impl Member {
    /// Recognises a member file name. Anything else is not part of the format.
    fn parse(name: &str) -> Option<Self> {
        match name {
            "desc" => Some(Self::Desc),
            "files" => Some(Self::Files),
            _ => None,
        }
    }

    /// The member's file name, for rebuilding a path in a diagnostic.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Desc => "desc",
            Self::Files => "files",
        }
    }
}

/// What [`classify_member`] made of one tar member's path.
enum Classified {
    /// A well-formed `<name>-<version>/desc` or `/files` member of a regular file.
    Accepted { entry_name: EntryName, member: Member },
    /// The path was not valid UTF-8, so there is no path to report.
    NonUtf8,
    /// The member is not one this format defines, and is reported with its path.
    Rejected {
        /// The member's path as it appeared in the archive.
        path: String,
        reason: SkipReason,
    },
}

/// Decides what a tar member is from its path alone.
///
/// Allocating the path as a `String` is deferred to the branches that actually report it. An
/// accepted member never needs one, and it is by far the common case.
fn classify_member(raw: &Path, is_regular: bool) -> Classified {
    let rejected = |reason: SkipReason| Classified::Rejected { path: reported_path(raw), reason };

    if !is_regular {
        return rejected(SkipReason::NotARegularFile);
    }

    let Some((dir_str, member_str)) = two_components_of(raw) else {
        return rejected(SkipReason::UnexpectedShape);
    };
    let Some(member) = Member::parse(member_str) else {
        return rejected(SkipReason::UnexpectedShape);
    };
    match EntryName::parse(dir_str) {
        Ok(entry_name) => Classified::Accepted { entry_name, member },
        Err(source) => rejected(SkipReason::InvalidEntryName(source)),
    }
}

/// Walks a `.files` archive looking only for `wanted`'s `files` members, stopping as soon as
/// every one of them has been seen.
///
/// Unlike [`walk`], this is not a general-purpose primitive. It never looks at `desc` members. It
/// skips any entry whose directory does not name one of `wanted`, without buffering or parsing it.
/// And it returns without reading the rest of the archive once `wanted` is exhausted. It exists for
/// `FilesSource::file_lists_for`. There, a caller wants file lists for a handful of packages out of
/// a repository that may hold thousands.
///
/// Skipping a non-matching entry only saves the allocation and UTF-8 validation it would otherwise
/// cost. The underlying gzip stream is still sequential, so every byte up to the last matched entry
/// is still decompressed regardless.
///
/// Stopping early is what actually saves work. It is only possible once every wanted name has been
/// *seen*, which is not the same as resolved. A package present at a different version than
/// expected still counts as seen here, and its `files` member is handed to `on_item`. Any version
/// mismatch is reported later by `FilesArena::file_list` at lookup time, exactly as it is for a
/// full walk. Only a package genuinely absent from the whole archive forces a full walk. There is
/// no way to know that short of reaching the end.
///
/// There is no `on_skip`. Diagnostics from this walk are not collected, matching
/// `FilesSource::load`'s existing lazy `.files` walk, which already discards them.
///
/// # Errors
///
/// As [`walk`], for the entries actually read.
pub(crate) fn walk_matching(
    path: &Path,
    limits: &Limits,
    wanted: &HashSet<&Name>,
    mut on_item: impl FnMut(EntryName, MemberText) -> Result<()>,
) -> Result<()> {
    if wanted.is_empty() {
        return Ok(());
    }

    let (mut archive, bounds) = open_bounded(path, limits)?;
    let classify = |source: std::io::Error| classify_io_error(path, source, &bounds, limits);

    let entries = raw_entries(&mut archive).map_err(classify)?;
    let mut still_wanted: HashSet<&Name> = wanted.clone();
    let mut extensions = Extensions::default();

    for entry in entries {
        let mut entry = entry.map_err(classify)?;
        if extensions.absorb(&mut entry, path, &bounds, limits)? {
            continue;
        }
        let long_path = extensions.take_path();

        if entry.header().entry_type() != tar::EntryType::Regular {
            continue;
        }

        // Nothing is reported from this walk, so no member's path is ever materialised as a
        // `String`. The identity is parsed straight out of the borrowed path. An entry that is
        // not one of `wanted` is skipped without allocating.
        let entry_name = match member_path(&entry, long_path.as_deref()) {
            Some(raw) => match two_components_of(&raw) {
                Some((dir_str, "files")) => match EntryName::parse(dir_str) {
                    Ok(parsed) => parsed,
                    Err(_) => continue,
                },
                _ => continue,
            },
            None => continue,
        };

        if !still_wanted.remove(entry_name.name()) {
            continue;
        }

        let text = read_member(&mut entry, Member::Files, &entry_name, path, &bounds, limits)?;
        on_item(entry_name, text)?;

        if still_wanted.is_empty() {
            break;
        }
    }

    Ok(())
}

/// Reads one member whole, as text.
///
/// A `desc` is refused past [`Limits::desc_bytes`]. A `files` is refused past
/// [`Limits::repo_entry_bytes`] or [`Limits::repo_entry_paths`]. See `read_bounded` for how a
/// byte bound is applied.
fn read_member(
    entry: &mut tar::Entry<'_, BoundedReader<Decoder>>,
    member: Member,
    entry_name: &EntryName,
    path: &Path,
    bounds: &Bounds,
    limits: &Limits,
) -> Result<MemberText> {
    let buf = match member {
        Member::Desc => read_bounded(entry, path, bounds, limits, Limit::Desc)?,
        Member::Files => {
            let buf = read_bounded(entry, path, bounds, limits, Limit::RepoEntry)?;
            check_file_list_length(path, entry_name, &buf, limits)?;
            buf
        }
    };
    Ok(String::from_utf8(buf).map_err(|error| error.utf8_error()))
}

/// Reads the body of one tar entry whole, refusing one larger than `limit` allows.
///
/// The size the header declares is tested first, so an oversized body is refused before it is
/// read. The read stops one byte past the bound, whatever the header said.
fn read_bounded(
    entry: &mut tar::Entry<'_, BoundedReader<Decoder>>,
    path: &Path,
    bounds: &Bounds,
    limits: &Limits,
    limit: Limit,
) -> Result<Vec<u8>> {
    let classify = |source: std::io::Error| classify_io_error(path, source, bounds, limits);
    let max = limits.get(limit);
    let too_large = || Error::LimitExceeded { path: path.to_path_buf(), limit, max };

    let declared = entry.header().size().map_err(classify)?;
    if declared > max {
        return Err(too_large());
    }
    let mut buf = Vec::new();
    entry.take(max.saturating_add(1)).read_to_end(&mut buf).map_err(classify)?;
    let read = u64::try_from(buf.len()).unwrap_or(u64::MAX);
    if read > max {
        return Err(too_large());
    }
    // `tar` reads a member through a `Take` over the stream, so an archive cut inside a member
    // ends it early with no error. `walk` then fails on the next header, but `walk_matching`
    // stops once it has every member it wants, and would return what is left of a cut one.
    if read < declared {
        return Err(classify(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "the archive ends inside a member",
        )));
    }
    Ok(buf)
}

/// The entries of `archive`, extension headers included, each as the archive holds it.
///
/// `tar` otherwise reads a GNU long name and a PAX record list itself, whole and with no
/// bound, before it yields the member they describe. [`Extensions`] reads them instead,
/// against [`Limits::repo_extension_bytes`].
fn raw_entries(
    archive: &mut tar::Archive<BoundedReader<Decoder>>,
) -> std::io::Result<tar::Entries<'_, BoundedReader<Decoder>>> {
    Ok(archive.entries()?.raw(true))
}

/// Whether `header` opens a tar extension header: a GNU long name, a GNU long link name, or a
/// PAX record list. As in `tar`, only a `ustar` or GNU header can be one.
fn is_extension(header: &tar::Header) -> bool {
    let kind = header.entry_type();
    (header.as_gnu().is_some() || header.as_ustar().is_some())
        && (kind.is_gnu_longname()
            || kind.is_gnu_longlink()
            || kind.is_pax_local_extensions()
            || kind.is_pax_global_extensions())
}

/// The path that the extension headers before a member give it.
///
/// A GNU long name is the path itself. A PAX record list gives one in its `path` record. When
/// a member has both, the GNU long name is its path, as in `tar`. A link name and a global
/// record list give no path to a `desc` or a `files` member, and are passed over. A PAX `size`
/// record is not read: the header of a member states its size, and a member of a repository
/// archive is far below the 8 GiB that header can state.
#[derive(Default)]
struct Extensions {
    gnu_long_name: Option<Vec<u8>>,
    pax_path: Option<Vec<u8>>,
}

impl Extensions {
    /// Reads `entry` if it is an extension header, and returns whether it was one.
    ///
    /// # Errors
    ///
    /// [`Error::LimitExceeded`] naming [`Limit::RepoExtension`] if the header is larger than
    /// [`Limits::repo_extension_bytes`]. It is refused before it is read.
    fn absorb(
        &mut self,
        entry: &mut tar::Entry<'_, BoundedReader<Decoder>>,
        path: &Path,
        bounds: &Bounds,
        limits: &Limits,
    ) -> Result<bool> {
        if !is_extension(entry.header()) {
            return Ok(false);
        }
        let kind = entry.header().entry_type();
        if kind.is_gnu_longname() {
            let mut name = read_bounded(entry, path, bounds, limits, Limit::RepoExtension)?;
            // GNU tar ends the name with a NUL.
            if name.last() == Some(&0) {
                name.pop();
            }
            self.gnu_long_name = Some(name);
        } else if kind.is_pax_local_extensions() {
            let records = read_bounded(entry, path, bounds, limits, Limit::RepoExtension)?;
            // A record that does not parse is passed over, as `tar` passes over it.
            let path_record = tar::PaxExtensions::new(&records)
                .filter_map(std::result::Result::ok)
                .find(|record| record.key_bytes() == b"path");
            if let Some(record) = path_record {
                self.pax_path = Some(record.value_bytes().to_vec());
            }
        }
        Ok(true)
    }

    /// The path the headers read since the last member give this one, if they give one.
    fn take_path(&mut self) -> Option<PathBuf> {
        use std::os::unix::ffi::OsStringExt as _;

        let pax = self.pax_path.take();
        self.gnu_long_name.take().or(pax).map(|bytes| std::ffi::OsString::from_vec(bytes).into())
    }
}

/// The path of a member: the one its extension headers gave it, or the one in its own header.
/// `None` when the header's path cannot be read.
fn member_path<'a>(
    entry: &'a tar::Entry<'_, BoundedReader<Decoder>>,
    long_path: Option<&'a Path>,
) -> Option<Cow<'a, Path>> {
    match long_path {
        Some(path) => Some(Cow::Borrowed(path)),
        None => entry.path().ok(),
    }
}

/// The most characters of a refused member's path that a diagnostic keeps.
const REPORTED_PATH_CHARS: usize = 256;

/// The path of a refused member, as a diagnostic keeps it: its first
/// [`REPORTED_PATH_CHARS`] characters, with `…` after them if it is longer.
///
/// A diagnostic stays with the open database. So a path the archive chose must not decide how
/// much memory it holds, nor how long the line a frontend prints is.
fn reported_path(raw: &Path) -> String {
    use std::os::unix::ffi::OsStrExt as _;

    let bytes = raw.as_os_str().as_bytes();
    // Four bytes are the most one character takes, so this prefix holds enough of them.
    let prefix = bytes.get(..REPORTED_PATH_CHARS.saturating_mul(4)).unwrap_or(bytes);
    let text = String::from_utf8_lossy(prefix);
    match text.char_indices().nth(REPORTED_PATH_CHARS) {
        Some((end, _)) => format!("{}…", text.get(..end).unwrap_or_default()),
        None if prefix.len() < bytes.len() => format!("{text}…"),
        None => text.into_owned(),
    }
}

/// Refuses a `files` member with more lines than [`Limits::repo_entry_paths`].
///
/// Runs before the caller parses the member. `alpm-repo-db` builds one `PathBuf` per line, about
/// 56 bytes each, so a member of one-byte lines at the [`Limits::repo_entry_bytes`] bound would
/// parse into 1.8 GiB. A line count is an upper bound on the paths, and costs one pass over bytes
/// already in memory.
///
/// # Errors
///
/// [`Error::TooManyEntryPaths`] if `text` has more lines than the limit.
fn check_file_list_length(
    path: &Path,
    entry: &EntryName,
    text: &[u8],
    limits: &Limits,
) -> Result<()> {
    let newlines = text.iter().filter(|&&byte| byte == b'\n').count();
    // A last line with no newline is a line too.
    let lines = newlines.saturating_add(usize::from(!text.is_empty() && !text.ends_with(b"\n")));
    if lines > limits.repo_entry_paths {
        return Err(Error::TooManyEntryPaths {
            path: path.to_path_buf(),
            entry: entry.as_str().to_owned(),
            max: limits.repo_entry_paths,
        });
    }
    Ok(())
}

/// Splits `raw_path` into `(directory, member)` if it has exactly two normal components.
///
/// Returns `None` for anything else: extra nesting, a leading `..` or `/`, a single component. The
/// caller turns that into [`SkipReason::UnexpectedShape`].
///
/// [`Path::components`] drops an interior `.` component, so `foo-1.0.0-1/./desc` splits exactly as
/// `foo-1.0.0-1/desc` does. The two spellings denote the same member.
fn two_components_of(raw_path: &Path) -> Option<(&str, &str)> {
    let mut components = raw_path.components();
    let (Some(Component::Normal(dir)), Some(Component::Normal(member)), None) =
        (components.next(), components.next(), components.next())
    else {
        return None;
    };
    Some((dir.to_str()?, member.to_str()?))
}

/// Identifies the compression of `file`, and rewinds it.
fn sniff_file(file: &mut std::fs::File, path: &Path) -> Result<compression::Format> {
    compression::sniff_file(file)
        .map_err(|source| Error::io(path, IoAction::Read, source))?
        .map_err(|format| Error::UnsupportedCompression { path: path.to_path_buf(), format })
}

/// Tells a genuine bound violation apart from an unrelated I/O or tar-format failure.
///
/// `tar` propagates [`BoundedReader`]'s error as an opaque [`std::io::Error`]. So `bounds` is
/// what lets this be reported as [`Error::LimitExceeded`] rather than a generic parse failure.
fn classify_io_error(
    path: &Path,
    source: std::io::Error,
    bounds: &Bounds,
    limits: &Limits,
) -> Error {
    match bounds.tripped() {
        Some(_) => Error::LimitExceeded {
            path: path.to_path_buf(),
            limit: Limit::RepoInflated,
            max: limits.repo_inflated_bytes,
        },
        None => Error::io(path, IoAction::Read, source),
    }
}

#[cfg(test)]
#[expect(
    clippy::unwrap_used,
    clippy::panic,
    clippy::arithmetic_side_effects,
    reason = "a failing assertion in a test should abort it loudly, and a test computes on its own values"
)]
mod tests {
    use std::{io::Write as _, path::PathBuf};

    use super::*;
    use crate::compression::Unsupported;

    fn gzip_tar(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (path, content) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, path, *content).unwrap();
        }
        let tar_bytes = builder.into_inner().unwrap();

        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&tar_bytes).unwrap();
        encoder.finish().unwrap()
    }

    fn write_archive(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    /// As [`gzip_tar`], but writes each member's name into the header field verbatim.
    ///
    /// `tar::Builder::append_data` normalises the path it is given, so it cannot produce a member
    /// named `foo-1.0.0-1/./desc`. That is exactly the shape the duplicate check needs to be tested
    /// against. Writing the name bytes directly is the only way to build one, and mirrors what a
    /// non-Rust archiver could legitimately emit.
    fn gzip_tar_raw(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut tar_bytes = Vec::new();

        for (name, content) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o644);
            header.set_entry_type(tar::EntryType::Regular);
            let name_bytes = name.as_bytes();
            let field = &mut header.as_gnu_mut().unwrap().name;
            field.get_mut(..name_bytes.len()).unwrap().copy_from_slice(name_bytes);
            header.set_cksum();

            tar_bytes.extend_from_slice(header.as_bytes().as_slice());
            tar_bytes.extend_from_slice(content);
            // Every member's data is padded out to a 512-byte block boundary.
            let remainder = content.len() % 512;
            let padding = if remainder == 0 { 0 } else { 512_usize.saturating_sub(remainder) };
            tar_bytes.extend(std::iter::repeat_n(0_u8, padding));
        }
        // Two zero blocks terminate the archive.
        tar_bytes.extend(std::iter::repeat_n(0_u8, 1024));

        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&tar_bytes).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn walks_desc_and_files_members() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = gzip_tar(&[
            ("foo-1.0.0-1/desc", b"%NAME%\nfoo\n"),
            ("foo-1.0.0-1/files", b"%FILES%\nusr/bin/foo\n"),
        ]);
        let path = write_archive(dir.path(), "core.db", &bytes);

        let mut items = Vec::new();
        walk(
            &path,
            &Limits::default(),
            |item| {
                items.push(item);
                Ok(())
            },
            |_| {},
        )
        .unwrap();

        assert_eq!(items.len(), 2);
        assert!(items.iter().any(
            |i| matches!(i, ArchiveItem::Desc { entry, .. } if entry.as_str() == "foo-1.0.0-1")
        ));
        assert!(items.iter().any(
            |i| matches!(i, ArchiveItem::Files { entry, .. } if entry.as_str() == "foo-1.0.0-1")
        ));
    }

    #[test]
    fn skips_a_member_with_the_wrong_shape() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = gzip_tar(&[("foo-1.0.0-1/nested/desc", b"x"), ("stray-file", b"x")]);
        let path = write_archive(dir.path(), "core.db", &bytes);

        let mut skips = Vec::new();
        walk(&path, &Limits::default(), |_| Ok(()), |s| skips.push(s.path)).unwrap();

        assert_eq!(skips.len(), 2, "{skips:?}");
    }

    #[test]
    fn skips_an_entry_with_an_invalid_name() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = gzip_tar(&[("not-a-valid-name/desc", b"x")]);
        let path = write_archive(dir.path(), "core.db", &bytes);

        let mut reasons = Vec::new();
        walk(
            &path,
            &Limits::default(),
            |_| Ok(()),
            |s| reasons.push(matches!(s.reason, SkipReason::InvalidEntryName(_))),
        )
        .unwrap();

        assert_eq!(reasons, [true]);
    }

    /// The reason `TarballReader` cannot be used: this must fail as `LimitExceeded`, not as a
    /// truncated-archive parse error.
    #[test]
    fn refuses_an_archive_exceeding_the_inflated_limit() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = gzip_tar(&[("foo-1.0.0-1/desc", &vec![b'x'; 10_000])]);
        let path = write_archive(dir.path(), "core.db", &bytes);

        let limits = Limits { repo_inflated_bytes: 1024, ..Limits::default() };
        let err = walk(&path, &limits, |_| Ok(()), |_| {}).unwrap_err();

        assert!(
            matches!(&err, Error::LimitExceeded { limit: Limit::RepoInflated, .. }),
            "got {err:?}"
        );
    }

    #[test]
    fn refuses_an_oversized_compressed_archive() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = gzip_tar(&[("foo-1.0.0-1/desc", b"hello")]);
        let path = write_archive(dir.path(), "core.db", &bytes);

        let limits = Limits { repo_compressed_bytes: 4, ..Limits::default() };
        let err = walk(&path, &limits, |_| Ok(()), |_| {}).unwrap_err();

        assert!(
            matches!(&err, Error::LimitExceeded { limit: Limit::RepoCompressed, .. }),
            "got {err:?}"
        );
    }

    #[test]
    fn refuses_an_oversized_member() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = gzip_tar(&[("foo-1.0.0-1/desc", &vec![b'x'; 1024])]);
        let path = write_archive(dir.path(), "core.db", &bytes);

        let limits = Limits { desc_bytes: 16, ..Limits::default() };
        let err = walk(&path, &limits, |_| Ok(()), |_| {}).unwrap_err();

        assert!(matches!(&err, Error::LimitExceeded { limit: Limit::Desc, .. }), "got {err:?}");
    }

    /// An archive of one extension header of `kind` holding `body`, then the member `member`
    /// with `content`.
    fn gzip_tar_with_extension(
        kind: tar::EntryType,
        body: &[u8],
        member: &str,
        content: &[u8],
    ) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(kind);
        header.set_path("././@LongLink").unwrap();
        header.set_size(body.len() as u64);
        header.set_cksum();
        builder.append(&header, body).unwrap();
        let mut header = tar::Header::new_gnu();
        header.set_path(member).unwrap();
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append(&header, content).unwrap();

        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&builder.into_inner().unwrap()).unwrap();
        encoder.finish().unwrap()
    }

    /// One PAX record, `<length> <key>=<value>` and a line feed, where the length counts itself.
    fn pax_record(key: &str, value: &str) -> Vec<u8> {
        let rest = format!(" {key}={value}\n");
        let mut length = rest.len();
        while length != rest.len() + length.to_string().len() {
            length = rest.len() + length.to_string().len();
        }
        format!("{length}{rest}").into_bytes()
    }

    /// The members a walk of `path` accepts, as `(entry, member, text)`, and the paths it skips.
    fn walked(path: &Path, limits: &Limits) -> (Vec<(String, &'static str, String)>, Vec<String>) {
        let (mut items, mut skipped) = (Vec::new(), Vec::new());
        walk(
            path,
            limits,
            |item| {
                items.push(match item {
                    ArchiveItem::Desc { entry, text } => {
                        (entry.as_str().to_owned(), "desc", text.unwrap())
                    }
                    ArchiveItem::Files { entry, text } => {
                        (entry.as_str().to_owned(), "files", text.unwrap())
                    }
                });
                Ok(())
            },
            |skip| skipped.push(skip.path),
        )
        .unwrap();
        (items, skipped)
    }

    /// `tar` reads an extension header whole before the member it describes, so the member
    /// bound never sees it. A header over its own bound is refused by the size it declares,
    /// in each of the three walks that read one.
    #[test]
    fn refuses_an_oversized_extension_header_before_it_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let limits = Limits { repo_extension_bytes: 64, ..Limits::default() };
        let refused = |error: &Error| {
            matches!(error, Error::LimitExceeded { limit: Limit::RepoExtension, max: 64, .. })
        };

        for kind in [tar::EntryType::GNULongName, tar::EntryType::XHeader] {
            let bytes = gzip_tar_with_extension(kind, &[b'a'; 4096], "foo-1.0.0-1/files", b"x");
            let path = write_archive(dir.path(), "core.files", &bytes);

            let error = walk(&path, &limits, |_| Ok(()), |_| {}).unwrap_err();
            assert!(refused(&error), "{kind:?}: got {error:?}");
            let foo = name("foo");
            let wanted = HashSet::from([&foo]);
            let error = walk_matching(&path, &limits, &wanted, |_, _| Ok(())).unwrap_err();
            assert!(refused(&error), "{kind:?}: got {error:?}");
            // This walk reads no body, so an extension header costs it nothing.
            assert_eq!(newest_member_time(&path, &limits).unwrap(), None);
        }
    }

    /// A GNU long name and a PAX `path` record still give the next member its path, and only
    /// that member.
    #[test]
    fn an_extension_header_within_the_bound_names_the_next_member() {
        let dir = tempfile::tempdir().unwrap();
        let long = format!("{}-1.0.0-1", "n".repeat(180));
        let member = format!("{long}/desc");

        let mut gnu_name = member.clone().into_bytes();
        gnu_name.push(0);
        let cases = [
            (tar::EntryType::GNULongName, gnu_name),
            (tar::EntryType::XHeader, pax_record("path", &member)),
        ];
        for (kind, body) in cases {
            let mut bytes = gzip_tar_with_extension(kind, &body, "short-1.0.0-1/desc", b"long");
            // One more member, with no extension header of its own: the walk must give it the
            // path of its own header, not the long one again.
            bytes = {
                let mut tar_bytes = Vec::new();
                flate2::read::GzDecoder::new(bytes.as_slice()).read_to_end(&mut tar_bytes).unwrap();
                tar_bytes.truncate(tar_bytes.len() - 1024);
                let mut builder = tar::Builder::new(tar_bytes);
                let mut header = tar::Header::new_gnu();
                header.set_size(5);
                header.set_mode(0o644);
                header.set_cksum();
                builder.append_data(&mut header, "bar-1.0.0-1/desc", &b"plain"[..]).unwrap();
                let mut encoder =
                    flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
                encoder.write_all(&builder.into_inner().unwrap()).unwrap();
                encoder.finish().unwrap()
            };
            let path = write_archive(dir.path(), "core.db", &bytes);

            let (items, skipped) = walked(&path, &Limits::default());

            assert!(skipped.is_empty(), "{kind:?}: {skipped:?}");
            assert_eq!(
                items,
                [
                    (long.clone(), "desc", "long".to_owned()),
                    ("bar-1.0.0-1".to_owned(), "desc", "plain".to_owned()),
                ],
                "{kind:?}"
            );
        }
    }

    /// A diagnostic stays with the open database, so it keeps the start of a refused path only.
    #[test]
    fn a_refused_member_is_reported_by_the_start_of_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let mut long_name = vec![b'a'; 8192];
        long_name.push(0);
        let bytes = gzip_tar_with_extension(
            tar::EntryType::GNULongName,
            &long_name,
            "x-1.0.0-1/desc",
            b"x",
        );
        let path = write_archive(dir.path(), "core.db", &bytes);

        let (items, skipped) = walked(&path, &Limits::default());

        assert!(items.is_empty());
        let [reported] = skipped.as_slice() else { panic!("got {skipped:?}") };
        assert_eq!(reported.chars().count(), REPORTED_PATH_CHARS + 1);
        assert!(reported.ends_with('…'));
        assert_eq!(reported_path(Path::new("foo-1.0.0-1/other")), "foo-1.0.0-1/other");
    }

    #[test]
    fn rejects_a_file_with_an_unrecognised_header() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_archive(dir.path(), "core.db", b"not an archive at all");

        let err = walk(&path, &Limits::default(), |_| Ok(()), |_| {}).unwrap_err();
        assert!(
            matches!(err, Error::UnsupportedCompression { format: Unsupported::Unrecognized, .. }),
            "got {err:?}"
        );
    }

    /// bzip2 and lz4 are refused by name, before any decoder runs, so the rest of the file
    /// need not be a valid stream.
    #[test]
    fn a_bzip2_or_lz4_archive_is_refused_and_named() {
        let dir = tempfile::tempdir().unwrap();
        for (magic, expected) in [
            (b"BZh9".as_slice(), Unsupported::Bzip2),
            (&[0x04, 0x22, 0x4d, 0x18][..], Unsupported::Lz4),
        ] {
            let path = write_archive(dir.path(), "core.db", magic);
            let err = walk(&path, &Limits::default(), |_| Ok(()), |_| {}).unwrap_err();
            assert!(
                matches!(err, Error::UnsupportedCompression { format, .. } if format == expected),
                "got {err:?}"
            );
        }
    }

    #[test]
    fn a_duplicate_member_path_keeps_the_first_and_signals_it() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = gzip_tar(&[("foo-1.0.0-1/desc", b"first"), ("foo-1.0.0-1/desc", b"second")]);
        let path = write_archive(dir.path(), "core.db", &bytes);

        let mut texts = Vec::new();
        let mut duplicate_skips = 0;
        walk(
            &path,
            &Limits::default(),
            |item| {
                if let ArchiveItem::Desc { text, .. } = item {
                    texts.push(text.unwrap());
                }
                Ok(())
            },
            |s| {
                if matches!(s.reason, SkipReason::Duplicate) {
                    duplicate_skips += 1;
                }
            },
        )
        .unwrap();

        assert_eq!(texts, ["first"]);
        assert_eq!(duplicate_skips, 1);
    }

    /// The duplicate check keys on the parsed identity, not the raw path. So a second spelling of
    /// the same member is caught, rather than silently accepted as a new one.
    /// `Path::components` normalises the interior `.` away, so both paths denote
    /// `foo-1.0.0-1/desc`.
    #[test]
    fn a_differently_spelled_path_for_the_same_member_is_still_a_duplicate() {
        let dir = tempfile::tempdir().unwrap();
        let bytes =
            gzip_tar_raw(&[("foo-1.0.0-1/desc", b"first"), ("foo-1.0.0-1/./desc", b"second")]);
        let path = write_archive(dir.path(), "core.db", &bytes);

        let mut texts = Vec::new();
        let mut duplicate_skips = 0;
        walk(
            &path,
            &Limits::default(),
            |item| {
                if let ArchiveItem::Desc { text, .. } = item {
                    texts.push(text.unwrap());
                }
                Ok(())
            },
            |s| {
                if matches!(s.reason, SkipReason::Duplicate) {
                    duplicate_skips += 1;
                }
            },
        )
        .unwrap();

        assert_eq!(texts, ["first"], "only the first spelling may be read");
        assert_eq!(duplicate_skips, 1, "the second spelling must be reported as a duplicate");
    }

    #[test]
    fn directory_members_are_skipped_without_a_diagnostic() {
        let dir = tempfile::tempdir().unwrap();
        let mut builder = tar::Builder::new(Vec::new());
        builder.append_dir("foo-1.0.0-1", dir.path()).unwrap();
        let tar_bytes = builder.into_inner().unwrap();
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&tar_bytes).unwrap();
        let bytes = encoder.finish().unwrap();
        let path = write_archive(dir.path(), "core.db", &bytes);

        let mut skips = 0;
        walk(&path, &Limits::default(), |_| Ok(()), |_| skips += 1).unwrap();
        assert_eq!(skips, 0);
    }

    fn name(s: &str) -> Name {
        use std::str::FromStr as _;
        Name::from_str(s).unwrap()
    }

    #[test]
    fn walk_matching_never_opens_the_archive_when_nothing_is_wanted() {
        let path = Path::new("/nonexistent/does-not-matter.files");
        let wanted = HashSet::new();

        walk_matching(path, &Limits::default(), &wanted, |_, _| Ok(())).unwrap();
    }

    #[test]
    fn walk_matching_only_reports_files_members_of_wanted_packages() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = gzip_tar(&[
            ("foo-1.0.0-1/desc", b"not a files member"),
            ("foo-1.0.0-1/files", b"%FILES%\nusr/bin/foo\n"),
            ("bar-1.0.0-1/files", b"%FILES%\nusr/bin/bar\n"),
        ]);
        let path = write_archive(dir.path(), "core.files", &bytes);

        let foo = name("foo");
        let wanted: HashSet<&Name> = std::iter::once(&foo).collect();

        let mut found = Vec::new();
        walk_matching(&path, &Limits::default(), &wanted, |entry, text| {
            found.push((entry.as_str().to_owned(), text.unwrap()));
            Ok(())
        })
        .unwrap();

        assert_eq!(found, [("foo-1.0.0-1".to_owned(), "%FILES%\nusr/bin/foo\n".to_owned())]);
    }

    /// A wanted member cut by the end of the file is an error, not a shorter file list. The walk
    /// stops after its last wanted member, so it never reads the header that would fail.
    #[test]
    fn walk_matching_refuses_a_wanted_member_cut_by_the_end_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let list = format!("%FILES%\n{}", "usr/bin/foo\n".repeat(200));
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(list.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, "foo-1.0.0-1/files", list.as_bytes()).unwrap();
        let bytes = builder.into_inner().unwrap();
        let path = write_archive(dir.path(), "core.files", bytes.get(..1500).unwrap());

        let foo = name("foo");
        let wanted: HashSet<&Name> = std::iter::once(&foo).collect();
        let mut found = Vec::new();
        let outcome = walk_matching(&path, &Limits::default(), &wanted, |entry, text| {
            found.push((entry, text));
            Ok(())
        });

        assert!(outcome.is_err(), "a cut member was read as {found:?}");
        assert!(found.is_empty());
    }

    #[test]
    fn walk_matching_finds_nothing_for_a_name_absent_from_the_archive() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = gzip_tar(&[("foo-1.0.0-1/files", b"%FILES%\nusr/bin/foo\n")]);
        let path = write_archive(dir.path(), "core.files", &bytes);

        let absent = name("absent");
        let wanted: HashSet<&Name> = std::iter::once(&absent).collect();

        let mut found = Vec::new();
        walk_matching(&path, &Limits::default(), &wanted, |entry, text| {
            found.push((entry, text));
            Ok(())
        })
        .unwrap();

        assert!(found.is_empty());
    }

    /// The property the whole function exists for. Once every wanted name has been seen, the rest
    /// of the archive is never decompressed at all. The proof is a limit that a full walk of the
    /// same archive genuinely cannot satisfy, but a stopped-early walk can.
    #[test]
    fn walk_matching_stops_decompressing_once_every_wanted_name_is_found() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = gzip_tar(&[
            ("foo-1.0.0-1/files", b"%FILES%\nusr/bin/foo\n"),
            ("bar-1.0.0-1/files", vec![b'x'; 200_000].as_slice()),
        ]);
        let path = write_archive(dir.path(), "core.files", &bytes);

        let limits = Limits { repo_inflated_bytes: 4096, ..Limits::default() };

        let foo = name("foo");
        let wanted: HashSet<&Name> = std::iter::once(&foo).collect();

        let mut found = Vec::new();
        walk_matching(&path, &limits, &wanted, |entry, text| {
            found.push((entry.as_str().to_owned(), text.unwrap()));
            Ok(())
        })
        .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found.first().map(|(name, _)| name.as_str()), Some("foo-1.0.0-1"));

        // Sanity check the premise. This archive and limit cannot be walked in full without
        // tripping the limit. So the success above is proof of stopping early, not of `bar`'s
        // entry merely fitting anyway.
        let err = walk(&path, &limits, |_| Ok(()), |_| {}).unwrap_err();
        assert!(
            matches!(&err, Error::LimitExceeded { limit: Limit::RepoInflated, .. }),
            "got {err:?}"
        );
    }
}
