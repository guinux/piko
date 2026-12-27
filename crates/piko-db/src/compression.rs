//! The compression formats piko decodes: gzip, zstd, xz, and none.
//!
//! This is the one decoder for every archive piko reads, repository databases and package
//! files alike, and [`BoundedReader`], the bound both put on what comes out of it.
//!
//! # Three formats, deliberately
//!
//! The [alpm-repo-db] spec allows nine compression suffixes, and says handling them is
//! "specific to the package repository management tool". Arch publishes its databases in
//! gzip and its packages in zstd, and published its packages in xz before 2020. piko decodes
//! those three and refuses the rest, bzip2 included. Each decoder reads bytes a mirror chose,
//! before any signature check when the policy asks for none. So each format kept is attack
//! surface kept.
//!
//! The xz decoder is `lzma-rust2`, built without its `optimization` feature, so it holds no
//! unsafe code and no C code. gzip is Rust too. zstd is the one C decoder.
//!
//! No kept format lets a header decide an allocation. gzip decodes in a fixed window.
//! zstd's window is capped at `ZSTD_WINDOW_LOG_MAX`, and xz's dictionary at
//! [`XZ_MEMORY_MAX_KIB`], set here explicitly rather than left to each library's default.
//! liblzma's default, and `lzma-rust2`'s, is no limit: an xz block header can declare a
//! dictionary of up to 4 GiB.
//!
//! # Content decides, the name refuses early
//!
//! `sniff` reads magic bytes. It is what decides how an archive is decoded, because a
//! repository database is named `core.db`, which says nothing about its compression.
//! [`from_extension`] reads a package file name instead, for one purpose only: to refuse a
//! package before it is downloaded, when its `%FILENAME%` already declares a format piko
//! would refuse after.
//!
//! [alpm-repo-db]: https://alpm.archlinux.page/specifications/alpm-repo-db.7.html

use std::fmt;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek as _};
use std::sync::{
    Arc,
    atomic::{AtomicU8, AtomicU64, Ordering},
};

use alpm_types::CompressionAlgorithmFileExtension;

/// How many leading bytes `sniff` needs to see every format it knows.
///
/// The widest test is the `ustar` tag at offset 257 that marks an uncompressed tar.
pub(crate) const HEADER_LEN: usize = 262;

/// The largest zstd window the decoder accepts, as a base-2 logarithm: 128 MiB.
///
/// This is `ZSTD_WINDOWLOG_LIMIT_DEFAULT`, the value zstd applies when a caller sets none.
/// Every preset up to `--ultra -22`, and `--long` at its default of 27, fit. So the bound
/// refuses no archive `makepkg` or `repo-add` writes unless told `--long=28` or more. A frame
/// that declares a larger window is refused before the window is allocated.
#[doc(hidden)]
pub const ZSTD_WINDOW_LOG_MAX: u32 = 27;

/// The most memory the xz decoder may use, in KiB: 129 MiB.
///
/// This admits a dictionary of 128 MiB, the bound zstd's window has, plus the decoder's fixed
/// state of about 100 KiB. Every xz preset fits: `xz -9` writes a 64 MiB dictionary. An xz block
/// that declares a larger dictionary is refused before the dictionary is allocated.
#[doc(hidden)]
pub const XZ_MEMORY_MAX_KIB: u32 = 129 * 1024;

/// A compression format piko decodes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Format {
    /// gzip, as Arch's repository databases are published.
    Gzip,
    /// zstd, as Arch's packages are published.
    Zstd,
    /// xz, as Arch's packages were published before 2020.
    Xz,
    /// A tar archive with no compression.
    Uncompressed,
}

/// A compression format piko does not decode.
///
/// The named variants are the formats the [alpm-repo-db] spec lists that piko refuses. They
/// exist so a refusal names what it refused.
///
/// [alpm-repo-db]: https://alpm.archlinux.page/specifications/alpm-repo-db.7.html
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Unsupported {
    /// bzip2 (`.bz2`).
    Bzip2,
    /// Adaptive Lempel-Ziv coding, the `compress` command (`.Z`).
    Compress,
    /// lrzip (`.lrz`).
    Lrzip,
    /// lz4 (`.lz4`).
    Lz4,
    /// lzip (`.lz`).
    Lzip,
    /// lzop (`.lzo`).
    Lzop,
    /// Bytes that match no format piko knows, compressed or not.
    Unrecognized,
}

impl fmt::Display for Unsupported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Bzip2 => "bzip2 compression",
            Self::Compress => "compress (.Z) compression",
            Self::Lrzip => "lrzip compression",
            Self::Lz4 => "lz4 compression",
            Self::Lzip => "lzip compression",
            Self::Lzop => "lzop compression",
            Self::Unrecognized => "an unrecognized format",
        })
    }
}

/// Identifies a compression format from an archive's leading bytes.
///
/// `header` is at most `HEADER_LEN` bytes; a shorter one is a short file, and matches only
/// the formats whose magic fits in it.
///
/// # Errors
///
/// [`Unsupported`], naming the format when its magic is one piko knows and refuses.
pub(crate) fn sniff(header: &[u8]) -> Result<Format, Unsupported> {
    const REFUSED: [(&[u8], Unsupported); 6] = [
        (&[0x42, 0x5a, 0x68], Unsupported::Bzip2),
        (&[0x1f, 0x9d], Unsupported::Compress),
        (b"LRZI", Unsupported::Lrzip),
        (&[0x04, 0x22, 0x4d, 0x18], Unsupported::Lz4),
        (b"LZIP", Unsupported::Lzip),
        (&[0x89, 0x4c, 0x5a, 0x4f, 0x00, 0x0d, 0x0a, 0x1a, 0x0a], Unsupported::Lzop),
    ];

    if header.starts_with(&[0x1f, 0x8b]) {
        Ok(Format::Gzip)
    } else if header.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        Ok(Format::Zstd)
    } else if header.starts_with(&[0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00]) {
        Ok(Format::Xz)
    } else if header.get(257..262) == Some(b"ustar".as_slice()) {
        Ok(Format::Uncompressed)
    } else {
        Err(REFUSED
            .iter()
            .find(|(magic, _)| header.starts_with(magic))
            .map_or(Unsupported::Unrecognized, |&(_, refused)| refused))
    }
}

/// Reads the first `HEADER_LEN` bytes of `file`, identifies its format, and rewinds it.
///
/// # Errors
///
/// The outer [`std::io::Error`] if the read or the rewind fails. The inner [`Unsupported`] as
/// `sniff`.
pub fn sniff_file(file: &mut File) -> std::io::Result<Result<Format, Unsupported>> {
    let mut header = [0_u8; HEADER_LEN];
    let mut read = 0;
    // A single `read` may return fewer bytes than the file holds.
    while let Some(rest) = header.get_mut(read..).filter(|rest| !rest.is_empty()) {
        match file.read(rest)? {
            0 => break,
            count => read = read.saturating_add(count),
        }
    }
    file.rewind()?;
    Ok(sniff(header.get(..read).unwrap_or_default()))
}

/// The format a package file name's compression suffix declares.
///
/// `None` is a name with no suffix, a `.pkg.tar`. This reads a name, not the bytes, so it is
/// only fit to refuse early: `sniff` still decides how the file is decoded.
///
/// # Errors
///
/// [`Unsupported`] naming the refused format.
pub const fn from_extension(
    extension: Option<CompressionAlgorithmFileExtension>,
) -> Result<Format, Unsupported> {
    match extension {
        None => Ok(Format::Uncompressed),
        Some(CompressionAlgorithmFileExtension::Gzip) => Ok(Format::Gzip),
        Some(CompressionAlgorithmFileExtension::Zstd) => Ok(Format::Zstd),
        Some(CompressionAlgorithmFileExtension::Xz) => Ok(Format::Xz),
        Some(CompressionAlgorithmFileExtension::Bzip2) => Err(Unsupported::Bzip2),
        Some(CompressionAlgorithmFileExtension::Compress) => Err(Unsupported::Compress),
        Some(CompressionAlgorithmFileExtension::Lrzip) => Err(Unsupported::Lrzip),
        Some(CompressionAlgorithmFileExtension::Lz4) => Err(Unsupported::Lz4),
        Some(CompressionAlgorithmFileExtension::Lzip) => Err(Unsupported::Lzip),
        Some(CompressionAlgorithmFileExtension::Lzop) => Err(Unsupported::Lzop),
    }
}

/// The decompressed stream of one archive file.
///
/// It bounds nothing but the zstd window and the xz dictionary. The caller wraps it in its own
/// counting reader.
///
/// # Decoded ahead, on a thread of its own
///
/// [`Decoder::ahead`] decodes a compressed stream on a second thread, while the caller works on
/// what came before: extraction writes files, and a repository walk parses entries. The two
/// overlap. The commit of an upgrade of 100 real packages (734 MB compressed) took 10.0 s
/// instead of 11.8 s this way, and the open of `extra.db` took 185 ms instead of 248 ms.
///
/// [`Decoder::new`] reads on the caller's thread. It is for a reader that does little with the
/// bytes, or stops early: a thread gains it nothing, and costs a thread and a copy. The archive
/// reads at `verify` are that case. They run four at a time already, and with a thread each they
/// took about 0.4 s longer for 100 packages. A walk that stops at `.PKGINFO` would also decode
/// several chunks that nobody reads.
///
/// The thread stays at most `AHEAD_CHUNKS` chunks of `CHUNK_BYTES` ahead of the reader,
/// plus the chunk it fills. So the memory it holds is fixed. It can also decode that much past
/// the bound of the caller's counting reader before the caller refuses the stream. That excess
/// is a constant, whatever the archive declares. The thread stops at its next chunk when the
/// reader is dropped, and at the end of the stream or at its first error. It sends the bytes
/// decoded before an error first, so the reader gets what a direct read gets, in the same order.
///
/// An uncompressed tar is always read directly, since there is nothing to decode. A compressed
/// one is read directly too when no thread can be started.
pub struct Decoder(Source);

/// How many decoded chunks the thread keeps ready ahead of the reader.
pub(crate) const AHEAD_CHUNKS: usize = 4;

/// The size of one decoded chunk.
pub(crate) const CHUNK_BYTES: usize = 1 << 20;

/// Where [`Decoder`]'s bytes come from.
enum Source {
    /// Read on the caller's thread.
    Direct(Inner),
    /// Decoded ahead on another thread.
    Ahead(Ahead),
}

/// The reading end of a decoding thread.
struct Ahead {
    format: Format,
    chunks: std::sync::mpsc::Receiver<std::io::Result<Vec<u8>>>,
    current: Vec<u8>,
    position: usize,
    state: AheadState,
}

/// Whether an [`Ahead`] stream can still yield bytes.
#[derive(Clone, Copy, Eq, PartialEq)]
enum AheadState {
    Open,
    Ended,
    Failed,
}

/// The decoder for each [`Format`].
///
/// Each reads the whole file: every member of a gzip file, every frame of a zstd file, and every
/// stream of an xz file. A `tar` that ends early between two entries is not an error, so a decoder
/// that stopped after the first one would hide the packages of the others.
enum Inner {
    Gzip(GzipMembers<BufReader<File>>),
    Zstd(zstd::stream::read::Decoder<'static, BufReader<File>>),
    /// Boxed: the reader holds a 4 KiB buffer, and would make every other variant as large.
    Xz(Box<lzma_rust2::XzReader<BufReader<File>>>),
    Uncompressed(BufReader<File>),
}

/// The two bytes that start a gzip member.
const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];

/// Decodes each member of a gzip file, one after the other.
///
/// What follows a member and does not start another one is ignored, as libarchive ignores it
/// (`archive_read_support_filter_gzip.c`) and as `gzip -d` does with a warning.
/// `flate2::bufread::MultiGzDecoder` refuses it, and with it a file padded with zeros.
pub(crate) struct GzipMembers<R> {
    /// `None` after the last member.
    member: Option<flate2::bufread::GzDecoder<Rejoined<R>>>,
}

/// A reader with the bytes that were read ahead of it put back.
type Rejoined<R> = std::io::Chain<std::io::Cursor<Vec<u8>>, R>;

impl<R: BufRead> GzipMembers<R> {
    pub(crate) fn new(reader: R) -> Self {
        Self { member: Some(Self::open(Vec::new(), reader)) }
    }

    fn open(ahead: Vec<u8>, reader: R) -> flate2::bufread::GzDecoder<Rejoined<R>> {
        flate2::bufread::GzDecoder::new(std::io::Cursor::new(ahead).chain(reader))
    }
}

impl<R: BufRead> Read for GzipMembers<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        while let Some(member) = &mut self.member {
            let count = member.read(buf)?;
            if count > 0 {
                return Ok(count);
            }
            let Some(mut rest) = self.member.take().map(|member| member.into_inner()) else {
                break;
            };
            let mut ahead = Vec::new();
            rest.by_ref().take(GZIP_MAGIC.len() as u64).read_to_end(&mut ahead)?;
            if ahead == GZIP_MAGIC {
                // The bytes put back before this member are all read, so only the file remains.
                let (_, reader) = rest.into_inner();
                self.member = Some(Self::open(ahead, reader));
            }
        }
        Ok(0)
    }
}

impl Inner {
    fn new(file: File, format: Format) -> std::io::Result<Self> {
        Ok(match format {
            Format::Gzip => Self::Gzip(GzipMembers::new(BufReader::new(file))),
            Format::Zstd => {
                let mut decoder = zstd::stream::read::Decoder::new(file)?;
                decoder.window_log_max(ZSTD_WINDOW_LOG_MAX)?;
                Self::Zstd(decoder)
            }
            Format::Xz => Self::Xz(Box::new(lzma_rust2::XzReader::new_mem_limit(
                BufReader::new(file),
                true,
                XZ_MEMORY_MAX_KIB,
            ))),
            Format::Uncompressed => Self::Uncompressed(BufReader::new(file)),
        })
    }

    const fn format(&self) -> Format {
        match self {
            Self::Gzip(_) => Format::Gzip,
            Self::Zstd(_) => Format::Zstd,
            Self::Xz(_) => Format::Xz,
            Self::Uncompressed(_) => Format::Uncompressed,
        }
    }
}

impl Read for Inner {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Gzip(inner) => inner.read(buf),
            Self::Zstd(inner) => inner.read(buf),
            Self::Xz(inner) => inner.read(buf),
            Self::Uncompressed(inner) => inner.read(buf),
        }
    }
}

impl Decoder {
    /// Decodes `file`, which [`sniff_file`] identified as `format`, on the caller's thread.
    ///
    /// # Errors
    ///
    /// Only zstd's decoder can fail to be created, when its context cannot be allocated or
    /// the window bound cannot be set.
    pub fn new(file: File, format: Format) -> std::io::Result<Self> {
        Inner::new(file, format).map(|inner| Self(Source::Direct(inner)))
    }

    /// Decodes `file`, which [`sniff_file`] identified as `format`, on a thread of its own.
    ///
    /// See the type's documentation for when this pays, and what it bounds.
    ///
    /// # Errors
    ///
    /// As [`Decoder::new`].
    pub fn ahead(file: File, format: Format) -> std::io::Result<Self> {
        let inner = Inner::new(file, format)?;
        Ok(Self(match inner {
            Inner::Uncompressed(_) => Source::Direct(inner),
            Inner::Gzip(_) | Inner::Zstd(_) | Inner::Xz(_) => Ahead::start(inner),
        }))
    }
}

impl Ahead {
    /// Starts a thread that decodes `inner`, or reads it directly when no thread starts.
    fn start(inner: Inner) -> Source {
        let format = inner.format();
        let (sender, chunks) = std::sync::mpsc::sync_channel(AHEAD_CHUNKS);
        // The decoder goes to the thread only once the thread runs. So a spawn that fails
        // leaves it here, to be read directly.
        let (handover, received) = std::sync::mpsc::channel::<Inner>();
        let started = std::thread::Builder::new().name("piko-decode".to_owned()).spawn(move || {
            if let Ok(inner) = received.recv() {
                Self::produce(inner, &sender);
            }
        });
        if started.is_err() {
            return Source::Direct(inner);
        }
        match handover.send(inner) {
            Ok(()) => Source::Ahead(Self {
                format,
                chunks,
                current: Vec::new(),
                position: 0,
                state: AheadState::Open,
            }),
            Err(returned) => Source::Direct(returned.0),
        }
    }

    /// Decodes `inner` into chunks until the stream ends, fails, or the reader is gone.
    ///
    /// An empty chunk marks the end of the stream.
    fn produce(mut inner: Inner, sender: &std::sync::mpsc::SyncSender<std::io::Result<Vec<u8>>>) {
        loop {
            let mut chunk = vec![0_u8; CHUNK_BYTES];
            let mut filled = 0_usize;
            let failure = loop {
                let Some(rest) = chunk.get_mut(filled..).filter(|rest| !rest.is_empty()) else {
                    break None;
                };
                match inner.read(rest) {
                    Ok(0) => break None,
                    Ok(count) => filled = filled.saturating_add(count),
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(error) => break Some(error),
                }
            };
            chunk.truncate(filled);
            let ended = chunk.is_empty();
            if (!ended || failure.is_none()) && sender.send(Ok(chunk)).is_err() {
                return;
            }
            if let Some(error) = failure {
                let _ = sender.send(Err(error));
                return;
            }
            if ended {
                return;
            }
        }
    }
}

impl Read for Ahead {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            let available = self.current.get(self.position..).unwrap_or_default();
            if !available.is_empty() {
                let count = available.len().min(buf.len());
                if let (Some(to), Some(from)) = (buf.get_mut(..count), available.get(..count)) {
                    to.copy_from_slice(from);
                }
                self.position = self.position.saturating_add(count);
                return Ok(count);
            }
            match self.state {
                AheadState::Open => {}
                AheadState::Ended => return Ok(0),
                AheadState::Failed => {
                    return Err(std::io::Error::other("the archive stream already failed"));
                }
            }
            match self.chunks.recv() {
                Ok(Ok(chunk)) if chunk.is_empty() => self.state = AheadState::Ended,
                Ok(Ok(chunk)) => {
                    self.current = chunk;
                    self.position = 0;
                }
                Ok(Err(error)) => {
                    self.state = AheadState::Failed;
                    return Err(error);
                }
                // The thread stopped without an end or an error: it panicked.
                Err(_) => {
                    self.state = AheadState::Failed;
                    return Err(std::io::Error::other("the decoding thread stopped"));
                }
            }
        }
    }
}

impl Read for Decoder {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match &mut self.0 {
            Source::Direct(inner) => inner.read(buf),
            Source::Ahead(ahead) => ahead.read(buf),
        }
    }
}

impl fmt::Debug for Decoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (format, ahead) = match &self.0 {
            Source::Direct(inner) => (inner.format(), false),
            Source::Ahead(ahead) => (ahead.format, true),
        };
        f.debug_struct("Decoder").field("format", &format).field("ahead", &ahead).finish()
    }
}

/// Which bound a [`BoundedReader`] refused a read on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Overrun {
    /// More bytes than the reader's fixed limit.
    Limit,
    /// More bytes than the declared bound in force.
    Declared,
}

/// The state a [`BoundedReader`] shares with the walk that drives it.
///
/// `tar` returns a reader's error as an opaque [`std::io::Error`], so the walk reads here which
/// bound tripped, to report a limit rather than a read failure.
#[derive(Debug)]
pub struct Bounds {
    /// The declared bound in force. The walk can raise it as it reads.
    declared: AtomicU64,
    /// [`Bounds::CLEAR`], or the [`Overrun`] a read was refused on.
    tripped: AtomicU8,
}

impl Bounds {
    const CLEAR: u8 = 0;
    const LIMIT: u8 = 1;
    const DECLARED: u8 = 2;

    /// Bounds with `declared` as the declared bound in force. `u64::MAX` declares nothing.
    #[must_use]
    pub fn new(declared: u64) -> Arc<Self> {
        Arc::new(Self { declared: AtomicU64::new(declared), tripped: AtomicU8::new(Self::CLEAR) })
    }

    /// Sets the declared bound in force.
    pub fn set_declared(&self, declared: u64) {
        self.declared.store(declared, Ordering::Relaxed);
    }

    /// The declared bound in force.
    #[must_use]
    pub fn declared(&self) -> u64 {
        self.declared.load(Ordering::Relaxed)
    }

    /// The bound a read was refused on, if one was.
    #[must_use]
    pub fn tripped(&self) -> Option<Overrun> {
        match self.tripped.load(Ordering::Relaxed) {
            Self::LIMIT => Some(Overrun::Limit),
            Self::DECLARED => Some(Overrun::Declared),
            _ => None,
        }
    }
}

/// A reader that refuses to yield more than `limit` bytes in total, or more than the declared bound
/// its [`Bounds`] holds.
///
/// A compressed archive can inflate to arbitrarily more than its own size. Without this, a few
/// kilobytes on disk can exhaust memory or fill a filesystem.
#[derive(Debug)]
pub struct BoundedReader<R> {
    inner: R,
    limit: u64,
    read_so_far: u64,
    bounds: Arc<Bounds>,
}

impl<R> BoundedReader<R> {
    /// Bounds `inner` to `limit` bytes and to the declared bound in `bounds`.
    pub const fn new(inner: R, limit: u64, bounds: Arc<Bounds>) -> Self {
        Self { inner, limit, read_so_far: 0, bounds }
    }
}

impl<R: Read> Read for BoundedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buf)?;
        self.read_so_far = self.read_so_far.saturating_add(u64::try_from(read).unwrap_or(u64::MAX));
        let tripped = if self.read_so_far > self.limit {
            Bounds::LIMIT
        } else if self.read_so_far > self.bounds.declared() {
            Bounds::DECLARED
        } else {
            return Ok(read);
        };
        self.bounds.tripped.store(tripped, Ordering::Relaxed);
        Err(std::io::Error::other("decompressed size limit exceeded"))
    }
}

#[cfg(test)]
#[expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "test code; a panic is the failure report"
)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_the_three_decoded_formats_and_a_bare_tar() {
        assert_eq!(sniff(&[0x1f, 0x8b, 0x08]), Ok(Format::Gzip));
        assert_eq!(sniff(&[0x28, 0xb5, 0x2f, 0xfd]), Ok(Format::Zstd));
        assert_eq!(sniff(&[0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00]), Ok(Format::Xz));
        let mut tar = [0_u8; HEADER_LEN];
        tar.get_mut(257..262).unwrap().copy_from_slice(b"ustar");
        assert_eq!(sniff(&tar), Ok(Format::Uncompressed));
    }

    #[test]
    fn a_refused_format_is_named() {
        assert_eq!(sniff(b"BZh9"), Err(Unsupported::Bzip2));
        assert_eq!(sniff(&[0x1f, 0x9d, 0x90]), Err(Unsupported::Compress));
        assert_eq!(sniff(&[0x04, 0x22, 0x4d, 0x18]), Err(Unsupported::Lz4));
        assert_eq!(sniff(b"LZIP\x01"), Err(Unsupported::Lzip));
        assert_eq!(sniff(b"LRZI\x00"), Err(Unsupported::Lrzip));
        assert_eq!(
            sniff(&[0x89, 0x4c, 0x5a, 0x4f, 0x00, 0x0d, 0x0a, 0x1a, 0x0a]),
            Err(Unsupported::Lzop)
        );
        assert_eq!(sniff(b"not an archive"), Err(Unsupported::Unrecognized));
        assert_eq!(sniff(&[]), Err(Unsupported::Unrecognized));
    }

    #[test]
    fn a_file_name_suffix_maps_to_the_same_verdicts() {
        use CompressionAlgorithmFileExtension as Ext;
        assert_eq!(from_extension(None), Ok(Format::Uncompressed));
        assert_eq!(from_extension(Some(Ext::Gzip)), Ok(Format::Gzip));
        assert_eq!(from_extension(Some(Ext::Zstd)), Ok(Format::Zstd));
        assert_eq!(from_extension(Some(Ext::Xz)), Ok(Format::Xz));
        assert_eq!(from_extension(Some(Ext::Bzip2)), Err(Unsupported::Bzip2));
    }

    /// Bytes that do not repeat within a chunk, so both formats have work to do.
    fn payload(len: usize) -> Vec<u8> {
        let mut state = 0x2545_f491_u32;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state.to_le_bytes().first().copied().unwrap_or_default()
            })
            .collect()
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut encoder, bytes).unwrap();
        encoder.finish().unwrap()
    }

    fn zstd(bytes: &[u8]) -> Vec<u8> {
        zstd::stream::encode_all(bytes, 1).unwrap()
    }

    /// A decoder over `compressed`, written to a file in `dir`.
    fn decoder(dir: &tempfile::TempDir, compressed: &[u8]) -> Decoder {
        let path = dir.path().join("archive");
        std::fs::write(&path, compressed).unwrap();
        let mut file = File::open(&path).unwrap();
        let format = sniff_file(&mut file).unwrap().unwrap();
        Decoder::ahead(file, format).unwrap()
    }

    /// Reads `reader` in small, uneven pieces until the end or the first error.
    fn drain(reader: &mut impl Read) -> (Vec<u8>, Option<std::io::Error>) {
        let mut out = Vec::new();
        let mut buf = [0_u8; 7919];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => return (out, None),
                Ok(count) => out.extend_from_slice(buf.get(..count).unwrap()),
                Err(error) => return (out, Some(error)),
            }
        }
    }

    #[test]
    fn a_stream_decoded_ahead_is_the_stream() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = payload(CHUNK_BYTES.saturating_mul(AHEAD_CHUNKS.saturating_add(2)) + 12_345);
        for compressed in [gzip(&bytes), zstd(&bytes), crate::fixture::xz(&bytes)] {
            let mut decoder = decoder(&dir, &compressed);
            assert!(format!("{decoder:?}").contains("ahead: true"), "{decoder:?}");
            let (out, error) = drain(&mut decoder);
            assert!(error.is_none(), "{error:?}");
            assert!(out == bytes, "the decoded bytes differ");
            // The end stays the end.
            assert_eq!(decoder.read(&mut [0_u8; 16]).unwrap(), 0);
        }
    }

    /// A stream cut short yields the bytes a direct read yields, then an error.
    #[test]
    fn a_truncated_stream_fails_after_the_same_bytes_as_a_direct_read() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = payload(CHUNK_BYTES.saturating_mul(3));
        let compressed = gzip(&bytes);
        let cut = compressed.get(..compressed.len() / 2).unwrap();

        let (ahead, ahead_error) = drain(&mut decoder(&dir, cut));
        let mut direct = flate2::bufread::GzDecoder::new(cut);
        let (expected, direct_error) = drain(&mut direct);

        assert!(direct_error.is_some() && ahead_error.is_some());
        assert!(!ahead.is_empty());
        assert!(ahead == expected, "{} bytes, not {}", ahead.len(), expected.len());
        assert!(decoder(&dir, cut).read(&mut []).is_ok());
    }

    /// `gzip` accepts files put end to end, and so does libarchive. What follows the last member
    /// without starting another one is not part of the stream.
    #[test]
    fn every_gzip_member_is_read_and_what_follows_the_last_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let (first, second) = (payload(10_000), payload(20_000));
        let members = [gzip(&first), gzip(&second)].concat();
        let expected = [first, second].concat();
        for trailer in [&b""[..], &[0; 1024], &[0x1f], b"garbage"] {
            let (out, error) = drain(&mut decoder(&dir, &[&members, trailer].concat()));
            assert!(error.is_none(), "{trailer:?}: {error:?}");
            assert!(out == expected, "{trailer:?}: {} bytes", out.len());
        }

        // Members of every length, so that a magic number falls on each edge of a buffer.
        let small: Vec<Vec<u8>> = (0..2_000).map(|len| payload(len % 97)).collect();
        let members: Vec<u8> = small.iter().flat_map(|bytes| gzip(bytes)).collect();
        let (out, error) = drain(&mut decoder(&dir, &members));
        assert!(error.is_none(), "{error:?}");
        assert!(out == small.concat());
    }

    #[test]
    fn a_cut_second_gzip_member_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let (first, second) = (gzip(&payload(10_000)), gzip(&payload(10_000)));
        for kept in [2, 9, second.len() / 2, second.len() - 1] {
            let cut = [&first, second.get(..kept).unwrap()].concat();
            let (out, error) = drain(&mut decoder(&dir, &cut));
            assert!(error.is_some(), "{kept} bytes of the second member were accepted");
            assert!(out.starts_with(&payload(10_000)));
        }
    }

    /// A reader that stops early does not wait for the rest of the stream.
    #[test]
    fn a_reader_dropped_half_way_returns_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = payload(CHUNK_BYTES.saturating_mul(AHEAD_CHUNKS.saturating_add(4)));
        let mut decoder = decoder(&dir, &zstd(&bytes));
        let mut first = [0_u8; 4096];
        decoder.read_exact(&mut first).unwrap();
        assert!(first == bytes.get(..4096).unwrap());
        drop(decoder);
    }

    /// `compressed`, an xz stream of one block, with the LZMA2 dictionary its block header
    /// declares replaced by `property`, and the header's CRC32 recomputed.
    ///
    /// The property byte encodes `(2 | (property & 1)) << (property / 2 + 11)` bytes.
    fn xz_declaring_dictionary(compressed: &[u8], property: u8) -> Vec<u8> {
        const STREAM_HEADER: usize = 12;
        let mut out = compressed.to_vec();
        let header_len = (usize::from(out[STREAM_HEADER]) + 1) * 4;
        let header = STREAM_HEADER..STREAM_HEADER + header_len;
        let flags = out[STREAM_HEADER + 1];
        assert_eq!(flags & 0x03, 0, "one filter");
        // Skip the optional compressed and uncompressed sizes, each a multibyte integer.
        let mut at = STREAM_HEADER + 2;
        for present in [flags & 0x40 != 0, flags & 0x80 != 0] {
            if present {
                while out[at] & 0x80 != 0 {
                    at += 1;
                }
                at += 1;
            }
        }
        assert_eq!(out[at..at + 2], [0x21, 0x01], "an LZMA2 filter with one property byte");
        out[at + 2] = property;
        let crc_at = header.end - 4;
        let mut crc = flate2::Crc::new();
        crc.update(&out[header.start..crc_at]);
        out[crc_at..header.end].copy_from_slice(&crc.sum().to_le_bytes());
        out
    }

    /// Decodes `compressed` to the end, and returns the error, if any.
    fn decode_xz(compressed: &[u8]) -> Option<std::io::Error> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("archive.xz");
        std::fs::write(&path, compressed).unwrap();
        let mut file = File::open(&path).unwrap();
        let format = sniff_file(&mut file).unwrap().unwrap();
        assert_eq!(format, Format::Xz);
        let mut decoder = Decoder::new(file, format).unwrap();
        std::io::copy(&mut decoder, &mut std::io::sink()).err()
    }

    #[test]
    fn an_xz_dictionary_of_128_mib_is_decoded() {
        let compressed = crate::fixture::xz(&payload(1 << 16));
        // 30 encodes 2 << 26 bytes: 128 MiB.
        let error = decode_xz(&xz_declaring_dictionary(&compressed, 30));
        assert!(error.is_none(), "{error:?}");
    }

    #[test]
    fn an_xz_dictionary_past_the_memory_bound_is_refused() {
        let compressed = crate::fixture::xz(&payload(1 << 16));
        // 31 encodes 3 << 26 bytes: 192 MiB. 40 encodes the largest, 4 GiB.
        for property in [31, 40] {
            let error = decode_xz(&xz_declaring_dictionary(&compressed, property)).unwrap();
            assert!(error.to_string().contains("mem_limit"), "got {error}");
        }
    }

    /// A corrupt xz stream is an error, not a panic, read directly or ahead.
    #[test]
    fn a_corrupt_or_truncated_xz_stream_is_an_error() {
        let bytes = payload(CHUNK_BYTES.saturating_mul(2));
        let compressed = crate::fixture::xz(&bytes);
        let mut flipped = compressed.clone();
        let middle = flipped.len() / 2;
        flipped[middle] ^= 0xff;
        let cut = compressed.get(..middle).unwrap();

        let dir = tempfile::tempdir().unwrap();
        for broken in [flipped.as_slice(), cut] {
            assert!(decode_xz(broken).is_some());
            let (_, error) = drain(&mut decoder(&dir, broken));
            assert!(error.is_some());
        }
    }

    #[test]
    fn a_zstd_frame_past_the_window_bound_is_refused() {
        // One past the bound; `zstd --long=28` writes such a frame.
        let payload = vec![0_u8; 1 << 16];
        let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), 1).unwrap();
        encoder.window_log(ZSTD_WINDOW_LOG_MAX.saturating_add(1)).unwrap();
        std::io::Write::write_all(&mut encoder, &payload).unwrap();
        let compressed = encoder.finish().unwrap();

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wide.zst");
        std::fs::write(&path, &compressed).unwrap();
        let mut file = File::open(&path).unwrap();
        let format = sniff_file(&mut file).unwrap().unwrap();
        assert_eq!(format, Format::Zstd);
        let mut decoder = Decoder::new(file, format).unwrap();
        let err = std::io::copy(&mut decoder, &mut std::io::sink()).unwrap_err();
        assert!(err.to_string().contains("too much memory"), "got {err}");
    }
}
