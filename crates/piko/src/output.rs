//! Error reporting and the value renderers every subcommand's output is built from.
//!
//! Nothing here reads the database. These turn values that are already in hand into the exact
//! bytes pacman would have printed. That is what makes `piko list`/`piko files`/`piko conf`
//! diffable against `pacman -Q`/`pacman -Ql`/`pacman-conf`.

use piko_db::config::{CleanMethod, DbUsage, SigLevel};

use crate::i18n::{caused_by, error, tr, warning};

/// Prints an error and its whole cause chain.
///
/// Without the chain, "failed to parse .../desc" would omit the reason it failed to parse.
pub fn report(error: &(dyn std::error::Error + 'static)) {
    write_report(&mut std::io::stderr().lock(), error);
}

/// [`report`], into a writer rather than straight to stderr.
///
/// This serves a caller that produces its diagnostics somewhere it must not print from. That
/// means off the main thread, or behind a live progress row. It renders here and prints later,
/// so one error's cause chain stays whole and two cannot interleave.
///
/// Write failures are dropped. This is the reporting path; a caller whose stderr is gone has
/// nowhere left to say so.
///
/// Every message in the chain is escaped by [`piko_db::printable_lines`]. An error from an
/// upstream parser quotes the bytes it refused, and those bytes came from a mirror or a
/// package.
pub fn write_report(out: &mut impl std::io::Write, failure: &(dyn std::error::Error + 'static)) {
    let text = piko_db::printable_lines(&describe(failure));
    let _ = writeln!(out, "{}", error(&text));
    write_causes(out, failure.source());
}

/// Writes a "Caused by" line for `source` and for each cause under it.
fn write_causes(
    out: &mut impl std::io::Write,
    mut source: Option<&(dyn std::error::Error + 'static)>,
) {
    while let Some(cause) = source {
        let text = piko_db::printable_lines(&describe(cause));
        let _ = writeln!(out, "  {}", caused_by(&text));
        source = cause.source();
    }
}

/// One error of a cause chain, in the language of the user.
///
/// An error whose type has a message renders through the catalog. Any other renders as its
/// `Display`, which for an error of another library is English.
pub fn describe(error: &(dyn std::error::Error + 'static)) -> String {
    if let Some(error) = error.downcast_ref::<piko_db::Error>() {
        return crate::i18n::localized(error);
    }
    if let Some(crate::error::Error::Db(error)) = error.downcast_ref::<crate::error::Error>() {
        return crate::i18n::localized(error);
    }
    // `piko_txn::Error` holds a `piko_db::Error` behind a `Box` or an `Arc`, and its source is
    // the pointer, not the error it points to.
    if let Some(error) = error.downcast_ref::<Box<piko_db::Error>>() {
        return crate::i18n::localized(&**error);
    }
    if let Some(error) = error.downcast_ref::<std::sync::Arc<piko_db::Error>>() {
        return crate::i18n::localized(&**error);
    }
    if let Some(error) = error.downcast_ref::<piko_txn::Error>() {
        return crate::i18n::localized(error);
    }
    if let Some(problem) = error.downcast_ref::<piko_txn::history::Problem>() {
        return crate::i18n::localized(problem);
    }
    if let Some(failure) = error.downcast_ref::<piko_txn::session::UndoFailure>() {
        return crate::i18n::localized(failure);
    }
    if let Some(error) = error.downcast_ref::<piko_net::Error>() {
        return crate::i18n::localized(error);
    }
    if let Some(error) = error.downcast_ref::<piko_db_write::Error>() {
        return crate::i18n::localized(error);
    }
    if let Some(error) = error.downcast_ref::<piko_db_write::RecordError>() {
        return crate::i18n::localized(error);
    }
    if let Some(error) = error.downcast_ref::<piko_sig::Error>() {
        return crate::i18n::localized(error);
    }
    if let Some(error) = error.downcast_ref::<piko_sig::DatabaseRefusal>() {
        return crate::i18n::localized(error);
    }
    if let Some(crate::error::Error::DatabaseRefused(error)) =
        error.downcast_ref::<crate::error::Error>()
    {
        return crate::i18n::localized(error);
    }
    if let Some(error) = error.downcast_ref::<piko_sig_write::Error>() {
        return crate::i18n::localized(error);
    }
    if let Some(error) = error.downcast_ref::<piko_db::local::SchemaVersionError>() {
        return crate::i18n::localized(error);
    }
    if let Some(error) = error.downcast_ref::<piko_db::repo::RepoNameError>() {
        return crate::i18n::localized(error);
    }
    error.to_string()
}

/// Prints `message` on stderr as a warning, escaped by [`piko_db::printable_lines`].
///
/// A diagnostic can quote a database member, a parse error, or a server's answer. None of
/// these is text piko wrote.
pub fn warn(message: impl std::fmt::Display) {
    eprintln!("{}", warning(&piko_db::printable_lines(&message.to_string())));
}

/// [`warn`], followed by `cause` and its whole cause chain.
pub fn warn_caused_by(message: impl std::fmt::Display, cause: &(dyn std::error::Error + 'static)) {
    warn(message);
    write_causes(&mut std::io::stderr().lock(), Some(cause));
}

/// `text`, followed by the spaces that bring it to `width` displayed columns.
///
/// For a column that can hold a group name, a repository name, a translated word or a name read
/// from the log. Such a text can hold characters of two bytes, or of two columns, and
/// `{:<width$}` counts characters.
pub fn padded(text: &str, width: usize) -> String {
    let missing = width.saturating_sub(console::measure_text_width(text));
    format!("{text}{}", " ".repeat(missing))
}

/// `value` as text, escaped by [`fn@piko_db::printable`].
///
/// For a value a package, a mirror or a key chose, printed on one line of output: a
/// description, a URL, a file path, a user ID.
pub fn escaped(value: impl std::fmt::Display) -> String {
    piko_db::printable(&value.to_string())
}

/// Reports how many diagnostics the `max_diagnostics` bound withheld, if any.
///
/// Printed rather than swallowed so the output is never mistaken for the complete list.
pub fn report_dropped_diagnostics(dropped: usize) {
    if dropped > 0 {
        eprintln!("{}", warning(&tr!("cli-problems-not-shown", count = dropped)));
    }
}

/// Writes `result`, turning an I/O failure into an exit code rather than a panic.
///
/// Every path is fully qualified, so a call site needs nothing in scope but [`std::io::Write`]
/// (which `writeln!` itself requires). The macro is used from every `cmd` module.
macro_rules! emit {
    ($out:expr, $($arg:tt)*) => {
        if let Err(error) = ::std::writeln!($out, $($arg)*) {
            if error.kind() == ::std::io::ErrorKind::BrokenPipe {
                return ::std::process::ExitCode::SUCCESS;
            }
            $crate::i18n::print_error!("cli-write-failed", error = error.to_string());
            return ::std::process::ExitCode::FAILURE;
        }
    };
}

pub(crate) use emit;

/// Reads one answer line from stdin into `line`, and returns how many bytes it read. A closed
/// stdin or a read error returns 0.
///
/// When stdin is a terminal, the input typed before the question is discarded first, as
/// pacman's `flush_term_input` does before each question. A key pressed while the plan was
/// resolved or a package downloaded is not an answer to a question the user had not seen. An
/// Enter typed early would otherwise accept the transaction, since the default answer is yes.
fn read_answer(line: &mut String) -> usize {
    let stdin = std::io::stdin();
    if rustix::termios::isatty(&stdin) {
        // A failure keeps the typed input, which is what happens without a terminal anyway.
        let _ = rustix::termios::tcflush(&stdin, rustix::termios::QueueSelector::IFlush);
    }
    stdin.read_line(line).unwrap_or(0)
}

/// Prints `prompt` and waits for a yes/no answer, defaulting to `default` on an empty line.
///
/// This is pacman's `question` (`util.c:1705`). Its two wrappers differ by exactly this
/// parameter. `yesno` passes a preset of 1, `noyes` a preset of 0. piko needs both. The
/// transaction prompts are `yesno`. The `HoldPkg` guard is `noyes` (see
/// [`crate::cmd::removal::hold_allows`]). The default is a parameter here rather than two
/// near-identical functions.
///
/// An empty line (the user just pressed Enter) answers `default`. `y`/`yes`, or a word of the
/// language that means yes, accepts, and anything else declines, both case-insensitively. A closed or empty stdin is treated as a
/// decline rather than as `default`. `read_line` returning zero bytes signals this; an
/// answered Enter never does that, since it always yields at least the newline. An unattended
/// run should refuse to proceed, not silently proceed because nobody was there to answer.
/// pacman ends `question` the same way, with a bare `return 0` after the read.
///
/// `out` is flushed before the prompt is written to it. So the plan already printed there is
/// visible first, even though `out` may be a buffered writer.
pub fn confirm(out: &mut impl std::io::Write, prompt: &str, default: bool) -> bool {
    if write!(out, "{prompt}").and_then(|()| out.flush()).is_err() {
        return false;
    }
    let mut line = String::new();
    if read_answer(&mut line) == 0 {
        return false;
    }
    let answer = line.trim();
    if answer.is_empty() {
        return default;
    }
    crate::i18n::is_yes(answer)
}

/// Prints `prompt` and waits for a 1-based choice among `count`, returning a 0-based index.
///
/// This is pacman's numbered-question reader, the one `ALPM_QUESTION_SELECT_PROVIDER` is put
/// through. The list is numbered from 1 as pacman prints it. The answer comes back as an
/// index into the list the caller rendered. `default` is what an absent answer takes. Callers
/// set it to 0, libalpm's own `use_index = 0`, the first candidate in repository priority
/// order.
///
/// An empty line answers `default`. **A closed or empty stdin answers `default` too**, and
/// that is the one place this differs from [`confirm`], which declines. The two questions
/// differ in what an absent answer can mean. A confirmation has a "do nothing" answer, and an
/// unattended run should take it. This one has none. Something must satisfy the dependency,
/// and every candidate on the list yields a valid plan. The whole plan is still printed and
/// confirmed afterwards. Refusing here would fail an unattended run over a question whose
/// default is exactly what a system that configured nothing already got.
///
/// An unparseable or out-of-range answer says so and asks again, as pacman does. That loop
/// ends on its own: a closed stdin returns `default` rather than looping, so only someone
/// typing can keep it going.
///
/// `out` is flushed before the prompt is written to it. So the list already printed there is
/// visible first, even when `out` is buffered.
pub fn select(out: &mut impl std::io::Write, prompt: &str, count: usize, default: usize) -> usize {
    if count == 0 {
        return default;
    }
    loop {
        if write!(out, "{prompt}").and_then(|()| out.flush()).is_err() {
            return default;
        }
        let mut line = String::new();
        if read_answer(&mut line) == 0 {
            return default;
        }
        match parse_selection(&line, count) {
            Selection::Answered(index) => return index,
            Selection::Empty => return default,
            Selection::Invalid => {
                eprintln!("{}", tr!("cli-invalid-number", count = count));
            }
        }
    }
}

/// Prints `prompt` and waits for a selection among `count` numbered entries.
///
/// Returns one flag per entry, in the order the caller rendered them. `true` keeps that entry.
/// This is pacman's `multiselect_question`, the reader `pacman -S <group>` puts its member list
/// through.
///
/// The grammar is `multiselect_parse`'s. A space or a comma separates the answer's tokens.
/// Each token is a 1-based number, or an `N-M` range. A `^` prefix on a token excludes rather
/// than includes.
///
/// Every entry starts selected. So a line of exclusions alone means "all but these". A line
/// that opens with an inclusion clears the selection first, and so means "only these". A later
/// exclusion still applies over it.
///
/// An empty line keeps everything. A closed or empty stdin keeps everything too. That is
/// [`select`]'s rule, for the reason written there, rather than [`confirm`]'s refusal. An
/// unparseable or out-of-range line says so and asks again. That loop ends on its own, because
/// a closed stdin returns.
///
/// This grammar lives in the frontend on purpose. It is a way of typing a set at a terminal.
/// It is not a rule about what a group means. A graphical frontend renders the same question
/// as checkboxes, and parses no text at all. What a group expands to, and what an answer does
/// to it, are `piko_db::solve`'s (`GroupTarget`, `Request::choose_group`).
pub fn multiselect(out: &mut impl std::io::Write, prompt: &str, count: usize) -> Box<[bool]> {
    ask_selection(out, prompt, count, true, parse_multiselect)
}

/// Asks as [`multiselect`] does, for an act that nothing calls for: no answer selects nothing.
///
/// An empty line and a closed stdin select nothing, as [`confirm`] declines. A word that means yes
/// selects every entry, and any other answer with no number declines. A line with a number has the
/// grammar of [`multiselect`].
pub fn multiselect_or_none(
    out: &mut impl std::io::Write,
    prompt: &str,
    count: usize,
) -> Box<[bool]> {
    ask_selection(out, prompt, count, false, parse_multiselect_or_none)
}

/// Asks until `parse` reads the answer. `absent` is the flag of each entry when nobody answers.
fn ask_selection(
    out: &mut impl std::io::Write,
    prompt: &str,
    count: usize,
    absent: bool,
    parse: fn(&str, usize) -> Option<Box<[bool]>>,
) -> Box<[bool]> {
    if count == 0 {
        return Box::default();
    }
    loop {
        if write!(out, "{prompt}").and_then(|()| out.flush()).is_err() {
            return vec![absent; count].into();
        }
        let mut line = String::new();
        if read_answer(&mut line) == 0 {
            return vec![absent; count].into();
        }
        if let Some(selected) = parse(&line, count) {
            return selected;
        }
        eprintln!("{}", tr!("cli-invalid-selection", count = count));
    }
}

/// Prints `prompt` and waits for one of `letters`, returning the index of the one answered.
///
/// `letters` are the accepted answers, in the order the prompt lists them. Each is one ASCII
/// letter, read case-insensitively. The answer comes back as an index into that list.
///
/// **There is no default.** [`confirm`] has a "do nothing" answer and [`select`] has a first
/// candidate; this question has neither. Removing a file, overwriting one and merging two are
/// three different irreversible acts, and an empty line names none of them. So an empty line
/// asks again, as an out-of-range answer does in [`select`].
///
/// **A closed or empty stdin answers `on_eof`**, which callers set to the letter that quits.
/// That is [`confirm`]'s refusal rather than [`select`]'s default, and for a stronger reason:
/// this prompt runs once per entry of a list. Taking "skip" for every one would walk the whole
/// list and exit zero, which reads the same as having resolved it.
///
/// The letters are a way of typing a choice at a terminal, like [`multiselect`]'s grammar. What
/// each choice does to the two files is `piko_txn::merge::apply`'s.
///
/// `out` is flushed before the prompt is written to it, as in the three prompts above.
pub fn choose(
    out: &mut impl std::io::Write,
    prompt: &str,
    letters: &[char],
    on_eof: usize,
) -> usize {
    if letters.is_empty() {
        return on_eof;
    }
    loop {
        if write!(out, "{prompt}").and_then(|()| out.flush()).is_err() {
            return on_eof;
        }
        let mut line = String::new();
        if read_answer(&mut line) == 0 {
            return on_eof;
        }
        if let Some(index) = parse_letter(&line, letters) {
            return index;
        }
        let spelled: Vec<String> = letters.iter().map(char::to_string).collect();
        eprintln!("{}", tr!("cli-invalid-letter", letters = spelled.join(", ")));
    }
}

/// Reads one answered line of [`choose`], or `None` if it named no letter.
///
/// Split out so the grammar is testable without a terminal, as [`parse_selection`] is.
fn parse_letter(line: &str, letters: &[char]) -> Option<usize> {
    let mut characters = line.trim().chars();
    let typed = characters.next()?;
    // One letter and nothing else. `rr` and `r x` name no single choice, and guessing at one
    // would guess at an irreversible act.
    if characters.next().is_some() {
        return None;
    }
    letters.iter().position(|letter| letter.eq_ignore_ascii_case(&typed))
}

/// Reads one answered line of [`multiselect`], or `None` if it was malformed.
///
/// Split out from [`multiselect`] so the grammar is testable without a terminal.
fn parse_multiselect(line: &str, count: usize) -> Option<Box<[bool]>> {
    let mut selected = vec![true; count];
    let mut first = true;
    for token in line.split([' ', ',', '\t', '\n', '\r']).filter(|token| !token.is_empty()) {
        let include = !token.starts_with('^');
        let body = token.strip_prefix('^').unwrap_or(token);
        // A first token that includes means the line lists what to keep. So nothing is kept
        // until that line says so. A line of exclusions alone leaves the full selection
        // standing.
        if include && first {
            selected.iter_mut().for_each(|keep| *keep = false);
        }
        first = false;

        // The split looks for a `-` after the first character. That keeps the range separator
        // apart from a leading sign. A negative bound fails the parse below either way.
        let (start, end) = match body.get(1..).and_then(|rest| rest.find('-')) {
            Some(offset) => {
                let at = offset.saturating_add(1);
                (body.get(..at)?, body.get(at.saturating_add(1)..)?)
            }
            None => (body, body),
        };
        let start: usize = start.trim().parse().ok()?;
        let end: usize = end.trim().parse().ok()?;
        if start < 1 || end > count || start > end {
            return None;
        }
        for index in start..=end {
            *selected.get_mut(index.saturating_sub(1))? = include;
        }
    }
    Some(selected.into())
}

/// Reads one answered line of [`multiselect_or_none`], or `None` if it was malformed.
fn parse_multiselect_or_none(line: &str, count: usize) -> Option<Box<[bool]>> {
    if line.contains(|character: char| character.is_ascii_digit()) {
        return parse_multiselect(line, count);
    }
    Some(vec![crate::i18n::is_yes(line.trim()); count].into())
}

/// What one answered line of [`select`] meant.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Selection {
    /// A number in range, as a 0-based index.
    Answered(usize),
    /// Nothing was typed, so the caller's default stands.
    Empty,
    /// Not a number, or outside `1..=count`.
    Invalid,
}

/// Reads one answered line. This is split out from [`select`] so the decision is testable
/// without a terminal. [`select`] itself is only the loop and the I/O around this.
fn parse_selection(line: &str, count: usize) -> Selection {
    let answer = line.trim();
    if answer.is_empty() {
        return Selection::Empty;
    }
    // Parsed as `usize`, so the parse rejects a negative answer rather than the range test
    // below. An answer larger than `usize` is rejected too, instead of wrapping into range.
    match answer.parse::<usize>() {
        Ok(number) if (1..=count).contains(&number) => {
            Selection::Answered(number.saturating_sub(1))
        }
        _ => Selection::Invalid,
    }
}

/// Renders `method` as the `CleanMethod` keyword(s) that produced it, mirroring
/// `show_cleanmethod` in `pacman-conf.c`.
pub fn clean_method_lines(method: CleanMethod) -> Vec<&'static str> {
    let mut lines = Vec::new();
    if method.contains(CleanMethod::KEEP_INSTALLED) {
        lines.push("KeepInstalled");
    }
    if method.contains(CleanMethod::KEEP_CURRENT) {
        lines.push("KeepCurrent");
    }
    lines
}

/// Renders `usage` as the `Usage` keyword(s) that produced it, mirroring `show_usage` in
/// `pacman-conf.c`.
pub fn usage_lines(usage: DbUsage) -> Vec<&'static str> {
    if usage == DbUsage::ALL {
        return vec!["All"];
    }
    let mut lines = Vec::new();
    if usage.contains(DbUsage::SYNC) {
        lines.push("Sync");
    }
    if usage.contains(DbUsage::SEARCH) {
        lines.push("Search");
    }
    if usage.contains(DbUsage::INSTALL) {
        lines.push("Install");
    }
    if usage.contains(DbUsage::UPGRADE) {
        lines.push("Upgrade");
    }
    lines
}

/// Renders `level` as the `SigLevel` keyword(s) that produced it, mirroring `show_siglevel` in
/// `pacman-conf.c`.
///
/// Returns nothing for `SigLevel::USE_DEFAULT`, matching `pacman-conf`'s own "do not print an
/// unresolved LocalFileSigLevel/RemoteFileSigLevel" behavior. That sentinel means "inherit
/// dynamically"; nothing was actually configured.
pub fn sig_level_lines(level: SigLevel, package_only: bool) -> Vec<&'static str> {
    if level == SigLevel::USE_DEFAULT {
        return Vec::new();
    }

    let mut lines = Vec::new();
    if level.contains(SigLevel::PACKAGE) {
        lines.push(if level.contains(SigLevel::PACKAGE_OPTIONAL) {
            "PackageOptional"
        } else {
            "PackageRequired"
        });
        lines.push(if level.contains(SigLevel::PACKAGE_UNKNOWN_OK) {
            "PackageTrustAll"
        } else {
            "PackageTrustedOnly"
        });
    } else {
        lines.push("PackageNever");
    }

    if package_only {
        return lines;
    }

    if level.contains(SigLevel::DATABASE) {
        lines.push(if level.contains(SigLevel::DATABASE_OPTIONAL) {
            "DatabaseOptional"
        } else {
            "DatabaseRequired"
        });
        lines.push(if level.contains(SigLevel::DATABASE_UNKNOWN_OK) {
            "DatabaseTrustAll"
        } else {
            "DatabaseTrustedOnly"
        });
    } else {
        lines.push("DatabaseNever");
    }

    lines
}

/// Renders a list as a space-separated line, or `None` when empty, as pacman does.
pub fn join<T: ToString>(items: &[T]) -> String {
    if items.is_empty() {
        return crate::style::none();
    }
    items.iter().map(ToString::to_string).collect::<Vec<_>>().join("  ")
}

/// Renders a byte count using binary (1024-based) units, e.g. `"5.04 MiB"`, in the language
/// of this process: the decimal mark and the unit names are the catalog's.
///
/// The prefixes are pacman's, and the unit rule is not: this changes unit at 1024 and prints a
/// byte count bare, where pacman's `humanize_size` changes unit only past 2048 and prints two
/// decimals everywhere. So `1.68 MiB` here is `1723.35 KiB` in `pacman -Qi`, and `0 B` is
/// `0.00 B`. The progress bars render sizes through this function too.
pub fn human_size(bytes: u64) -> String {
    crate::i18n::size(bytes)
}

/// Renders a Unix timestamp as a date and time in `zone`, e.g.
/// `"Mon 09 Dec 2024 10:40:42 +0100"`.
///
/// `zone` is the machine's own time zone, read once at the top of `main`. The offset is the one
/// that applies at `timestamp`, not the one that applies now. pacman renders the same two fields
/// through `localtime` (`package.c`), so this prints the wall clock a `pacman -Qi` on the same
/// machine prints, summer and winter alike.
///
/// The zone is spelled as a numeric offset rather than an abbreviation. An abbreviation needs
/// a time-zone database piko does not carry. It is ambiguous on top of that, since `CST`
/// names three different zones. A numeric offset never is.
pub fn human_date(timestamp: i64, zone: piko_txn::history::LocalZone) -> String {
    let offset = zone.offset_at(timestamp);
    let Ok(instant) = time::OffsetDateTime::from_unix_timestamp(timestamp) else {
        return crate::i18n::tr!(
            "output-timestamp-out-of-range",
            timestamp = timestamp.to_string()
        );
    };
    // A timestamp near the end of the representable range can leave it once shifted into the
    // local zone. That is a rendering failure, not a reason to panic, so it reports itself the
    // same way an unrepresentable timestamp above does.
    let Some(date_time) = time::UtcOffset::from_whole_seconds(offset)
        .ok()
        .and_then(|zone| instant.checked_to_offset(zone))
    else {
        return crate::i18n::tr!(
            "output-timestamp-out-of-range",
            timestamp = timestamp.to_string()
        );
    };

    format!(
        "{} {:02} {} {} {:02}:{:02}:{:02} {}",
        short_weekday(date_time.weekday()),
        date_time.day(),
        short_month(date_time.month()),
        date_time.year(),
        date_time.hour(),
        date_time.minute(),
        date_time.second(),
        numeric_offset(offset),
    )
}

/// Renders a UTC offset, in seconds east of UTC, as `+0100`: the spelling `date`(1) and
/// ISO 8601 both use.
fn numeric_offset(seconds: i32) -> String {
    let sign = if seconds < 0 { '-' } else { '+' };
    let magnitude = seconds.unsigned_abs();
    let hours = magnitude / 3600;
    let minutes = (magnitude % 3600) / 60;
    format!("{sign}{hours:02}{minutes:02}")
}

/// The three-letter English abbreviation of `day`.
fn short_weekday(day: time::Weekday) -> &'static str {
    match day {
        time::Weekday::Monday => "Mon",
        time::Weekday::Tuesday => "Tue",
        time::Weekday::Wednesday => "Wed",
        time::Weekday::Thursday => "Thu",
        time::Weekday::Friday => "Fri",
        time::Weekday::Saturday => "Sat",
        time::Weekday::Sunday => "Sun",
    }
}

/// The three-letter English abbreviation of `month`.
fn short_month(month: time::Month) -> &'static str {
    match month {
        time::Month::January => "Jan",
        time::Month::February => "Feb",
        time::Month::March => "Mar",
        time::Month::April => "Apr",
        time::Month::May => "May",
        time::Month::June => "Jun",
        time::Month::July => "Jul",
        time::Month::August => "Aug",
        time::Month::September => "Sep",
        time::Month::October => "Oct",
        time::Month::November => "Nov",
        time::Month::December => "Dec",
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use piko_txn::history::LocalZone;

    use super::*;

    /// A column is as wide as what the terminal shows: an accented letter takes one column and
    /// two bytes, and an ideograph takes two columns.
    #[test]
    fn a_column_is_padded_in_displayed_columns() {
        for (text, spaces) in [("base", 4), ("supprimé", 0), ("日本", 4), ("longer than it", 0)]
        {
            assert_eq!(padded(text, 8), format!("{text}{}", " ".repeat(spaces)));
        }
    }

    /// An error whose message and cause quote bytes a mirror chose.
    #[derive(Debug)]
    struct Quoting(&'static str, Option<Box<Quoting>>);

    impl std::fmt::Display for Quoting {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(self.0)
        }
    }

    impl std::error::Error for Quoting {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            self.1.as_deref().map(|cause| cause as &(dyn std::error::Error + 'static))
        }
    }

    /// A parse error quotes the refused input. Its line feeds stay, and nothing else that could
    /// drive a terminal reaches it.
    #[test]
    fn a_reported_error_escapes_what_could_drive_a_terminal() {
        let error = Quoting(
            "failed to parse desc",
            Some(Box::new(Quoting("14 | nice \u{1b}]52;c;cHduZWQ=\u{7}\rfake\n   ^", None))),
        );
        let mut out = Vec::new();
        write_report(&mut out, &error);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "Error: failed to parse desc\n  Caused by: 14 | nice \\u{1b}]52;c;cHduZWQ=\\u{7}\\rfake\n   ^\n"
        );
    }

    #[test]
    fn an_escaped_value_keeps_ordinary_text() {
        assert_eq!(escaped("usr/bin/ls"), "usr/bin/ls");
        assert_eq!(escaped("a\u{1b}[2Jb"), "a\\u{1b}[2Jb");
    }

    #[test]
    fn a_letter_answers_whatever_its_case() {
        let letters = ['v', 'm', 's', 'r', 'o', 'q'];
        assert_eq!(parse_letter("v\n", &letters), Some(0));
        assert_eq!(parse_letter("Q\n", &letters), Some(5));
        assert_eq!(parse_letter("  r  \n", &letters), Some(3));
    }

    /// Guessing at a line that names no single letter would guess at an irreversible act.
    #[test]
    fn a_line_that_names_no_single_letter_asks_again() {
        let letters = ['v', 'm', 's', 'r', 'o', 'q'];
        assert_eq!(parse_letter("\n", &letters), None);
        assert_eq!(parse_letter("   \n", &letters), None);
        assert_eq!(parse_letter("x\n", &letters), None);
        assert_eq!(parse_letter("rr\n", &letters), None);
        assert_eq!(parse_letter("r x\n", &letters), None);
    }

    #[test]
    fn a_selection_is_read_as_a_zero_based_index() {
        assert_eq!(parse_selection("1\n", 3), Selection::Answered(0));
        assert_eq!(parse_selection("3\n", 3), Selection::Answered(2));
        assert_eq!(parse_selection("  2  \n", 3), Selection::Answered(1));
    }

    /// An empty line is the caller's default, not an invalid answer: pressing Enter is how
    /// pacman's own prompt is usually answered.
    #[test]
    fn an_empty_line_leaves_the_default_standing() {
        assert_eq!(parse_selection("\n", 3), Selection::Empty);
        assert_eq!(parse_selection("   \n", 3), Selection::Empty);
    }

    /// The list is numbered from 1, so `0` is out of range rather than the first entry.
    #[test]
    fn a_number_outside_the_list_is_invalid() {
        assert_eq!(parse_selection("0\n", 3), Selection::Invalid);
        assert_eq!(parse_selection("4\n", 3), Selection::Invalid);
        assert_eq!(parse_selection("-1\n", 3), Selection::Invalid);
        assert_eq!(parse_selection("99999999999999999999999999\n", 3), Selection::Invalid);
    }

    #[test]
    fn a_non_numeric_answer_is_invalid() {
        assert_eq!(parse_selection("y\n", 3), Selection::Invalid);
        assert_eq!(parse_selection("1a\n", 3), Selection::Invalid);
    }

    /// `parse_multiselect`'s flags, as the `1`-based numbers they keep.
    fn kept(line: &str, count: usize) -> Option<Vec<usize>> {
        let selected = parse_multiselect(line, count)?;
        Some(
            selected
                .iter()
                .enumerate()
                .filter(|(_, keep)| **keep)
                .map(|(index, _)| index.saturating_add(1))
                .collect(),
        )
    }

    /// An empty line takes the whole list, which is what `(default=all)` promises.
    #[test]
    fn an_empty_selection_keeps_every_member() {
        assert_eq!(kept("\n", 3), Some(vec![1, 2, 3]));
        assert_eq!(kept("   \n", 3), Some(vec![1, 2, 3]));
    }

    /// A line that opens with an inclusion lists what to keep, so it clears the selection
    /// first. This is `multiselect_parse`'s `memset(array, 0, count)`.
    #[test]
    fn an_opening_inclusion_keeps_only_what_it_names() {
        assert_eq!(kept("1 3 5\n", 5), Some(vec![1, 3, 5]));
        assert_eq!(kept("1,2,3\n", 5), Some(vec![1, 2, 3]));
        assert_eq!(kept("2-4\n", 5), Some(vec![2, 3, 4]));
        assert_eq!(kept("  1   4  \n", 5), Some(vec![1, 4]));
    }

    /// A line of exclusions alone leaves the full selection standing and takes names out of it.
    #[test]
    fn a_line_of_exclusions_alone_starts_from_everything() {
        assert_eq!(kept("^2\n", 4), Some(vec![1, 3, 4]));
        assert_eq!(kept("^2 ^4\n", 4), Some(vec![1, 3]));
        assert_eq!(kept("^2-3\n", 4), Some(vec![1, 4]));
    }

    /// An exclusion after an inclusion narrows what the inclusion kept, left to right.
    #[test]
    fn an_exclusion_applies_over_an_earlier_inclusion() {
        assert_eq!(kept("1-5 ^3\n", 5), Some(vec![1, 2, 4, 5]));
        assert_eq!(kept("1-5 ^2-4\n", 5), Some(vec![1, 5]));
        assert_eq!(kept("3 ^3\n", 5), Some(vec![]));
    }

    /// The list is numbered from 1, and a range must run forwards.
    #[test]
    fn a_selection_outside_the_list_is_refused() {
        assert!(parse_multiselect("0\n", 3).is_none());
        assert!(parse_multiselect("4\n", 3).is_none());
        assert!(parse_multiselect("1-4\n", 3).is_none());
        assert!(parse_multiselect("3-1\n", 3).is_none());
        assert!(parse_multiselect("^0\n", 3).is_none());
    }

    /// Nothing is selected unless the answer says so, and `n` does not ask again.
    #[test]
    fn a_selection_with_no_default_starts_from_nothing() {
        let selected = |line: &str| parse_multiselect_or_none(line, 3).map(Vec::from);
        for line in ["\n", "  \n", "n\n", "no\n", "^\n"] {
            assert_eq!(selected(line), Some(vec![false; 3]), "{line:?}");
        }
        for line in ["y\n", " YES \n", "1-3\n"] {
            assert_eq!(selected(line), Some(vec![true; 3]), "{line:?}");
        }
        assert_eq!(selected("1 3\n"), Some(vec![true, false, true]));
        assert_eq!(selected("^2\n"), Some(vec![true, false, true]));
        assert_eq!(selected("4\n"), None);
        assert_eq!(selected("y1\n"), None);
    }

    #[test]
    fn a_malformed_selection_is_refused() {
        assert!(parse_multiselect("y\n", 3).is_none());
        assert!(parse_multiselect("1a\n", 3).is_none());
        assert!(parse_multiselect("-1\n", 3).is_none());
        assert!(parse_multiselect("^\n", 3).is_none());
        assert!(parse_multiselect("1-\n", 3).is_none());
        assert!(parse_multiselect("99999999999999999999999999\n", 3).is_none());
    }

    #[test]
    fn human_size_uses_bare_bytes_below_1024() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(1023), "1023 B");
    }

    #[test]
    fn human_size_switches_units_at_1024() {
        assert_eq!(human_size(1024), "1.00 KiB");
        assert_eq!(human_size(1536), "1.50 KiB");
    }

    /// pacman's own installed size for `pacman` on the real system this was built against.
    /// This doubles as a sanity check against a known-real value.
    #[test]
    fn human_size_matches_a_real_installed_size() {
        assert_eq!(human_size(5_283_285), "5.04 MiB");
    }

    /// The catalog writes a size as `indicatif` writes one in English, so a size piko prints
    /// reads the same as the sizes of the libraries piko uses.
    #[test]
    fn human_size_is_indicatif_s_binary_bytes_in_english() {
        let mut bytes = 1_u64;
        while bytes < u64::MAX / 3 {
            for each in [bytes.saturating_sub(1), bytes, bytes.saturating_add(bytes / 3)] {
                assert_eq!(human_size(each), indicatif::BinaryBytes(each).to_string(), "{each}");
            }
            bytes = bytes.saturating_mul(3);
        }
    }

    #[test]
    fn human_size_never_panics_at_the_top_of_the_range() {
        let rendered = human_size(u64::MAX);
        assert!(rendered.ends_with("EiB"), "{rendered}");
    }

    /// The offset is part of the output, so a `+0000` reading is as unambiguous as any other.
    #[test]
    fn human_date_renders_the_unix_epoch() {
        assert_eq!(human_date(0, LocalZone::UTC), "Thu 01 Jan 1970 00:00:00 +0000");
    }

    /// The build date from `fixture::MINIMAL_DESC_V1`.
    #[test]
    fn human_date_renders_a_real_timestamp() {
        assert_eq!(human_date(1_733_737_242, LocalZone::UTC), "Mon 09 Dec 2024 09:40:42 +0000");
    }

    /// The install date of `pacman` on the real system this was built against.
    #[test]
    fn human_date_renders_another_real_timestamp() {
        assert_eq!(human_date(1_778_057_192, LocalZone::UTC), "Wed 06 May 2026 08:46:32 +0000");
    }

    /// The same instant as the test above, read in Paris summer time. That is two hours later
    /// on the clock, and the same second on the wire.
    #[test]
    fn human_date_shifts_the_clock_into_the_offset() {
        assert_eq!(
            human_date(1_778_057_192, LocalZone::from_seconds(7200)),
            "Wed 06 May 2026 10:46:32 +0200"
        );
    }

    /// A negative offset crosses back over midnight, so it exercises the date as well as the
    /// clock.
    #[test]
    fn human_date_renders_a_negative_offset() {
        assert_eq!(
            human_date(0, LocalZone::from_seconds(-18000)),
            "Wed 31 Dec 1969 19:00:00 -0500"
        );
    }

    /// A half-hour zone (`Asia/Kolkata`) has minutes in its offset, which a whole-hour
    /// rendering would drop.
    #[test]
    fn human_date_renders_an_offset_with_minutes() {
        assert_eq!(human_date(0, LocalZone::from_seconds(19800)), "Thu 01 Jan 1970 05:30:00 +0530");
    }

    #[test]
    fn human_date_reports_out_of_range_timestamps_without_panicking() {
        let rendered = human_date(i64::MAX, LocalZone::UTC);
        assert!(rendered.contains("out of range"), "{rendered}");
    }
}
