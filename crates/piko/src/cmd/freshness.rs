//! Printing what piko learned about how recent a repository database is.
//!
//! Every decision is made in a library. `piko_net` decides what a refresh installs and returns
//! [`FreshnessNote`]s. `piko_db::repo::freshness` judges an age. This module only turns those
//! values into lines on stderr.
//!
//! A note about a mirror that is merely behind is a `Note:`, because it is common and the
//! refresh already worked around it. A note that may be an attack, or that leaves the system on
//! an old database, is a `Warning:`.

use std::time::{Duration, SystemTime};

use piko_db::repo::{
    RepoName,
    freshness::{self, DEFAULT_MAX_AGE, Publication, Staleness, Tier},
};
use piko_net::FreshnessNote;
use piko_txn::history::LastRefresh;

use crate::i18n::{tr, warning};

/// Seconds in a day, the unit `--max-age` is given in.
const DAY: u64 = 86_400;

/// `--max-age`'s default, in days: [`DEFAULT_MAX_AGE`].
pub const DEFAULT_MAX_AGE_DAYS: u64 = DEFAULT_MAX_AGE.as_secs() / DAY;

/// Turns `--max-age <DAYS>` into an age limit. `0` turns the limit off.
#[must_use]
pub fn max_age(days: u64) -> Option<Duration> {
    (days > 0).then(|| Duration::from_secs(days.saturating_mul(DAY)))
}

/// The line to print for one note about `file`, prefix included.
///
/// The text comes from [`FreshnessNote::message`], and the prefix from
/// [`FreshnessNote::is_warning`]. Two notes name an option of this command, and so have a text of
/// their own here: an old database, which `--max-age` judges, and an older one installed because of
/// `--accept-older`.
pub fn render_note(file: &str, note: &FreshnessNote, zone: piko_txn::history::LocalZone) -> String {
    let text = match note {
        FreshnessNote::AcceptedOlder { server, candidate, replaced } => tr!(
            "fresh-accepted-older",
            file = file,
            server = server.to_string(),
            candidate = describe(*candidate, zone),
            replaced = describe(*replaced, zone)
        ),
        FreshnessNote::Stale { publication, age, max_age, probed } => {
            let checked = match probed {
                0 => tr!("fresh-no-other-server"),
                many => tr!("fresh-other-servers", count = *many),
            };
            tr!(
                "fresh-stale",
                file = file,
                age = human_age(*age),
                publication = describe(Some(*publication), zone),
                checked = checked,
                limit = human_age(*max_age)
            )
        }
        other => crate::i18n::render(&other.message(file, &|at| date(at, zone))),
    };
    if note.is_warning() { warning(&text) } else { crate::i18n::note(&text) }
}

/// The line to print when a refresh kept the `file` it had, because no server had one as new,
/// or `None` when it did not.
pub fn render_kept(
    file: &str,
    refreshed: &piko_net::Refreshed,
    zone: piko_txn::history::LocalZone,
) -> Option<String> {
    let message = refreshed.kept_message(file, &|at| date(at, zone))?;
    Some(warning(&crate::i18n::render(&message)))
}

/// Warns about each repository database that is too old, or dated in the future.
///
/// For a command that reads the databases on disk without refreshing them: `piko plan -u`,
/// `piko update --norefresh`, and `piko check-updates --norefresh`. They cannot ask a mirror for anything
/// newer, so each warning ends by pointing at `piko refresh`.
pub fn report_stale<'a>(
    databases: impl IntoIterator<Item = (&'a RepoName, Option<Publication>)>,
    now: SystemTime,
    max_age: Option<Duration>,
    zone: piko_txn::history::LocalZone,
) {
    for (repo, publication) in databases {
        let Some(publication) = publication else { continue };
        let file = format!("{repo}.db");
        match freshness::staleness(publication, now, max_age) {
            Staleness::Fresh => {}
            Staleness::Stale { age } => crate::i18n::print_warning!(
                "fresh-stale-local",
                file = file.as_str(),
                age = human_age(age),
                publication = describe(Some(publication), zone),
                limit = human_age(max_age.unwrap_or_default())
            ),
            Staleness::FromTheFuture { ahead } => {
                eprintln!("{}", future(&file, publication, ahead, zone));
            }
        }
    }
}

/// The freshness policy for a refresh, from `--accept-older` and `--max-age`, at the current
/// time.
pub fn policy(accept_older: bool, max_age_days: u64) -> piko_net::FreshnessPolicy {
    piko_net::FreshnessPolicy::new(SystemTime::now())
        .with_accept_older(accept_older)
        .with_max_age(max_age(max_age_days))
}

/// Warns about each database in `repos` that is older than `--max-age`, or dated in the future:
/// [`report_stale`], at the current time.
pub fn report_stale_repos<'a>(
    repos: impl IntoIterator<Item = &'a piko_db::repo::RepoDatabase>,
    max_age_days: u64,
    zone: piko_txn::history::LocalZone,
) {
    let dated: Vec<_> = repos.into_iter().map(|db| (db.name(), db.publication())).collect();
    report_stale(dated, SystemTime::now(), max_age(max_age_days), zone);
}

/// Says when the repositories were last refreshed and by which tool, for a command that reads
/// the databases on disk: `Last refresh: Sat 12 Dec 2026 09:16:49 +0100 (3 hours ago), by pamac.`
pub fn render_last_refresh(
    refresh: &LastRefresh,
    now: SystemTime,
    zone: piko_txn::history::LocalZone,
) -> String {
    let date = crate::output::human_date(refresh.at, zone);
    let tool = piko_db::printable(&refresh.tool);
    let age = u64::try_from(refresh.at)
        .ok()
        .and_then(|at| std::time::UNIX_EPOCH.checked_add(Duration::from_secs(at)))
        .and_then(|at| now.duration_since(at).ok());
    match age {
        Some(age) => tr!("fresh-last-refresh", date = date, age = human_age(age), tool = tool),
        // The clock went back since, so an age would be false. The date is still what was
        // recorded.
        None => tr!("fresh-last-refresh-undated", date = date, tool = tool),
    }
}

/// Warns about the repositories the last refresh could not check. Their databases are the ones
/// of an earlier refresh, so an answer read from them can miss an update.
pub fn report_unchecked(refresh: &LastRefresh) {
    if refresh.failed.is_empty() {
        return;
    }
    let names: Vec<String> = refresh.failed.iter().map(|name| piko_db::printable(name)).collect();
    crate::i18n::print_warning!("fresh-unchecked", count = names.len(), names = names.join(", "));
}

fn future(
    file: &str,
    publication: Publication,
    ahead: Duration,
    zone: piko_txn::history::LocalZone,
) -> String {
    warning(&tr!(
        "fresh-future",
        file = file,
        ahead = human_age(ahead),
        publication = describe(Some(publication), zone)
    ))
}

/// Says when a database was published, and whether a signature vouches for the date.
fn describe(publication: Option<Publication>, zone: piko_txn::history::LocalZone) -> String {
    match publication {
        Some(Publication { at, tier: Tier::Authenticated }) => {
            tr!("fresh-signed", date = date(at, zone))
        }
        Some(Publication { at, tier: Tier::Unauthenticated }) => {
            tr!("fresh-published", date = date(at, zone))
        }
        None => tr!("fresh-undated"),
    }
}

fn date(seconds: u64, zone: piko_txn::history::LocalZone) -> String {
    crate::output::human_date(i64::try_from(seconds).unwrap_or(i64::MAX), zone)
}

/// Renders a duration in the largest whole unit that fits: days, then hours, then minutes.
fn human_age(age: Duration) -> String {
    let seconds = age.as_secs();
    if seconds >= DAY {
        tr!("fresh-days", count = seconds / DAY)
    } else if seconds >= 3_600 {
        tr!("fresh-hours", count = seconds / 3_600)
    } else {
        tr!("fresh-minutes", count = seconds / 60)
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use std::path::Path;

    use piko_db::repo::freshness::Comparison;

    use super::*;

    fn utc() -> piko_txn::history::LocalZone {
        piko_txn::history::LocalZone::UTC
    }

    #[test]
    fn zero_days_turns_the_limit_off() {
        assert_eq!(max_age(0), None);
        assert_eq!(max_age(DEFAULT_MAX_AGE_DAYS), Some(DEFAULT_MAX_AGE));
    }

    /// A refresh dated after the current clock has no age, and its date is still given.
    #[test]
    fn the_last_refresh_has_no_age_when_the_clock_went_back() {
        let log = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(
            log.path(),
            "[2026-12-12T08:16:49+0000] [PA\u{1b}MAC] synchronizing package lists\n",
        )
        .unwrap();
        let none = Path::new("/nonexistent");
        let refresh = piko_txn::history::last_refresh(log.path(), none).unwrap();
        let at = |seconds: u64| std::time::UNIX_EPOCH.checked_add(Duration::from_secs(seconds));
        let started = u64::try_from(refresh.at).unwrap();
        assert_eq!(
            render_last_refresh(&refresh, at(started.saturating_add(7_200)).unwrap(), utc()),
            "Last refresh: Sat 12 Dec 2026 08:16:49 +0000 (2 hours ago), by pa\\u{1b}mac."
        );
        assert_eq!(
            render_last_refresh(&refresh, at(started.saturating_sub(60)).unwrap(), utc()),
            "Last refresh: Sat 12 Dec 2026 08:16:49 +0000, by pa\\u{1b}mac."
        );
    }

    #[test]
    fn ages_use_the_largest_whole_unit() {
        assert_eq!(human_age(Duration::from_secs(16 * DAY + 3_600)), "16 days");
        assert_eq!(human_age(Duration::from_secs(DAY)), "1 day");
        assert_eq!(human_age(Duration::from_secs(7_200)), "2 hours");
        assert_eq!(human_age(Duration::from_secs(90)), "1 minute");
    }

    /// A mirror that is behind is common and already worked around, so it is a note. A signed
    /// database that goes backwards may be an attack, so it is a warning.
    #[test]
    fn a_signed_rollback_warns_and_a_lagging_mirror_notes() {
        let old = Some(Publication { at: 1_000, tier: Tier::Authenticated });
        let new = Some(Publication { at: 2_000, tier: Tier::Authenticated });
        let signed = FreshnessNote::RefusedOlder {
            server: "https://a.example/core.db".to_owned(),
            candidate: old,
            installed: new,
            comparison: Comparison::Older,
        };
        assert!(render_note("core.db", &signed, utc()).starts_with("Warning: "));

        let unsigned = FreshnessNote::RefusedOlder {
            server: "https://a.example/core.db".to_owned(),
            candidate: Some(Publication { at: 1_000, tier: Tier::Unauthenticated }),
            installed: Some(Publication { at: 2_000, tier: Tier::Unauthenticated }),
            comparison: Comparison::Older,
        };
        let line = render_note("core.db", &unsigned, utc());
        assert!(line.starts_with("Note: "), "{line}");
        assert!(line.contains("tried the next server"), "{line}");
    }

    #[test]
    fn a_stale_note_names_the_age_and_the_limit() {
        let note = FreshnessNote::Stale {
            publication: Publication { at: 0, tier: Tier::Unauthenticated },
            age: Duration::from_secs(46 * DAY),
            max_age: DEFAULT_MAX_AGE,
            probed: 3,
        };
        let line = render_note("core.db", &note, utc());
        assert!(line.contains("46 days old"), "{line}");
        assert!(line.contains("3 other servers"), "{line}");
        assert!(line.contains("The limit is 40 days"), "{line}");
    }

    /// An ignored baseline changes what the rollback check did, so it is a warning, and it
    /// points at the clock.
    #[test]
    fn an_ignored_future_baseline_warns_and_names_the_clock() {
        let note = FreshnessNote::FutureBaselineIgnored {
            installed: Publication { at: 40 * DAY, tier: Tier::Unauthenticated },
            ahead: Duration::from_secs(30 * DAY),
        };
        let line = render_note("core.db", &note, utc());
        assert!(line.starts_with("Warning: "), "{line}");
        assert!(line.contains("30 days in the future"), "{line}");
        assert!(line.contains("Check the system clock"), "{line}");
    }
}
