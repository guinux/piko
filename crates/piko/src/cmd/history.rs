//! `piko history`: what this system's transactions did.
//!
//! Rendering only. The merge of the two records, and every filter it applies, lives in
//! [`piko_txn::history::read`]. A second frontend gets the same history without re-deriving
//! it.

use std::{path::Path, process::ExitCode};

use alpm_types::PackageInstallReason;
use piko_txn::history::{Action, Marked, Outcome, Query, Record};

use crate::output::{emit, padded, report as report_error};
use crate::style::{ChangeKind, checkmark};

#[derive(Clone, Debug)]
pub struct Options {
    /// `--last`, or `None` for `--all`.
    pub last: Option<usize>,
    /// `--package`, repeatable.
    pub packages: Vec<String>,
    /// `--since`, as the user spelled it.
    pub since: Option<String>,
    /// `--until`, as the user spelled it.
    pub until: Option<String>,
    /// `--quiet`: one line per transaction, no per-package detail.
    pub quiet: bool,
    /// The time zone timestamps are rendered in, read in `main`.
    pub zone: piko_txn::history::LocalZone,
}

/// Prints the transactions the two records describe, oldest first.
pub fn history(
    log_file: &Path,
    dbpath: &Path,
    options: Options,
    out: &mut impl std::io::Write,
) -> ExitCode {
    let (since, until) = match (
        parse_when(options.since.as_deref(), Bound::Start, options.zone),
        parse_when(options.until.as_deref(), Bound::End, options.zone),
    ) {
        (Ok(since), Ok(until)) => (since, until),
        (Err(bad), _) | (_, Err(bad)) => {
            crate::i18n::print_error!("history-bad-time", time = bad.to_string());
            return ExitCode::FAILURE;
        }
    };

    let store = piko_txn::history::store::path(dbpath);
    let query = Query { last: options.last, packages: options.packages.clone(), since, until };
    let records = match piko_txn::history::read(Some(log_file), Some(&store), &query) {
        Ok(records) => records,
        Err(problem) => {
            report_error(&problem);
            return ExitCode::FAILURE;
        }
    };

    if records.is_empty() {
        emit!(out, "{}", crate::i18n::tr!("history-empty"));
        // An empty history and an unreadable one are different answers. Naming the files it
        // read is what lets a user tell "nothing has happened" from "piko looked in the wrong
        // place".
        emit!(
            out,
            "{}",
            console::Style::new().dim().apply_to(crate::i18n::tr!(
                "history-read",
                log = log_file.display().to_string(),
                store = store.display().to_string()
            ))
        );
        return unfinished_note(dbpath, out);
    }

    // One pass over every action that will actually print, before the first line. Widths
    // grown block by block would make an early transaction's columns wrong once a later,
    // wider one appears. `cmd::plan` and `cmd::search` both follow this rule.
    let widths = Widths::over(&records, &options);
    let undone = piko_txn::history::undone(&records);
    for (index, record) in records.iter().enumerate() {
        // A block is several lines, so an empty line separates two of them.
        if index > 0 && !options.quiet {
            emit!(out, "");
        }
        let is_undone = record.id.as_deref().is_some_and(|id| undone.contains(id));
        let code = print_record(record, is_undone, &options, widths, out);
        if code != ExitCode::SUCCESS {
            return code;
        }
    }

    emit!(out, "");
    emit!(out, "{}", crate::i18n::tr!("history-count", count = records.len()));
    unfinished_note(dbpath, out)
}

/// How wide the verb and name columns must be for every printed line to align.
///
/// Computed over the whole listing, not per transaction. See the call site.
#[derive(Clone, Copy, Debug, Default)]
struct Widths {
    verb: usize,
    name: usize,
}

impl Widths {
    /// Measures every action that [`print_record`] will actually print.
    fn over(records: &[Record], options: &Options) -> Self {
        let mut widths = Self::default();
        if options.quiet {
            return widths;
        }
        for action in records.iter().flat_map(|record| shown_actions(record, options)) {
            widths.verb = widths.verb.max(console::measure_text_width(&verb(action)));
            let name = piko_db::printable(action.name());
            widths.name = widths.name.max(console::measure_text_width(&name));
        }
        widths
    }
}

/// The actions of `record` that the listing will show.
///
/// `--package` names what the reader is asking about, so the detail is narrowed to it. The
/// transaction is still reported whole. A package upgraded as part of a 400-package `-Syu`
/// should not print the other 399 to say so. The header's count says how big it was.
fn shown_actions<'a>(record: &'a Record, options: &'a Options) -> impl Iterator<Item = &'a Action> {
    record.actions.iter().filter(|action| {
        options.packages.is_empty() || options.packages.iter().any(|name| name == action.name())
    })
}

/// The packages of `record` whose install reason changed, narrowed as [`shown_actions`] is.
fn shown_marks<'a>(record: &'a Record, options: &'a Options) -> impl Iterator<Item = &'a Marked> {
    record
        .marked
        .iter()
        .filter(|marked| options.packages.is_empty() || options.packages.contains(&marked.name))
}

/// Prints one transaction.
///
/// Returns an [`ExitCode`] rather than nothing, following the convention
/// [`crate::style::render_list_field`] sets. `emit!` returns from its enclosing function on a write
/// failure, so a helper that writes hands that decision back to its caller.
///
/// Every free-text field is escaped by `piko_db::printable`: a package or another tool that writes
/// `pacman.log` chose it.
fn print_record(
    record: &Record,
    is_undone: bool,
    options: &Options,
    widths: Widths,
    out: &mut impl std::io::Write,
) -> ExitCode {
    // The same spelling the log line carries, in the same time zone. So a line here can be
    // found in `pacman.log` by searching for it.
    let when = record.started.map_or_else(
        || crate::i18n::tr!("history-unknown-date"),
        |epoch| piko_txn::history::render_timestamp(epoch, options.zone),
    );

    // The count answers a question the detail below cannot: how big was the transaction this
    // line came from. So it shows only when there is no full detail to count. That means
    // under `--quiet`, and under `--package`, which narrows the detail to what was asked
    // about.
    let hidden = options.quiet || !options.packages.is_empty();
    let count = match record.actions.len().saturating_add(record.marked.len()) {
        count if hidden && count > 1 => {
            format!("  ({})", crate::i18n::tr!("history-packages", count = count))
        }
        _ => String::new(),
    };
    // `--quiet` is one line per transaction, so the command line stays on it. There is no
    // detail below for it to compete with. Otherwise it goes on its own line, below.
    //
    // A transaction whose records hold no command line falls back to naming its single
    // action. Most of pacman's are such transactions, and that name is what the detail lines
    // would have said. This is not the duplication the rendering exists to remove. Under
    // `--quiet` there are no detail lines, and a row saying only "something happened at
    // 16:30" is worth nothing.
    let inline = if options.quiet {
        match (&record.command, record.actions.as_slice()) {
            (Some(command), _) => format!("  {}", piko_db::printable(command)),
            (None, [action]) => format!("  {}", piko_db::printable(&action.log_message())),
            (None, _) => String::new(),
        }
    } else {
        String::new()
    };

    let undone = if is_undone {
        format!("  ({})", crate::i18n::tr!("history-undone"))
    } else {
        String::new()
    };
    emit!(
        out,
        "{} {}  {}{inline}{}{}",
        outcome_mark(&record.outcome),
        console::Style::new().dim().apply_to(when),
        console::Style::new().cyan().apply_to(format!("[{}]", piko_db::printable(&record.tool))),
        console::Style::new().dim().apply_to(count),
        console::Style::new().yellow().apply_to(undone),
    );

    if options.quiet {
        return ExitCode::SUCCESS;
    }

    // Indented to where the verbs start, so it reads as a caption hanging under the header
    // rather than as one more action. It is never truncated. It records what was actually
    // typed, and a history that abbreviates that has to be double-checked.
    if let Some(command) = &record.command {
        emit!(out, "    {}", console::Style::new().dim().apply_to(piko_db::printable(command)));
    }

    let Widths { verb: verb_width, name: name_width } = widths;
    for action in shown_actions(record, options) {
        let kind = kind_of(action);
        // Padded as plain text before being colored. A `StyledObject` writes its ANSI codes
        // straight through `write!` rather than `Formatter::pad`. So an outer `{:width$}`
        // around a styled value pads the escapes. Same reason as `plan.rs`.
        let prefix = kind.prefix(&padded(&verb(action), verb_width));
        let name = padded(&piko_db::printable(action.name()), name_width);
        emit!(out, "  {prefix} {name} {}", versions(action, kind));
    }

    for marked in shown_marks(record, options) {
        let package = piko_db::printable(&marked.name);
        let line = match marked.reason {
            PackageInstallReason::Explicit => {
                crate::i18n::tr!("mark-explicit", package = package)
            }
            PackageInstallReason::Depend => crate::i18n::tr!("mark-depend", package = package),
        };
        emit!(out, "    {line}");
    }

    if let Outcome::Failed { reason } = &record.outcome {
        emit!(out, "    {}", console::Style::new().red().apply_to(piko_db::printable(reason)));
    }
    for path in record.destroyed.iter().flatten() {
        let path = piko_db::printable_path(path);
        emit!(
            out,
            "    {} {path}",
            console::Style::new().yellow().apply_to(crate::i18n::tr!("history-destroyed"))
        );
    }
    for path in &record.pacnew {
        let path = piko_db::printable_path(path);
        emit!(out, "    {} {path}", console::Style::new().yellow().apply_to("pacnew"));
    }
    for path in &record.pacsave {
        let path = piko_db::printable_path(path);
        emit!(out, "    {} {path}", console::Style::new().yellow().apply_to("pacsave"));
    }
    ExitCode::SUCCESS
}

/// The shared icon-and-color vocabulary an action renders as.
const fn kind_of(action: &Action) -> ChangeKind {
    match action {
        Action::Installed { .. } => ChangeKind::Install,
        Action::Upgraded { .. } => ChangeKind::Upgrade,
        Action::Downgraded { .. } => ChangeKind::Downgrade,
        Action::Reinstalled { .. } => ChangeKind::Reinstall,
        Action::Removed { .. } => ChangeKind::Remove,
    }
}

/// The word, past tense — this command reports what already happened, where `piko plan`
/// previews what will.
///
/// In English it is [`piko_txn::history::Action::verb`], the word both records write, so the
/// screen and the files agree. Another language translates that word on the screen only. The
/// records stay in English, because pacman and piko read them back.
fn verb(action: &Action) -> String {
    match action {
        Action::Installed { .. } => crate::i18n::tr!("history-verb-installed"),
        Action::Upgraded { .. } => crate::i18n::tr!("history-verb-upgraded"),
        Action::Downgraded { .. } => crate::i18n::tr!("history-verb-downgraded"),
        Action::Reinstalled { .. } => crate::i18n::tr!("history-verb-reinstalled"),
        Action::Removed { .. } => crate::i18n::tr!("history-verb-removed"),
    }
}

/// The version column: `1.0.0-1`, or `1.0.0-1 -> 1.1.0-1` where the version changed.
///
/// The version the package ended at carries the kind's color. The one it came from is dimmed.
/// This is the same two-tone shape `cmd::plan` gives a `Step::Change`. So a line reads the
/// same whether piko is proposing the change or reporting it.
fn versions(action: &Action, kind: ChangeKind) -> String {
    let to = kind.style().apply_to(piko_db::printable(action.version()));
    match action.previous() {
        Some(from) => {
            let from = piko_db::printable(from);
            format!("{} -> {to}", console::Style::new().dim().apply_to(from))
        }
        None => to.to_string(),
    }
}

/// The leading mark. A completed transaction gets a green check, and a failed one a red
/// cross. The two stops in between get a yellow mark.
fn outcome_mark(outcome: &Outcome) -> console::StyledObject<String> {
    match outcome {
        Outcome::Completed => console::Style::new().green().apply_to(checkmark().to_string()),
        Outcome::Failed { .. } => console::Style::new().red().apply_to("✗".to_owned()),
        Outcome::Cancelled => console::Style::new().yellow().apply_to("-".to_owned()),
        Outcome::Interrupted => console::Style::new().yellow().apply_to("!".to_owned()),
    }
}

/// Reports an unfinished transaction, if the database still records one.
///
/// A journal that is there but cannot be read is reported too. Only a missing journal is
/// silent.
///
/// Read-only, and reusing what `piko report` already reads. A history that ends just before
/// the transaction that broke the system would be missing its most useful entry.
fn unfinished_note(dbpath: &Path, out: &mut impl std::io::Write) -> ExitCode {
    match piko_txn::journal::read(dbpath) {
        Ok(Some(_)) => {
            emit!(
                out,
                "{}",
                console::Style::new().yellow().apply_to(crate::i18n::tr!("history-unfinished"))
            );
            ExitCode::SUCCESS
        }
        Ok(None) => ExitCode::SUCCESS,
        // A journal this build cannot read still means a transaction did not finish. The
        // history printed above is correct, so this is a note, as for a readable journal.
        Err(piko_txn::Error::JournalUnreadable { .. }) => {
            emit!(
                out,
                "{}",
                console::Style::new()
                    .yellow()
                    .apply_to(crate::i18n::tr!("history-unfinished-unreadable"))
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            report_error(&error);
            ExitCode::FAILURE
        }
    }
}

/// Which end of the range a `--since`/`--until` value bounds.
///
/// It decides what a bare date means, and only that. A full timestamp is taken as written
/// either way.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Bound {
    /// `--since`: the earliest transaction to keep.
    Start,
    /// `--until`: the latest transaction to keep.
    End,
}

/// The length of a day on a clock that does not change: from one midnight to the next.
const DAY: i64 = 24 * 60 * 60;

/// Parses `--since`/`--until`: a full timestamp, or a bare `YYYY-MM-DD` naming a whole day.
///
/// **A bare date names the day, not the instant it begins.** Both bounds are inclusive. So
/// `--since 2026-08-23` starts at that day's midnight, and `--until 2026-08-23` runs to its
/// last second. Reading both ends as midnight would make `--until 2026-08-23` exclude every
/// transaction of the 23rd. It would also make `--since D --until D` return nothing for any
/// day. That is the one range a reader is most likely to ask for.
///
/// A bare date is read in `zone`, the zone every time in the listing is rendered in. So
/// `--since D` keeps exactly the transactions the listing dates D or later. A day read in UTC
/// would, east of Greenwich, drop the first hours of day D the listing shows, and keep the last
/// hours of the day before. The day ends where the next one starts, so a day that changes the
/// clock lasts 23 or 25 hours, as it does on the wall.
fn parse_when(
    text: Option<&str>,
    bound: Bound,
    zone: piko_txn::history::LocalZone,
) -> Result<Option<i64>, String> {
    let Some(text) = text else {
        return Ok(None);
    };
    // A spelled-out time is exact, and is used as it was written. Widening it to the end of
    // its day would ignore what the caller took the trouble to say.
    if text.contains('T') {
        return piko_txn::history::parse_timestamp(text).map(Some).ok_or_else(|| text.to_owned());
    }

    // The day's midnight as a wall clock, spelled as if it were UTC.
    let midnight = piko_txn::history::parse_timestamp(&format!("{text}T00:00:00+0000"))
        .ok_or_else(|| text.to_owned())?;
    Ok(Some(match bound {
        Bound::Start => zone.instant_of(midnight),
        Bound::End => zone.instant_of(midnight.saturating_add(DAY)).saturating_sub(1),
    }))
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;

    const UTC: piko_txn::history::LocalZone = piko_txn::history::LocalZone::UTC;

    #[test]
    fn a_bare_date_starts_a_range_at_its_midnight() {
        assert_eq!(parse_when(Some("1970-01-01"), Bound::Start, UTC).unwrap(), Some(0));
    }

    /// The day is the listing's day. East of UTC, local midnight comes before UTC midnight,
    /// and a transaction at 01:00 local time belongs to the day the listing shows it on.
    #[test]
    fn a_bare_date_is_the_day_in_the_offset_the_listing_uses() {
        let paris = piko_txn::history::LocalZone::from_seconds(2 * 3600);
        let start = parse_when(Some("2026-09-27"), Bound::Start, paris).unwrap().unwrap();
        let end = parse_when(Some("2026-09-27"), Bound::End, paris).unwrap().unwrap();

        let early = piko_txn::history::parse_timestamp("2026-09-27T01:00:00+0200").unwrap();
        let late = piko_txn::history::parse_timestamp("2026-09-27T23:30:00+0200").unwrap();
        let day_before = piko_txn::history::parse_timestamp("2026-09-26T23:30:00+0200").unwrap();
        assert!((start..=end).contains(&early), "01:00 local is on the 27th");
        assert!((start..=end).contains(&late), "23:30 local is on the 27th");
        assert!(!(start..=end).contains(&day_before), "23:30 local on the 26th is not");
    }

    /// The bug this pins: `--until <date>` read as midnight excluded the whole day it named.
    #[test]
    fn a_bare_date_ends_a_range_at_its_last_second() {
        assert_eq!(parse_when(Some("1970-01-01"), Bound::End, UTC).unwrap(), Some(86_399));
    }

    /// `--since D --until D` is the range a reader asks for most often, and it has to contain
    /// the whole of day D.
    #[test]
    fn one_bare_date_on_both_bounds_covers_that_whole_day() {
        let start = parse_when(Some("2026-08-23"), Bound::Start, UTC).unwrap().unwrap();
        let end = parse_when(Some("2026-08-23"), Bound::End, UTC).unwrap().unwrap();
        // 16:29:28+0200 on that day — a real transaction from this machine's log.
        let inside = piko_txn::history::parse_timestamp("2026-08-23T16:29:28+0200").unwrap();
        assert!((start..=end).contains(&inside), "{start} ..= {end} misses {inside}");
        // And nothing from the neighbouring days.
        let before = piko_txn::history::parse_timestamp("2026-08-22T23:59:59+0000").unwrap();
        let after = piko_txn::history::parse_timestamp("2026-08-24T00:00:00+0000").unwrap();
        assert!(!(start..=end).contains(&before));
        assert!(!(start..=end).contains(&after));
    }

    /// A time the caller spelled out is exact at both bounds. Widening it to the end of its
    /// day would ignore what they took the trouble to say.
    #[test]
    fn a_full_timestamp_is_read_as_written_at_either_bound() {
        for bound in [Bound::Start, Bound::End] {
            assert_eq!(parse_when(Some("1970-01-01T02:00:00+0200"), bound, UTC).unwrap(), Some(0));
        }
    }

    #[test]
    fn an_unparseable_time_names_itself() {
        assert_eq!(
            parse_when(Some("last tuesday"), Bound::Start, UTC),
            Err("last tuesday".to_owned())
        );
        assert_eq!(
            parse_when(Some("last tuesday"), Bound::End, UTC),
            Err("last tuesday".to_owned())
        );
    }

    #[test]
    fn no_filter_is_no_bound() {
        assert_eq!(parse_when(None, Bound::Start, UTC).unwrap(), None);
        assert_eq!(parse_when(None, Bound::End, UTC).unwrap(), None);
    }

    fn record_with(command: Option<&str>, actions: Vec<Action>) -> Record {
        Record {
            id: None,
            tool: "PIKO".to_owned(),
            started: Some(0),
            finished: Some(0),
            command: command.map(ToOwned::to_owned),
            undoes: None,
            actions,
            former: Vec::new(),
            marked: Vec::new(),
            destroyed: None,
            hooks: Vec::new(),
            pacnew: Vec::new(),
            set_before: None,
            pacnew_replaced: None,
            pacsave: Vec::new(),
            outcome: Outcome::Completed,
            detailed: true,
        }
    }

    fn installed(name: &str) -> Action {
        Action::Installed { name: name.to_owned(), version: "1.0.0-1".to_owned() }
    }

    /// Every action maps to the icon and color its kind gets in `piko plan`. A reader who has
    /// seen a plan must not have to learn a second vocabulary to read a history.
    #[test]
    fn every_action_maps_to_its_kind() {
        let cases = [
            (installed("foo"), ChangeKind::Install),
            (
                Action::Upgraded {
                    name: "foo".to_owned(),
                    from: "1.0.0-1".to_owned(),
                    to: "1.1.0-1".to_owned(),
                },
                ChangeKind::Upgrade,
            ),
            (
                Action::Downgraded {
                    name: "foo".to_owned(),
                    from: "1.1.0-1".to_owned(),
                    to: "1.0.0-1".to_owned(),
                },
                ChangeKind::Downgrade,
            ),
            (
                Action::Reinstalled { name: "foo".to_owned(), version: "1.0.0-1".to_owned() },
                ChangeKind::Reinstall,
            ),
            (
                Action::Removed { name: "foo".to_owned(), version: "1.0.0-1".to_owned() },
                ChangeKind::Remove,
            ),
        ];
        for (action, expected) in cases {
            assert_eq!(kind_of(&action), expected, "{action:?}");
        }
    }

    /// The two directions are the pair most worth telling apart, and the pair a careless
    /// mapping would collapse. They must not share a glyph.
    #[test]
    fn an_upgrade_and_a_downgrade_do_not_share_a_glyph() {
        let up = Action::Upgraded {
            name: "foo".to_owned(),
            from: "1.0.0-1".to_owned(),
            to: "1.1.0-1".to_owned(),
        };
        let down = Action::Downgraded {
            name: "foo".to_owned(),
            from: "1.1.0-1".to_owned(),
            to: "1.0.0-1".to_owned(),
        };
        assert_ne!(kind_of(&up).icon(), kind_of(&down).icon());
    }

    /// The count answers what the detail cannot, so it must not appear beside the detail. The
    /// widths pass is the cheapest place to observe that the two modes differ.
    #[test]
    fn widths_are_measured_only_when_the_detail_prints() {
        let records = vec![record_with(None, vec![installed("a-very-long-package-name")])];
        let listing = Options {
            last: None,
            packages: Vec::new(),
            since: None,
            until: None,
            quiet: false,
            zone: piko_txn::history::LocalZone::UTC,
        };
        assert!(Widths::over(&records, &listing).name > 0);
        assert_eq!(Widths::over(&records, &Options { quiet: true, ..listing }).name, 0);
    }

    /// `--package` narrows the detail, so the widths must be measured over what survives it,
    /// not over every action the transaction held.
    #[test]
    fn widths_follow_the_package_filter() {
        let records =
            vec![record_with(None, vec![installed("a-very-long-package-name"), installed("foo")])];
        let options = Options {
            last: None,
            packages: vec!["foo".to_owned()],
            since: None,
            until: None,
            quiet: false,
            zone: piko_txn::history::LocalZone::UTC,
        };
        assert_eq!(Widths::over(&records, &options).name, "foo".len());
    }

    /// The text `versions` lays out, with any styling removed.
    ///
    /// A test harness captures `print!`, never file descriptor 1. `console` decides on color
    /// by testing whether that descriptor is a terminal. So it styles its output here
    /// whenever the suite runs from one, and a styled version splits around an escape. The
    /// subject of these two tests is the text. Which color each kind carries is
    /// `ChangeKind`'s to test.
    fn plain(action: &Action, kind: ChangeKind) -> String {
        console::strip_ansi_codes(&versions(action, kind)).into_owned()
    }

    /// A payload no `console` style ever emits: an OSC 52 clipboard write, ended by a bell.
    const CLIPBOARD: &str = "\u{1b}]52;c;cHduZWQ=\u{7}";

    /// Every free-text field of a record is escaped. The bell cannot come from styling, so its
    /// absence shows the payload did not reach the output as it was.
    #[test]
    fn a_record_escapes_what_could_drive_a_terminal() {
        let action = Action::Upgraded {
            name: format!("foo{CLIPBOARD}"),
            from: format!("1.0{CLIPBOARD}-1"),
            to: format!("1.1{CLIPBOARD}-1"),
        };
        let mut record = record_with(Some(&format!("piko install {CLIPBOARD}")), vec![action]);
        record.tool = format!("X{CLIPBOARD}");
        record.pacnew = vec![std::path::PathBuf::from(format!("etc/{CLIPBOARD}.pacnew"))];
        record.pacsave = vec![std::path::PathBuf::from(format!("etc/{CLIPBOARD}.pacsave"))];
        record.outcome = Outcome::Failed { reason: format!("refused {CLIPBOARD}") };
        let options = Options {
            last: None,
            packages: Vec::new(),
            since: None,
            until: None,
            quiet: false,
            zone: UTC,
        };

        for quiet in [false, true] {
            let options = Options { quiet, ..options.clone() };
            let mut out = Vec::new();
            let widths = Widths::over(std::slice::from_ref(&record), &options);
            assert_eq!(print_record(&record, false, &options, widths, &mut out), ExitCode::SUCCESS);
            let text = String::from_utf8(out).unwrap();
            assert!(!text.contains('\u{7}'), "{text}");
            assert!(text.contains("\\u{1b}]52;c;cHduZWQ=\\u{7}"), "{text}");
        }

        // With no command line, `--quiet` names the single action instead.
        record.command = None;
        let options = Options { quiet: true, ..options };
        let mut out = Vec::new();
        assert_eq!(
            print_record(&record, false, &options, Widths::default(), &mut out),
            ExitCode::SUCCESS
        );
        let text = String::from_utf8(out).unwrap();
        assert!(!text.contains('\u{7}'), "{text}");
        assert!(text.contains("upgraded foo\\u{1b}]52"), "{text}");
    }

    /// Both sides of a version change are shown.
    #[test]
    fn a_changed_version_shows_both_sides() {
        let action = Action::Upgraded {
            name: "foo".to_owned(),
            from: "1.0.0-1".to_owned(),
            to: "1.1.0-1".to_owned(),
        };
        assert_eq!(plain(&action, ChangeKind::Upgrade), "1.0.0-1 -> 1.1.0-1");
    }

    #[test]
    fn an_unchanged_version_shows_once() {
        assert_eq!(plain(&installed("foo"), ChangeKind::Install), "1.0.0-1");
    }
}
