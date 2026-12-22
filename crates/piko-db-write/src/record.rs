//! A `desc` or `files` file as an ordered list of raw sections.
//!
//! # Why not `alpm-db`'s types
//!
//! They lose what pacman wrote: rendered through `alpm-db`'s `Display`, 125 `desc` and 319
//! `files` of 1158 real entries differ from the original. Most differences are cosmetic, as a
//! `%URL%` that gains a trailing `/`. One is data loss. pacman records a backup entry with the
//! literal hash `(null)` when it could not hash the file, and `alpm-db` discards those entries
//! at parse time. The next upgrade then overwrites the user's file with no `.pacsave`.
//!
//! The writer therefore keeps its own representation. It is deliberately dumb: a section
//! keyword and its value lines, both preserved as written. Every bit of interpretation is a
//! bit that can be lost, so interpretation stays on the reading side, where losing it is
//! harmless.
//!
//! # The format
//!
//! Every section in both files has the same shape. This is what makes this module work:
//!
//! ```text
//! %KEYWORD%
//! value
//! value
//! <blank>
//! ```
//!
//! `_alpm_local_db_write` (`be_local.c:972`) emits `desc` this way for single-valued fields
//! (`fprintf("%%NAME%%\n%s\n\n")`) and for lists (`write_deps`) alike, and emits `files` the
//! same way for `%FILES%` and `%BACKUP%`. A file is a concatenation of such sections and
//! nothing else, so it ends with a blank line whenever it is not empty.
//!
//! # Which values fit
//!
//! The format has no escaping. A value is one line, so it must not be empty (a blank line ends
//! the section), must hold no line break (it would read back as several values), must hold no
//! NUL (libalpm reads a line as a C string, and stops there), and must not read as a `%KEYWORD%`
//! header (it would open a section of that name). `_alpm_local_db_write`
//! writes such a value anyway. A package could then decide what its own entry says: a group
//! named `%REASON%` followed by `1` reads back as an install reason, and a member path holding
//! a newline adds lines to `%FILES%`, so the package appears to own a file it never shipped.
//! [`Record::set`] refuses every such value instead, with
//! [`RecordError::UnrepresentableValue`].

use std::fmt::Write as _;

/// Which file a [`Record`] represents.
///
/// The only thing this decides is where [`Record::set`] inserts a section that is not
/// already present — see [`RecordKind::order`].
///
/// This enum is exhaustive on purpose. `desc` and `files` are the only files of an entry
/// written in the `%SECTION%` format: `mtree` is a gzip archive, and `install` and `changelog`
/// are copied from the package as they are.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecordKind {
    /// An entry's `desc` file.
    Desc,
    /// An entry's `files` file.
    Files,
}

/// `desc` section keywords in the order `_alpm_local_db_write` emits them (`be_local.c:997-1075`).
///
/// `%REASON%` comes before `%GROUPS%` here, where `alpm-db`'s `Display` has the reverse.
const DESC_ORDER: &[&str] = &[
    "NAME",
    "VERSION",
    "BASE",
    "DESC",
    "URL",
    "ARCH",
    "BUILDDATE",
    "INSTALLDATE",
    "PACKAGER",
    "SIZE",
    "REASON",
    "GROUPS",
    "LICENSE",
    "VALIDATION",
    "REPLACES",
    "DEPENDS",
    "OPTDEPENDS",
    "CONFLICTS",
    "PROVIDES",
    "XDATA",
];

/// `files` section keywords in the order `_alpm_local_db_write` emits them
/// (`be_local.c:1084-1106`).
const FILES_ORDER: &[&str] = &["FILES", "BACKUP"];

impl RecordKind {
    /// The canonical section order for this file.
    #[must_use]
    pub const fn order(self) -> &'static [&'static str] {
        match self {
            Self::Desc => DESC_ORDER,
            Self::Files => FILES_ORDER,
        }
    }
}

/// One `%KEYWORD%` block and its value lines, exactly as they appear on disk.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Section {
    keyword: String,
    values: Vec<String>,
}

impl Section {
    /// Builds a section from a keyword (without the surrounding `%`) and its values.
    ///
    /// # Errors
    ///
    /// - [`RecordError::InvalidKeyword`] if `keyword` would not read back as its header.
    /// - [`RecordError::UnrepresentableValue`] if a value would not read back as one value line.
    pub fn new(keyword: impl Into<String>, values: Vec<String>) -> Result<Self, RecordError> {
        let keyword = keyword.into();
        check_keyword(&keyword)?;
        for value in &values {
            check_value(&keyword, value)?;
        }
        Ok(Self { keyword, values })
    }

    /// The section keyword, without the surrounding `%`.
    #[must_use]
    pub fn keyword(&self) -> &str {
        &self.keyword
    }

    /// The value lines, as written.
    #[must_use]
    pub fn values(&self) -> &[String] {
        &self.values
    }
}

/// Why a `desc` or `files` file could not be represented for rewriting.
///
/// Each variant means the file is not in the shape `_alpm_local_db_write` produces. The
/// writer refuses rather than guessing. The alternative writes back a file that silently
/// dropped whatever it did not understand. That is the exact failure this module exists to
/// avoid.
#[derive(Clone, Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RecordError {
    /// A value line appeared before any `%KEYWORD%` header.
    #[error("line {line} has no section: {content:?}")]
    ValueOutsideSection {
        /// The 1-based line number.
        line: usize,
        /// The offending line, truncated for display.
        content: String,
    },

    /// The same `%KEYWORD%` appeared twice.
    ///
    /// A rewrite would have to choose which one to keep. Either choice loses data.
    #[error("section %{keyword}% appears more than once, first again at line {line}")]
    DuplicateSection {
        /// The repeated keyword, truncated for display.
        keyword: String,
        /// The 1-based line number of the repeat.
        line: usize,
    },

    /// A header or a blank line ends with a carriage return.
    ///
    /// libalpm reads such a line as a value, and a reader that splits on `\r\n` reads it as a
    /// header or a blank line. So a rewrite could change where a section ends.
    #[error("line {line} ends with a carriage return, so it has two readings")]
    CarriageReturn {
        /// The 1-based line number.
        line: usize,
    },

    /// A keyword would not read back as the `%KEYWORD%` header it is written as.
    #[error("{keyword:?} cannot be a section keyword")]
    InvalidKeyword {
        /// The rejected keyword, truncated for display.
        keyword: String,
    },

    /// A value would not read back as the one value line it is written as.
    ///
    /// The format has no escaping, so such a value cannot be written at all. Writing it anyway
    /// would let the value change what the rest of the file says.
    #[error("section %{keyword}% cannot hold the value {value:?}: {reason}")]
    UnrepresentableValue {
        /// The section the value was meant for.
        keyword: String,
        /// The rejected value, truncated for display.
        value: String,
        /// Why it does not fit.
        reason: Unrepresentable,
    },
}

/// Why a value cannot be written as one value line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Unrepresentable {
    /// The value is empty, and an empty line ends a section.
    Empty,
    /// The value holds a line feed or a carriage return.
    LineBreak,
    /// The value holds a NUL.
    Nul,
    /// The value is a section header.
    SectionHeader,
}

impl std::fmt::Display for Unrepresentable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Empty => "an empty line ends a section",
            Self::LineBreak => "a line break would read back as several values",
            Self::Nul => "a reader of C strings would stop at the NUL",
            Self::SectionHeader => "it would read back as a section header",
        })
    }
}

/// A `desc` or `files` file, preserved well enough to write back unchanged.
///
/// [`Record::parse`] followed by [`Record::render`] is the identity on every file
/// `_alpm_local_db_write` can produce.
#[derive(Clone, Debug)]
pub struct Record {
    kind: RecordKind,
    sections: Vec<Section>,
}

impl Record {
    /// An empty record.
    #[must_use]
    pub const fn new(kind: RecordKind) -> Self {
        Self { kind, sections: Vec::new() }
    }

    /// Parses `text` into its sections, keeping every value line verbatim.
    ///
    /// A blank line ends the current section. This matches the reader in `local_db_read`
    /// (`be_local.c:770`), which also treats a blank line as a terminator, not as a value.
    ///
    /// Only a line feed ends a line, as in libalpm. A carriage return before it is part of the
    /// value, and [`Self::render`] writes it back.
    ///
    /// # Errors
    ///
    /// Returns [`RecordError`] if the text is not a plain concatenation of sections.
    pub fn parse(kind: RecordKind, text: &str) -> Result<Self, RecordError> {
        let mut sections: Vec<Section> = Vec::new();
        let mut current: Option<Section> = None;

        for (index, line) in text.split('\n').enumerate() {
            // The line count bounds `index`, so this cannot overflow.
            let line_number = index.saturating_add(1);

            if let Some(hidden) = line.strip_suffix('\r')
                && (hidden.is_empty() || piko_db::meta::section::section_keyword(hidden).is_some())
            {
                return Err(RecordError::CarriageReturn { line: line_number });
            }

            if let Some(keyword) = piko_db::meta::section::section_keyword(line) {
                if let Some(section) = current.take() {
                    sections.push(section);
                }
                if sections.iter().any(|section| section.keyword == keyword) {
                    return Err(RecordError::DuplicateSection {
                        keyword: piko_db::excerpt(keyword),
                        line: line_number,
                    });
                }
                // Built directly: `section_keyword` has just accepted the keyword, and every
                // value pushed below is a non-empty line that is not a header.
                current = Some(Section { keyword: keyword.to_owned(), values: Vec::new() });
                continue;
            }

            if line.is_empty() {
                if let Some(section) = current.take() {
                    sections.push(section);
                }
                continue;
            }

            match current.as_mut() {
                Some(section) => section.values.push(line.to_owned()),
                None => {
                    return Err(RecordError::ValueOutsideSection {
                        line: line_number,
                        content: piko_db::excerpt(line),
                    });
                }
            }
        }

        // A file that ends without a blank line still closes its last section.
        if let Some(section) = current.take() {
            sections.push(section);
        }

        Ok(Self { kind, sections })
    }

    /// Renders the record back to the on-disk form.
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = String::new();
        for section in &self.sections {
            // Writing to a `String` is infallible, so this `Result` carries no information.
            let _ = writeln!(out, "%{}%", section.keyword);
            for value in &section.values {
                out.push_str(value);
                out.push('\n');
            }
            out.push('\n');
        }
        out
    }

    /// Which file this record represents.
    #[must_use]
    pub const fn kind(&self) -> RecordKind {
        self.kind
    }

    /// The sections, in the order they will be rendered.
    #[must_use]
    pub fn sections(&self) -> &[Section] {
        &self.sections
    }

    /// The value lines of `keyword`, if the section is present.
    #[must_use]
    pub fn get(&self, keyword: &str) -> Option<&[String]> {
        self.sections.iter().find(|section| section.keyword == keyword).map(Section::values)
    }

    /// Sets `keyword` to `values`, replacing the section in place if it already exists.
    ///
    /// An empty `values` removes the section rather than writing an empty one. libalpm never
    /// emits an empty section. Every writer of a list guards on the list being non-empty, and
    /// `write_deps` returns early on `NULL`. Every writer of a scalar guards on the value
    /// being present.
    ///
    /// A section not already present is inserted at its position in [`RecordKind::order`],
    /// not appended. The point of this type is that a rewritten file is indistinguishable
    /// from one pacman wrote. A keyword absent from that table goes last, since there is
    /// nothing better to infer. That covers a section from a newer pacman, which the reader
    /// deliberately tolerates.
    ///
    /// # Errors
    ///
    /// - [`RecordError::InvalidKeyword`] if `keyword` would not read back as its header.
    /// - [`RecordError::UnrepresentableValue`] if a value is empty, holds a line break or a NUL,
    ///   or reads as a `%KEYWORD%` header. The record is left unchanged.
    pub fn set(&mut self, keyword: &str, values: Vec<String>) -> Result<(), RecordError> {
        if values.is_empty() {
            self.remove(keyword);
            return Ok(());
        }

        self.put(Section::new(keyword, values)?);
        Ok(())
    }

    /// Sets `keyword` to a section with no value line, replacing the section in place if it
    /// already exists.
    ///
    /// This is how a scalar field with an empty value is written. libalpm writes such a field
    /// as its header, an empty value line, and the empty line that ends the section
    /// (`be_local.c:1012`). An empty value line cannot be written: in a list, it would end the
    /// section and lose the values after it. A section with no value line reads back the same
    /// way. libalpm's `READ_NEXT` reads the empty line that ends it as the value, and
    /// `piko_db`'s readers read it as an empty value.
    ///
    /// # Errors
    ///
    /// [`RecordError::InvalidKeyword`] if `keyword` would not read back as its header.
    pub fn set_empty(&mut self, keyword: &str) -> Result<(), RecordError> {
        self.put(Section::new(keyword, Vec::new())?);
        Ok(())
    }

    /// Replaces the section of the same keyword, or inserts `section` at its position.
    fn put(&mut self, section: Section) {
        if let Some(existing) = self.sections.iter_mut().find(|s| s.keyword == section.keyword) {
            *existing = section;
            return;
        }
        match self.insertion_point(&section.keyword) {
            Some(index) => self.sections.insert(index, section),
            None => self.sections.push(section),
        }
    }

    /// Removes `keyword`, reporting whether it was there.
    pub fn remove(&mut self, keyword: &str) -> bool {
        let before = self.sections.len();
        self.sections.retain(|section| section.keyword != keyword);
        self.sections.len() != before
    }

    /// The index `keyword` belongs at, or `None` to append.
    ///
    /// A section this build does not recognize ranks *last*, so inserting a known section
    /// steps over it rather than landing behind it. Without that rule, a single unrecognized
    /// section at the end of a file would capture every later insertion. The reader
    /// deliberately tolerates such sections (see [`piko_db::desc_compat`]), so they are not
    /// hypothetical.
    fn insertion_point(&self, keyword: &str) -> Option<usize> {
        let order = self.kind.order();
        let rank = |name: &str| order.iter().position(|entry| *entry == name);
        let target = rank(keyword)?;
        self.sections
            .iter()
            .position(|section| rank(&section.keyword).unwrap_or(usize::MAX) > target)
    }
}

/// Refuses a keyword that would not read back as the `%KEYWORD%` header it is written as.
fn check_keyword(keyword: &str) -> Result<(), RecordError> {
    let fits = !keyword.is_empty() && !keyword.contains(['%', '\n', '\r', '\0']);
    if fits {
        Ok(())
    } else {
        Err(RecordError::InvalidKeyword { keyword: piko_db::excerpt(keyword) })
    }
}

/// Refuses a value that would not read back as the one value line it is written as.
///
/// A carriage return is refused anywhere, not only where it would be lost. No field pacman
/// records holds one, and a reader that splits on `\r\n` would read it differently from one
/// that splits on `\n`.
///
/// A NUL is refused anywhere too. libalpm reads a line as a C string, which ends at the first
/// NUL. So `%REASON%`, a NUL, then any text is a value here and a section header there.
fn check_value(keyword: &str, value: &str) -> Result<(), RecordError> {
    let reason = if value.is_empty() {
        Unrepresentable::Empty
    } else if value.contains(['\n', '\r']) {
        Unrepresentable::LineBreak
    } else if value.contains('\0') {
        Unrepresentable::Nul
    } else if piko_db::meta::section::section_keyword(value).is_some() {
        Unrepresentable::SectionHeader
    } else {
        return Ok(());
    };
    Err(RecordError::UnrepresentableValue {
        keyword: keyword.to_owned(),
        value: piko_db::excerpt(value),
        reason,
    })
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;

    const DESC: &str = "%NAME%\nfoo\n\n%VERSION%\n1.0.0-1\n\n%DEPENDS%\nbar\nbaz>=2\n\n";

    #[test]
    fn round_trips_a_desc() {
        let record = Record::parse(RecordKind::Desc, DESC).unwrap();
        assert_eq!(record.render(), DESC);
    }

    /// `%DESC%` ends with a carriage return: a value libalpm keeps. The other lines of the file are
    /// unchanged, and a rewrite of another section keeps it too.
    #[test]
    fn a_carriage_return_at_the_end_of_a_value_is_kept() {
        let text = "%NAME%\nfoo\n\n%DESC%\nfrom Windows\r\n\n";
        let mut record = Record::parse(RecordKind::Desc, text).unwrap();
        assert_eq!(record.render(), text);

        record.set("REASON", vec!["1".to_owned()]).unwrap();
        assert!(record.render().contains("from Windows\r\n"));
    }

    #[test]
    fn a_header_or_a_blank_line_with_a_carriage_return_is_refused() {
        for (text, line) in [("%NAME%\r\nfoo\n\n", 1), ("%NAME%\nfoo\n\r\n", 3)] {
            let error = Record::parse(RecordKind::Desc, text).unwrap_err();
            assert!(
                matches!(error, RecordError::CarriageReturn { line: at } if at == line),
                "got {error:?}"
            );
        }
    }

    #[test]
    fn keeps_values_verbatim() {
        let record = Record::parse(RecordKind::Desc, DESC).unwrap();
        assert_eq!(record.get("DEPENDS").unwrap(), ["bar".to_owned(), "baz>=2".to_owned()]);
        assert_eq!(record.get("MISSING"), None);
    }

    /// This is the measured reason this module exists. A `(null)` backup hash is a value
    /// like any other here, while `alpm-db`'s typed parse discards the whole entry.
    #[test]
    fn preserves_a_null_backup_hash() {
        let files = "%BACKUP%\netc/gdm/PostSession/Default\t(null)\n\n";
        let record = Record::parse(RecordKind::Files, files).unwrap();
        assert_eq!(record.render(), files);
    }

    /// This is the other measured reason. A URL must survive untouched, not be normalized by
    /// a URL parser with opinions about trailing slashes.
    #[test]
    fn preserves_a_url_without_a_trailing_slash() {
        let desc = "%URL%\nhttps://archlinux.org\n\n";
        assert_eq!(Record::parse(RecordKind::Desc, desc).unwrap().render(), desc);
    }

    /// An empty scalar is a header and the line that ends the section. It is inserted at its
    /// canonical position, and it reads back as the same record.
    #[test]
    fn set_empty_writes_a_section_with_no_value() {
        let mut record = Record::parse(RecordKind::Desc, "%NAME%\nfoo\n\n%ARCH%\nany\n\n").unwrap();
        record.set_empty("URL").unwrap();
        let rendered = record.render();

        assert_eq!(rendered, "%NAME%\nfoo\n\n%URL%\n\n%ARCH%\nany\n\n");
        assert_eq!(Record::parse(RecordKind::Desc, &rendered).unwrap().render(), rendered);
        assert!(record.set_empty("A%B").is_err(), "the keyword is still checked");
    }

    /// pacman's own spelling of an empty scalar holds one more empty line. It reads as the
    /// same section with no value.
    #[test]
    fn reads_pacmans_empty_scalar_as_a_section_with_no_value() {
        let record = Record::parse(RecordKind::Desc, "%URL%\n\n\n%ARCH%\nany\n\n").unwrap();
        assert_eq!(record.get("URL"), Some(&[][..]));
    }

    #[test]
    fn an_empty_file_round_trips() {
        // On a real system, seven packages ship a zero-byte `files`.
        let record = Record::parse(RecordKind::Files, "").unwrap();
        assert!(record.sections().is_empty());
        assert_eq!(record.render(), "");
    }

    /// A file truncated before its final blank line still parses. Rendering repairs the
    /// missing terminator rather than propagating it.
    #[test]
    fn closes_a_section_at_end_of_input() {
        let record = Record::parse(RecordKind::Desc, "%NAME%\nfoo\n").unwrap();
        assert_eq!(record.get("NAME").unwrap(), ["foo".to_owned()]);
        assert_eq!(record.render(), "%NAME%\nfoo\n\n");
    }

    #[test]
    fn set_replaces_in_place_without_moving_the_section() {
        let mut record = Record::parse(RecordKind::Desc, DESC).unwrap();
        record.set("VERSION", vec!["2.0.0-1".to_owned()]).unwrap();
        assert_eq!(
            record.render(),
            "%NAME%\nfoo\n\n%VERSION%\n2.0.0-1\n\n%DEPENDS%\nbar\nbaz>=2\n\n"
        );
    }

    /// This is the `pacman -D --asdeps` path. A `%REASON%` section that was not there must
    /// land where libalpm would have put it, between `%SIZE%` and `%GROUPS%`.
    #[test]
    fn set_inserts_at_the_canonical_position() {
        let text = "%NAME%\nfoo\n\n%SIZE%\n10\n\n%GROUPS%\ng\n\n%DEPENDS%\nbar\n\n";
        let mut record = Record::parse(RecordKind::Desc, text).unwrap();
        record.set("REASON", vec!["1".to_owned()]).unwrap();
        assert_eq!(
            record.render(),
            "%NAME%\nfoo\n\n%SIZE%\n10\n\n%REASON%\n1\n\n%GROUPS%\ng\n\n%DEPENDS%\nbar\n\n"
        );
    }

    #[test]
    fn set_inserts_before_every_later_section_even_when_the_neighbour_is_absent() {
        let mut record =
            Record::parse(RecordKind::Desc, "%NAME%\nfoo\n\n%PROVIDES%\np\n\n").unwrap();
        record.set("DEPENDS", vec!["bar".to_owned()]).unwrap();
        assert_eq!(record.render(), "%NAME%\nfoo\n\n%DEPENDS%\nbar\n\n%PROVIDES%\np\n\n");
    }

    /// A section keyword this build does not know still round-trips. It has no canonical
    /// position, so it is appended.
    #[test]
    fn an_unknown_section_is_preserved_and_appended() {
        let text = "%NAME%\nfoo\n\n%FROM_THE_FUTURE%\nx\n\n";
        let mut record = Record::parse(RecordKind::Desc, text).unwrap();
        assert_eq!(record.render(), text);
        record.set("VERSION", vec!["1-1".to_owned()]).unwrap();
        assert_eq!(record.render(), "%NAME%\nfoo\n\n%VERSION%\n1-1\n\n%FROM_THE_FUTURE%\nx\n\n");
    }

    /// libalpm never writes an empty section. Setting one to nothing must therefore remove
    /// it rather than emit a bare header.
    #[test]
    fn setting_no_values_removes_the_section() {
        let mut record = Record::parse(RecordKind::Desc, DESC).unwrap();
        record.set("DEPENDS", Vec::new()).unwrap();
        assert_eq!(record.render(), "%NAME%\nfoo\n\n%VERSION%\n1.0.0-1\n\n");
    }

    #[test]
    fn remove_reports_whether_it_did_anything() {
        let mut record = Record::parse(RecordKind::Desc, DESC).unwrap();
        assert!(record.remove("DEPENDS"));
        assert!(!record.remove("DEPENDS"));
    }

    #[test]
    fn refuses_a_value_before_any_section() {
        let err = Record::parse(RecordKind::Desc, "stray\n%NAME%\nfoo\n\n").unwrap_err();
        assert!(matches!(err, RecordError::ValueOutsideSection { line: 1, .. }), "got {err:?}");
    }

    /// Keeping one of the two would be a silent choice about which data to lose.
    #[test]
    fn refuses_a_duplicated_section() {
        let err = Record::parse(RecordKind::Desc, "%NAME%\nfoo\n\n%NAME%\nbar\n\n").unwrap_err();
        assert!(matches!(err, RecordError::DuplicateSection { line: 4, .. }), "got {err:?}");
    }

    /// A duplicate separated by no blank line is still a duplicate.
    #[test]
    fn refuses_a_duplicated_section_without_a_separator() {
        let err = Record::parse(RecordKind::Desc, "%NAME%\nfoo\n%NAME%\nbar\n").unwrap_err();
        assert!(matches!(err, RecordError::DuplicateSection { .. }), "got {err:?}");
    }

    #[test]
    fn error_messages_do_not_echo_a_whole_hostile_line() {
        let text = format!("{}\n%NAME%\nfoo\n\n", "x".repeat(10_000));
        let err = Record::parse(RecordKind::Desc, &text).unwrap_err();
        assert!(err.to_string().len() < 200, "error message was not truncated");
    }

    /// Repeated blank lines are separators, not values, so they collapse on render. This is
    /// the one shape where round-tripping is deliberately not the identity. It is also a
    /// shape libalpm cannot produce.
    #[test]
    fn extra_blank_lines_are_separators() {
        let record =
            Record::parse(RecordKind::Desc, "%NAME%\nfoo\n\n\n\n%VERSION%\n1-1\n\n").unwrap();
        assert_eq!(record.render(), "%NAME%\nfoo\n\n%VERSION%\n1-1\n\n");
    }

    /// Every value the format cannot hold is refused, and the record is left unchanged. Each
    /// of these would otherwise change what the file says on the next read.
    #[test]
    fn a_value_the_format_cannot_hold_is_refused() {
        let mut record = Record::new(RecordKind::Desc);
        record.set("GROUPS", vec!["base".to_owned()]).unwrap();

        for value in ["", "a\nb", "a\r", "a\rb", "%REASON%", "%FILES%"] {
            let error = record.set("GROUPS", vec!["ok".to_owned(), value.to_owned()]).unwrap_err();
            assert!(
                matches!(error, RecordError::UnrepresentableValue { .. }),
                "{value:?}: got {error:?}"
            );
        }
        assert_eq!(record.get("GROUPS"), Some(["base".to_owned()].as_slice()));
    }

    /// The shape a package can use to set its own install reason: a group named `%REASON%`,
    /// then `1`. Written, it would read back with no groups and `%REASON%` set to 1.
    #[test]
    fn a_group_named_like_a_section_cannot_forge_one() {
        let mut record = Record::new(RecordKind::Desc);
        let error = record.set("GROUPS", vec!["%REASON%".to_owned(), "1".to_owned()]).unwrap_err();
        assert!(matches!(error, RecordError::UnrepresentableValue { .. }), "got {error:?}");
        assert!(record.get("REASON").is_none());
    }

    /// libalpm reads each line as a C string. For it, `%REASON%`, a NUL, then any text is the
    /// header `%REASON%`, so the next value would be the install reason. piko's own reader sees
    /// one value there, which is why the header test alone does not refuse it.
    #[test]
    fn a_value_holding_a_nul_cannot_forge_a_section_for_a_c_string_reader() {
        let mut record = Record::new(RecordKind::Desc);
        for value in ["%REASON%\0x", "a\0b", "\0"] {
            let error = record.set("GROUPS", vec![value.to_owned(), "1".to_owned()]).unwrap_err();
            assert!(
                matches!(error, RecordError::UnrepresentableValue { .. }),
                "{value:?}: got {error:?}"
            );
        }
        assert!(record.sections().is_empty());
        assert!(matches!(
            Section::new("GROUPS\0", Vec::new()),
            Err(RecordError::InvalidKeyword { .. })
        ));
    }

    /// Values that only look unusual still fit: a `%` that does not open and close a keyword,
    /// `%%` (an empty keyword is none), a tab as in a `%BACKUP%` line.
    #[test]
    fn a_value_the_format_can_hold_round_trips() {
        let values = ["100%", "%%", "a%b%", "etc/foo.conf\t(null)", " leading space"];
        let mut record = Record::new(RecordKind::Files);
        record.set("BACKUP", values.iter().map(|value| (*value).to_owned()).collect()).unwrap();

        let reread = Record::parse(RecordKind::Files, &record.render()).unwrap();
        assert_eq!(reread.get("BACKUP").unwrap(), values.map(str::to_owned).as_slice());
    }

    #[test]
    fn a_keyword_that_cannot_be_a_header_is_refused() {
        let mut record = Record::new(RecordKind::Desc);
        for keyword in ["", "A%B", "A\nB"] {
            let error = record.set(keyword, vec!["x".to_owned()]).unwrap_err();
            assert!(matches!(error, RecordError::InvalidKeyword { .. }), "{keyword:?}: {error:?}");
        }
    }
}
