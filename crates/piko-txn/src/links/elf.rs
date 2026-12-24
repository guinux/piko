//! What an ELF file asks of the dynamic linker: the libraries it needs, the name it answers to,
//! and the directories it adds to the search.
//!
//! The reader goes from the ELF header to the program headers, then to the dynamic section, then
//! to each name in the dynamic string table. It never uses the section headers: `ld.so` ignores
//! them, and they are at the end of the file.
//!
//! # A package is a stream
//!
//! An installed file is read at the offsets above. A package member arrives once, from its start
//! to its end, and the string table comes before the dynamic section that locates it. So
//! [`read_stream`] keeps the first loadable segment, up to [`MAX_KEPT`]. That segment holds the
//! string table in each of the 8691 dynamic files of a system with 1333 packages. It leaves out
//! the code, which is most of a large file.
//!
//! # A hostile file
//!
//! Each count and each offset is read from the file, so each one is bounded or checked. A file
//! that breaks the format is [`Outcome::NotDynamic`]: `ld.so` would not load it either. A file
//! that is valid and passes a bound is [`Outcome::TooLarge`], so that the caller can say that it
//! was not read.

use std::fs::File;
use std::io::{self, Read};
use std::os::unix::fs::FileExt as _;

/// The most bytes kept from the start of a file that arrives as a stream.
///
/// The string table that ends furthest from the start of its file, on a system with 1333
/// packages, ends at 17 MiB (`usr/bin/rclone`).
const MAX_KEPT: u64 = 32 * 1024 * 1024;

/// The most bytes of a dynamic section. A large one holds a few hundred entries of 16 bytes.
const MAX_DYNAMIC: u64 = 1024 * 1024;

/// The most bytes of names read from one file.
const MAX_NAMES: usize = 1024 * 1024;

/// The most program headers read. A file has about ten.
const MAX_SEGMENTS: usize = 1024;

/// The size of the header of a 64-bit file, the larger of the two.
const HEADER: usize = 64;

/// How many bytes of a name are read at once. Nearly every name fits in one read.
const NAME_CHUNK: usize = 256;

/// The program header types used here.
const PT_LOAD: u64 = 1;
const PT_DYNAMIC: u64 = 2;

/// The dynamic section tags used here.
const DT_NULL: u64 = 0;
const DT_NEEDED: u64 = 1;
const DT_STRTAB: u64 = 5;
const DT_STRSZ: u64 = 10;
const DT_SONAME: u64 = 14;
const DT_RPATH: u64 = 15;
const DT_RUNPATH: u64 = 29;

/// The kind of code a file holds. `ld.so` passes over a library of another kind.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Abi {
    /// Whether the file is a 64-bit one.
    pub wide: bool,
    /// Its `e_machine`: 62 for `x86_64`, 3 for `i386`.
    pub machine: u16,
}

/// What one dynamic ELF file says about its libraries.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct Elf {
    /// The kind of code it holds.
    pub abi: Abi,
    /// The name it answers to, its `DT_SONAME`.
    pub soname: Option<String>,
    /// The libraries it needs, its `DT_NEEDED`, in file order.
    pub needed: Vec<String>,
    /// The directories it adds to the search, from its `DT_RUNPATH` and its `DT_RPATH`, not
    /// expanded.
    pub search: Vec<String>,
}

/// What a file turned out to be.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Outcome {
    /// A dynamic ELF file.
    Dynamic(Elf),
    /// Anything else: another format, a static program, a damaged file.
    NotDynamic,
    /// An ELF file that passes a bound of this reader.
    TooLarge,
}

/// Why a read stops before its end.
enum Stop {
    NotDynamic,
    TooLarge,
    Io(io::Error),
}

impl From<io::Error> for Stop {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// The bytes of a file, by offset.
trait Image {
    /// Announces that the bytes before `end` will be read in any order.
    fn keep(&mut self, end: u64) -> io::Result<()>;

    /// Reads into `buffer` from `offset`, and returns how many bytes were read: 0 at the end of the
    /// file, and possibly fewer than `buffer` holds before it.
    fn read(&mut self, offset: u64, buffer: &mut [u8]) -> Result<usize, Stop>;

    /// The `length` bytes at `offset`.
    ///
    /// `length` can come from the file, so the caller bounds it.
    fn exactly(&mut self, offset: u64, length: usize) -> Result<Vec<u8>, Stop> {
        let mut bytes = vec![0; length];
        let mut filled = 0_usize;
        while let Some(rest) = bytes.get_mut(filled..).filter(|rest| !rest.is_empty()) {
            match self.read(offset.saturating_add(to_u64(filled)), rest)? {
                0 => return Err(Stop::NotDynamic),
                count => filled = filled.saturating_add(count),
            }
        }
        Ok(bytes)
    }
}

/// An installed file, read at any offset.
struct Installed<'a>(&'a File);

impl Image for Installed<'_> {
    fn keep(&mut self, _end: u64) -> io::Result<()> {
        Ok(())
    }

    fn read(&mut self, offset: u64, buffer: &mut [u8]) -> Result<usize, Stop> {
        // `pread` refuses an offset past the largest one a file can have.
        if i64::try_from(offset).is_err() {
            return Ok(0);
        }
        loop {
            match self.0.read_at(buffer, offset) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                read => return Ok(read?),
            }
        }
    }
}

/// A file that arrives once, from its start.
struct Stream<'a> {
    contents: &'a mut dyn Read,
    /// The first bytes of the file.
    kept: Vec<u8>,
    /// How many bytes have arrived. More than `kept` holds, once a read went past it.
    arrived: u64,
}

impl Image for Stream<'_> {
    fn keep(&mut self, end: u64) -> io::Result<()> {
        let end = end.min(MAX_KEPT);
        if self.arrived == to_u64(self.kept.len()) && end > self.arrived {
            let missing = end.saturating_sub(self.arrived);
            // The bytes that arrive size the buffer, never the number the file claims.
            Read::take(&mut *self.contents, missing).read_to_end(&mut self.kept)?;
            self.arrived = to_u64(self.kept.len());
        }
        Ok(())
    }

    fn read(&mut self, offset: u64, buffer: &mut [u8]) -> Result<usize, Stop> {
        let kept = usize::try_from(offset).ok().and_then(|start| self.kept.get(start..));
        if let Some(bytes) = kept.filter(|bytes| !bytes.is_empty()) {
            let count = bytes.len().min(buffer.len());
            if let (Some(to), Some(from)) = (buffer.get_mut(..count), bytes.get(..count)) {
                to.copy_from_slice(from);
            }
            return Ok(count);
        }
        let Some(ahead) = offset.checked_sub(self.arrived) else {
            return Err(Stop::TooLarge);
        };
        let skipped = io::copy(&mut Read::take(&mut *self.contents, ahead), &mut io::sink())?;
        self.arrived = self.arrived.saturating_add(skipped);
        if skipped < ahead {
            return Ok(0);
        }
        let count = loop {
            match self.contents.read(buffer) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                read => break read?,
            }
        };
        self.arrived = self.arrived.saturating_add(to_u64(count));
        Ok(count)
    }
}

/// Reads an installed file.
///
/// # Errors
///
/// What the system answered to a read.
pub fn read_file(file: &File) -> io::Result<Outcome> {
    settle(links(&mut Installed(file)))
}

/// Reads a file that arrives once, from its start.
///
/// It stops as soon as it has the answer, and leaves the rest of `contents` unread.
///
/// # Errors
///
/// What `contents` returned.
pub fn read_stream(contents: &mut dyn Read) -> io::Result<Outcome> {
    settle(links(&mut Stream { contents, kept: Vec::new(), arrived: 0 }))
}

/// The kind of code `file` holds. `None` when it is not an ELF file.
pub(super) fn abi_of(file: &File) -> Option<Abi> {
    let mut image = Installed(file);
    Header::read(&mut image).ok().map(|header| header.abi)
}

/// Turns a [`Stop`] into the outcome it stands for.
fn settle(read: Result<Elf, Stop>) -> io::Result<Outcome> {
    match read {
        Ok(elf) => Ok(Outcome::Dynamic(elf)),
        Err(Stop::NotDynamic) => Ok(Outcome::NotDynamic),
        Err(Stop::TooLarge) => Ok(Outcome::TooLarge),
        Err(Stop::Io(error)) => Err(error),
    }
}

/// The part of the ELF header used here.
struct Header {
    abi: Abi,
    /// Where the program headers are, the size of one, and how many there are.
    table: u64,
    entry: usize,
    count: usize,
}

impl Header {
    fn read(image: &mut impl Image) -> Result<Self, Stop> {
        image.keep(to_u64(HEADER))?;
        // A 32-bit header is shorter, but no file with program headers ends before this many bytes.
        let bytes = image.exactly(0, HEADER)?;
        // The magic, the class, and little-endian data: every architecture that ALPM packages are
        // built for is little-endian.
        let wide = match bytes.get(..6) {
            Some([0x7f, b'E', b'L', b'F', 1, 1]) => false,
            Some([0x7f, b'E', b'L', b'F', 2, 1]) => true,
            _ => return Err(Stop::NotDynamic),
        };
        let fields = Fields { bytes: &bytes, wide };
        let header = || {
            Some(Self {
                abi: Abi { wide, machine: u16::try_from(fields.number(18, 2)?).ok()? },
                table: fields.either(28, 32)?,
                entry: usize::try_from(fields.number(if wide { 54 } else { 42 }, 2)?).ok()?,
                count: usize::try_from(fields.number(if wide { 56 } else { 44 }, 2)?).ok()?,
            })
        };
        header().ok_or(Stop::NotDynamic)
    }
}

/// One program header.
#[derive(Clone, Copy)]
struct Segment {
    kind: u64,
    offset: u64,
    address: u64,
    length: u64,
}

/// Numbers inside a structure whose layout depends on the class of the file.
#[derive(Clone, Copy)]
struct Fields<'a> {
    bytes: &'a [u8],
    wide: bool,
}

impl Fields<'_> {
    /// The little-endian number of `size` bytes at `offset`.
    fn number(&self, offset: usize, size: usize) -> Option<u64> {
        let bytes = self.bytes.get(offset..offset.checked_add(size)?)?;
        Some(bytes.iter().rev().fold(0, |value, &byte| (value << 8) | u64::from(byte)))
    }

    /// An address, an offset or a size: 4 bytes at `narrow` in a 32-bit file, 8 bytes at `wide` in a
    /// 64-bit one.
    fn either(&self, narrow: usize, wide: usize) -> Option<u64> {
        if self.wide { self.number(wide, 8) } else { self.number(narrow, 4) }
    }

    fn segment(&self) -> Option<Segment> {
        Some(Segment {
            kind: self.number(0, 4)?,
            offset: self.either(4, 8)?,
            address: self.either(8, 16)?,
            length: self.either(16, 32)?,
        })
    }
}

/// The dynamic section, without its names.
#[derive(Default)]
struct Dynamic {
    /// The address and the size of the string table.
    strings: Option<u64>,
    size: Option<u64>,
    /// Offsets in the string table.
    needed: Vec<u64>,
    soname: Option<u64>,
    search: Vec<u64>,
}

impl Dynamic {
    fn parse(bytes: &[u8], wide: bool) -> Self {
        let mut dynamic = Self::default();
        for entry in bytes.chunks_exact(if wide { 16 } else { 8 }) {
            let fields = Fields { bytes: entry, wide };
            let (Some(tag), Some(value)) = (fields.either(0, 0), fields.either(4, 8)) else {
                break;
            };
            match tag {
                DT_NULL => break,
                DT_NEEDED => dynamic.needed.push(value),
                DT_STRTAB => dynamic.strings = Some(value),
                DT_STRSZ => dynamic.size = Some(value),
                DT_SONAME => dynamic.soname = Some(value),
                DT_RPATH | DT_RUNPATH => dynamic.search.push(value),
                _ => {}
            }
        }
        dynamic
    }
}

/// Reads what `image` says about its libraries.
fn links(image: &mut impl Image) -> Result<Elf, Stop> {
    let header = Header::read(image)?;
    let wide = header.abi.wide;
    if header.count > MAX_SEGMENTS {
        return Err(Stop::TooLarge);
    }
    let length = header.entry.saturating_mul(header.count);
    // `ld.so` refuses any other size too.
    if header.entry != if wide { 56 } else { 32 } || header.count == 0 {
        return Err(Stop::NotDynamic);
    }
    image.keep(header.table.saturating_add(to_u64(length)))?;
    let table = image.exactly(header.table, length)?;
    let segments: Vec<Segment> = table
        .chunks_exact(header.entry)
        .filter_map(|bytes| Fields { bytes, wide }.segment())
        .collect();

    let section =
        segments.iter().find(|segment| segment.kind == PT_DYNAMIC).ok_or(Stop::NotDynamic)?;
    if section.length > MAX_DYNAMIC {
        return Err(Stop::TooLarge);
    }
    if let Some(first) = segments.iter().find(|segment| segment.kind == PT_LOAD) {
        image.keep(first.offset.saturating_add(first.length))?;
    }
    let length = usize::try_from(section.length).map_err(|_| Stop::TooLarge)?;
    let dynamic = Dynamic::parse(&image.exactly(section.offset, length)?, wide);

    let mut names = Names::new(&segments, &dynamic);
    let mut needed = Vec::new();
    for &offset in &dynamic.needed {
        needed.extend(names.read(image, offset)?);
    }
    let soname = match dynamic.soname {
        Some(offset) => names.read(image, offset)?,
        None => None,
    };
    let mut search = Vec::new();
    for &offset in &dynamic.search {
        let list = names.read(image, offset)?.unwrap_or_default();
        search.extend(list.split(':').filter(|path| !path.is_empty()).map(str::to_owned));
    }
    Ok(Elf { abi: header.abi, soname, needed, search })
}

/// The dynamic string table.
struct Names {
    /// Where it starts and ends in the file. `None` when no segment holds it.
    range: Option<(u64, u64)>,
    /// How many bytes may still be read from it.
    left: usize,
}

impl Names {
    fn new(segments: &[Segment], dynamic: &Dynamic) -> Self {
        let range = || {
            let address = dynamic.strings?;
            let start =
                segments.iter().filter(|segment| segment.kind == PT_LOAD).find_map(|load| {
                    let into =
                        address.checked_sub(load.address).filter(|into| *into < load.length)?;
                    load.offset.checked_add(into)
                })?;
            Some((start, start.checked_add(dynamic.size?)?))
        };
        Self { range: range(), left: MAX_NAMES }
    }

    /// The name at `offset` in the table. `None` when it is empty, not UTF-8, or not in the table.
    fn read(&mut self, image: &mut impl Image, offset: u64) -> Result<Option<String>, Stop> {
        let Some((start, end)) = self.range else { return Err(Stop::NotDynamic) };
        let mut at = start.saturating_add(offset);
        let mut name = Vec::new();
        while at < end {
            let mut chunk = [0_u8; NAME_CHUNK];
            let wanted = usize::try_from(end.saturating_sub(at)).unwrap_or(usize::MAX);
            let wanted = wanted.min(NAME_CHUNK);
            let filled = image.read(at, chunk.get_mut(..wanted).unwrap_or_default())?;
            let chunk = chunk.get(..filled).unwrap_or_default();
            let text = chunk.split(|byte| *byte == 0).next().unwrap_or_default();
            self.left = self.left.checked_sub(text.len()).ok_or(Stop::TooLarge)?;
            name.extend_from_slice(text);
            if text.len() < chunk.len() {
                return Ok(String::from_utf8(name).ok().filter(|name| !name.is_empty()));
            }
            if chunk.is_empty() {
                return Err(Stop::NotDynamic);
            }
            at = at.saturating_add(to_u64(chunk.len()));
        }
        Ok(None)
    }
}

/// `value` as a `u64`, which every `usize` fits on the platforms piko builds for.
fn to_u64(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
pub(crate) mod tests {
    use super::*;

    /// What a test file says about its libraries.
    #[derive(Clone, Default)]
    pub(crate) struct Spec<'a> {
        pub(crate) narrow: bool,
        pub(crate) soname: Option<&'a str>,
        pub(crate) needed: &'a [&'a str],
        pub(crate) runpath: Option<&'a str>,
        /// Bytes between the string table and the dynamic section, in a segment of their own.
        pub(crate) code: usize,
    }

    impl Spec<'_> {
        /// The file: a header, two loadable segments and a dynamic one, in the order `ld` writes.
        pub(crate) fn build(&self) -> Vec<u8> {
            let word = |value: usize| {
                let bytes = to_u64(value).to_le_bytes();
                bytes.get(..if self.narrow { 4 } else { 8 }).unwrap().to_vec()
            };
            let half = |value: u16| value.to_le_bytes().to_vec();
            let (header, entry) = if self.narrow { (52_usize, 32_usize) } else { (64, 56) };

            let mut strings = vec![0_u8];
            let mut dynamic = Vec::new();
            let mut name = |tag: u64, text: &str| {
                dynamic.push((usize::try_from(tag).unwrap(), strings.len()));
                strings.extend_from_slice(text.as_bytes());
                strings.push(0);
            };
            self.needed.iter().for_each(|needed| name(DT_NEEDED, needed));
            self.soname.iter().for_each(|soname| name(DT_SONAME, soname));
            self.runpath.iter().for_each(|runpath| name(DT_RUNPATH, runpath));

            // The address of each byte is its offset plus this.
            let base = 0x1000_usize;
            let table = header.saturating_add(entry.saturating_mul(3));
            let first = table.saturating_add(strings.len());
            let second = first.saturating_add(self.code);
            dynamic.push((usize::try_from(DT_STRTAB).unwrap(), table.saturating_add(base)));
            dynamic.push((usize::try_from(DT_STRSZ).unwrap(), strings.len()));
            dynamic.push((0, 0));
            let section: Vec<u8> = dynamic
                .iter()
                .flat_map(|(tag, value)| [word(*tag), word(*value)].concat())
                .collect();

            let mut file = vec![0x7f, b'E', b'L', b'F', if self.narrow { 1 } else { 2 }, 1, 1];
            file.resize(16, 0);
            file.extend(half(3));
            file.extend(half(if self.narrow { 3 } else { 62 }));
            file.extend([1, 0, 0, 0]);
            file.extend(word(0));
            file.extend(word(header));
            file.extend(word(0));
            file.extend([0; 4]);
            file.extend(half(u16::try_from(header).unwrap()));
            file.extend(half(u16::try_from(entry).unwrap()));
            file.extend(half(3));
            file.resize(header, 0);
            for (kind, offset, length) in [
                (PT_LOAD, 0, first),
                (PT_LOAD, second, section.len()),
                (PT_DYNAMIC, second, section.len()),
            ] {
                let kind = u32::try_from(kind).unwrap().to_le_bytes().to_vec();
                let place = [word(offset), word(offset.saturating_add(base)), word(0)].concat();
                let size = [word(length), word(length)].concat();
                let row = if self.narrow {
                    [kind, place, size, vec![0; 8]].concat()
                } else {
                    [kind, vec![0; 4], place, size, vec![0; 8]].concat()
                };
                assert_eq!(row.len(), entry);
                file.extend(row);
            }
            file.extend(strings);
            file.resize(second, 0x90);
            file.extend(section);
            file
        }
    }

    /// Reads `bytes` both ways, which must agree.
    fn read(bytes: &[u8]) -> Outcome {
        let mut contents = bytes;
        let streamed = read_stream(&mut contents).unwrap();
        let mut file = tempfile::tempfile().unwrap();
        io::Write::write_all(&mut file, bytes).unwrap();
        assert_eq!(read_file(&file).unwrap(), streamed);
        streamed
    }

    #[test]
    fn both_classes_are_read() {
        for narrow in [false, true] {
            let spec = Spec {
                narrow,
                soname: Some("libfoo.so.1"),
                needed: &["libbar.so.2", "libc.so.6"],
                runpath: Some("$ORIGIN/private::/opt/foo/lib"),
                code: 100_000,
            };
            let machine = if narrow { 3 } else { 62 };
            assert_eq!(
                read(&spec.build()),
                Outcome::Dynamic(Elf {
                    abi: Abi { wide: !narrow, machine },
                    soname: Some("libfoo.so.1".to_owned()),
                    needed: vec!["libbar.so.2".to_owned(), "libc.so.6".to_owned()],
                    search: vec!["$ORIGIN/private".to_owned(), "/opt/foo/lib".to_owned()],
                })
            );
        }
    }

    /// A name longer than one read is read whole.
    #[test]
    fn a_long_search_path_is_read_whole() {
        let long = format!("/{}", "d".repeat(NAME_CHUNK * 3));
        let spec = Spec { runpath: Some(&long), ..Spec::default() };
        let Outcome::Dynamic(elf) = read(&spec.build()) else { unreachable!() };
        assert_eq!(elf.search, [long]);
    }

    #[test]
    fn another_format_is_not_dynamic() {
        for bytes in [&b""[..], b"\x7fELF", b"#!/bin/sh\n", &[0; 4096]] {
            assert_eq!(read(bytes), Outcome::NotDynamic);
        }
    }

    /// A file cut at any point, or with any byte of its headers changed, gives an answer. An
    /// overflow would panic, because the tests check it.
    #[test]
    fn a_damaged_file_never_panics() {
        for narrow in [false, true] {
            let spec = Spec {
                narrow,
                soname: Some("libfoo.so.1"),
                needed: &["libbar.so.2"],
                ..Spec::default()
            };
            let whole = spec.build();
            for end in 0..whole.len() {
                read(whole.get(..end).unwrap());
            }
            for index in 0..whole.len() {
                for value in [0, 1, 0x7f, 0xff] {
                    let mut damaged = whole.clone();
                    *damaged.get_mut(index).unwrap() = value;
                    let mut contents = damaged.as_slice();
                    read_stream(&mut contents).unwrap();
                }
            }
        }
    }

    /// The bytes after the first segment are not held: only the answer is.
    #[test]
    fn a_stream_keeps_the_first_segment_only() {
        let spec = Spec { needed: &["libbar.so.2"], code: 3_000_000, ..Spec::default() };
        let bytes = spec.build();
        let mut contents = bytes.as_slice();
        let mut stream = Stream { contents: &mut contents, kept: Vec::new(), arrived: 0 };
        assert!(links(&mut stream).is_ok());
        assert!(stream.kept.len() < 1000, "{} bytes are kept", stream.kept.len());
    }

    /// A dynamic section past the bound is reported, not taken for a file with no library.
    #[test]
    fn a_dynamic_section_past_the_bound_is_too_large() {
        let mut bytes = Spec { needed: &["libbar.so.2"], ..Spec::default() }.build();
        // `p_filesz` of the third program header.
        let at = 64 + 56 * 2 + 32;
        let huge = (MAX_DYNAMIC + 1).to_le_bytes();
        bytes.get_mut(at..at + 8).unwrap().copy_from_slice(&huge);
        assert_eq!(read(&bytes), Outcome::TooLarge);
    }
}
