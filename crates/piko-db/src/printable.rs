//! Text from outside piko, made safe to print on a terminal.
//!
//! A package, a server and a file on disk all choose bytes that piko later prints: a member
//! path, a `.PKGINFO` value quoted in a parse error, a server's message. An escape sequence
//! among them could rewrite what the terminal shows, set its title, or write its clipboard. A
//! line break could print a line piko never wrote. So every such value is escaped before it
//! reaches a message.

use std::path::PathBuf;

/// `text` with every control character and every bidirectional formatting character written as
/// an escape.
///
/// Everything else is kept as it reads, so an ordinary path or message is unchanged.
#[must_use]
pub fn printable(text: &str) -> String {
    escape(text, false)
}

/// `text` escaped as [`printable`] does, except that a line feed is kept.
///
/// This is for a message that is several lines by design. A parse error from an upstream parser
/// quotes the input on one line and marks the column on the next. Its line feeds are its format,
/// and a line feed alone cannot move the cursor back over a line already written. A carriage
/// return can, so it is escaped here too.
#[must_use]
pub fn printable_lines(text: &str) -> String {
    escape(text, true)
}

/// The first 32 characters of `text`, with `…` after them if `text` is longer.
///
/// For content a file chose, quoted in an error: a hostile file cannot flood the message.
#[must_use]
pub fn excerpt(text: &str) -> String {
    cut(text, 32)
}

/// The most characters of a value that [`quoted`] keeps.
const QUOTED: usize = 256;

/// A value line as an error keeps it: whole up to 256 characters, then cut with `…`.
///
/// The bound leaves a package relation and a keyword whole, and stops a file from making an error
/// as large as itself.
pub(crate) fn quoted(text: &str) -> String {
    cut(text, QUOTED)
}

/// A path as an error keeps it: whole up to 4096 characters, then cut with `…`.
///
/// Linux opens no longer path (`PATH_MAX`), so a path that is cut names nothing on disk.
pub(crate) fn quoted_path(path: &str) -> PathBuf {
    PathBuf::from(cut(path, 4096))
}

/// `error` without the copy of a long value that it holds.
///
/// Several `alpm-types` errors hold the text they refused. A caller that names the value next to
/// the error keeps it through [`quoted`], and this bounds the second copy. A short error is
/// returned as it is. In a longer one, each long line is cut, so the lines that say what was
/// expected stay.
pub(crate) fn bounded(error: alpm_types::Error) -> alpm_types::Error {
    use alpm_types::Error;

    let text = match error {
        Error::RegexDoesNotMatch { value, regex_type, regex } => {
            return Error::RegexDoesNotMatch { value: quoted(&value), regex_type, regex };
        }
        Error::ParseError(text) => text,
        other => {
            let text = other.to_string();
            if text.len() <= QUOTED.saturating_mul(4) {
                return other;
            }
            text
        }
    };
    Error::ParseError(text.lines().map(quoted).collect::<Vec<_>>().join("\n"))
}

/// The first `max` characters of `text`, with `…` after them if `text` is longer.
fn cut(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((index, _)) => {
            let head = text.get(..index).unwrap_or_default();
            format!("{head}…")
        }
        None => text.to_owned(),
    }
}

/// Escapes every control character and every bidirectional formatting character in `text`,
/// except a line feed when `keep_line_feed` is set.
fn escape(text: &str, keep_line_feed: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        let kept = keep_line_feed && character == '\n';
        if !kept && (character.is_control() || is_bidi_control(character)) {
            out.extend(character.escape_debug());
        } else {
            out.push(character);
        }
    }
    out
}

/// `path`, converted to text and escaped as [`printable`] does.
#[must_use]
pub fn printable_path(path: &std::path::Path) -> String {
    printable(&path.to_string_lossy())
}

/// Whether `character` changes the direction the text around it is shown in.
const fn is_bidi_control(character: char) -> bool {
    matches!(character, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A message is kept as it reads, except what could drive a terminal.
    #[test]
    fn printable_escapes_what_could_drive_a_terminal() {
        assert_eq!(printable("connection reset: \"core.db\""), "connection reset: \"core.db\"");
        assert_eq!(printable("é ok"), "é ok");
        assert_eq!(printable("a\u{1b}]52;c;cHduZWQ=\u{7}b"), "a\\u{1b}]52;c;cHduZWQ=\\u{7}b");
        assert_eq!(printable("one\nWarning: two"), "one\\nWarning: two");
        assert_eq!(printable("\u{9b}31m"), "\\u{9b}31m");
        assert_eq!(printable("abc\u{202e}fed"), "abc\\u{202e}fed");
    }

    /// A multi-line message keeps its lines, and loses everything else that could drive a
    /// terminal.
    #[test]
    fn printable_lines_keeps_only_the_line_feed() {
        assert_eq!(printable_lines("line 1\n   ^ here"), "line 1\n   ^ here");
        assert_eq!(
            printable_lines("a\u{1b}]52;c;cHduZWQ=\u{7}\rb\n"),
            "a\\u{1b}]52;c;cHduZWQ=\\u{7}\\rb\n"
        );
        assert_eq!(printable_lines("abc\u{202e}fed"), "abc\\u{202e}fed");
    }

    /// Each error keeps a bounded copy of the value, and the lines that say what was expected.
    #[test]
    fn an_upstream_error_keeps_no_copy_of_a_long_value() {
        let long = "a".repeat(100_000);
        let refused = [
            format!("{long} ").parse::<alpm_types::PackageRelation>().map(drop),
            format!("-{long}").parse::<alpm_types::Name>().map(drop),
            format!("{long} AND").parse::<alpm_types::License>().map(drop),
            format!("{long}/b").parse::<alpm_types::Packager>().map(drop),
        ];
        for error in refused.into_iter().filter_map(Result::err) {
            let text = bounded(error).to_string();
            assert!(text.len() < 4096, "{} bytes", text.len());
        }

        let short = "foo bar".parse::<alpm_types::PackageRelation>().map(drop);
        let rendered = short.as_ref().map_err(ToString::to_string).err();
        assert!(rendered.is_some());
        assert_eq!(short.map_err(|error| bounded(error).to_string()).err(), rendered);
    }

    #[test]
    fn a_path_is_escaped_the_same_way() {
        assert_eq!(printable_path(std::path::Path::new("usr/bin/ls")), "usr/bin/ls");
        assert_eq!(printable_path(std::path::Path::new("usr/\u{1b}[2J")), "usr/\\u{1b}[2J");
    }
}
