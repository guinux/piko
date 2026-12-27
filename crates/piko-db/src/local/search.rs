//! Searching the local database.
//!
//! The repository equivalent is `repo::search`. Both rank hits with the shared [`MatchKind`], so a
//! user sees one ordering regardless of which database answered.

use crate::local::package::{EagerView, LocalPackage};
use crate::search::{Relevance, Searchable, rank};

/// One installed package that matched a search query, together with why it matched.
///
/// See [`LocalDatabase::search`](crate::local::LocalDatabase::search).
pub(crate) type LocalSearchHit<'a> = (&'a LocalPackage, Relevance);

/// Ranks `packages` against `terms`, as [`crate::search::rank`] documents.
///
/// A package whose `desc` cannot be read matches by its name only, as
/// [`crate::local::LocalDatabase::search`] documents.
pub(crate) fn search<'a, 'q>(
    packages: &'a [LocalPackage],
    terms: impl IntoIterator<Item = &'q str>,
) -> Vec<LocalSearchHit<'a>> {
    rank(packages, terms, LocalPackage::name, |package| package.eager().ok().map(searchable_from))
}

/// A package's searchable `desc` text, lowercased once.
///
/// The eager tier holds all of it, so a search does not force the full typed parse of
/// [`LocalPackage::desc`], and an invalid field elsewhere in the `desc` hides nothing here.
fn searchable_from(eager: EagerView<'_>) -> Searchable {
    Searchable {
        provides: Searchable::provide_names(eager.provides()),
        description: crate::meta::desc::description(eager.text()).to_lowercase(),
        groups: eager.groups().iter().map(|group| group.to_lowercase()).collect(),
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use crate::{fixture::DbFixture, local::database::LocalDatabase, search::MatchKind};

    /// A minimal, valid v1 `desc` — every mandatory field — with `name`/`description`
    /// substituted in, and optional `%PROVIDES%`/`%GROUPS%` sections appended.
    fn desc_text(name: &str, description: &str, extra: &str) -> String {
        format!(
            "\
%NAME%
{name}

%VERSION%
1.0.0-1

%BASE%
{name}

%DESC%
{description}

%URL%
https://example.org/

%ARCH%
x86_64

%BUILDDATE%
1733737242

%INSTALLDATE%
1733737243

%PACKAGER%
Foobar McFooface <foobar@mcfooface.org>

%SIZE%
123

%VALIDATION%
pgp

{extra}"
        )
    }

    fn open_with_packages(entries: &[(&str, &str)]) -> DbFixture {
        let fixture = DbFixture::new();
        for (name, desc) in entries {
            fixture.package(&format!("{name}-1.0.0-1")).desc(desc).build();
        }
        fixture
    }

    #[test]
    fn exact_name_outranks_everything_else() {
        let text = desc_text("foo", "unrelated text", "%PROVIDES%\nfoo\n\n");
        let fixture = open_with_packages(&[("foo", &text)]);
        let db = LocalDatabase::open(fixture.path()).unwrap();

        let hits = db.search(["foo"]);
        assert_eq!(hits.first().map(|(_, relevance)| relevance.kind), Some(MatchKind::ExactName));
    }

    #[test]
    fn matching_is_case_insensitive() {
        let text = desc_text("foo", "unrelated", "");
        let fixture = open_with_packages(&[("foo", &text)]);
        let db = LocalDatabase::open(fixture.path()).unwrap();

        let hits = db.search(["FOO"]);
        assert_eq!(hits.first().map(|(_, relevance)| relevance.kind), Some(MatchKind::ExactName));
    }

    #[test]
    fn exact_provides_outranks_name_prefix() {
        // "foobar" starts with "foo" (NameStartsWith), but also exactly provides "foo",
        // which must win.
        let text = desc_text("foobar", "unrelated", "%PROVIDES%\nfoo\n\n");
        let fixture = open_with_packages(&[("foobar", &text)]);
        let db = LocalDatabase::open(fixture.path()).unwrap();

        let hits = db.search(["foo"]);
        assert_eq!(
            hits.first().map(|(_, relevance)| relevance.kind),
            Some(MatchKind::ExactProvides)
        );
    }

    #[test]
    fn name_starts_with_outranks_name_contains() {
        let text = desc_text("foobar", "unrelated", "");
        let fixture = open_with_packages(&[("foobar", &text)]);
        let db = LocalDatabase::open(fixture.path()).unwrap();

        let hits = db.search(["foo"]);
        assert_eq!(
            hits.first().map(|(_, relevance)| relevance.kind),
            Some(MatchKind::NameStartsWith)
        );
    }

    #[test]
    fn name_contains_is_found_mid_string() {
        let text = desc_text("libfoobar", "unrelated", "");
        let fixture = open_with_packages(&[("libfoobar", &text)]);
        let db = LocalDatabase::open(fixture.path()).unwrap();

        let hits = db.search(["foo"]);
        assert_eq!(
            hits.first().map(|(_, relevance)| relevance.kind),
            Some(MatchKind::NameContains)
        );
    }

    #[test]
    fn description_contains_is_the_fallback() {
        let text = desc_text("bar", "a package about foo things", "");
        let fixture = open_with_packages(&[("bar", &text)]);
        let db = LocalDatabase::open(fixture.path()).unwrap();

        let hits = db.search(["foo"]);
        assert_eq!(
            hits.first().map(|(_, relevance)| relevance.kind),
            Some(MatchKind::DescriptionContains)
        );
    }

    #[test]
    fn exact_group_matches_but_ranks_lowest() {
        let text = desc_text("bar", "unrelated", "%GROUPS%\nfoo\n\n");
        let fixture = open_with_packages(&[("bar", &text)]);
        let db = LocalDatabase::open(fixture.path()).unwrap();

        let hits = db.search(["foo"]);
        assert_eq!(hits.first().map(|(_, relevance)| relevance.kind), Some(MatchKind::ExactGroup));
    }

    #[test]
    fn a_glob_term_matches_the_whole_name() {
        let text = desc_text("libfoobar", "unrelated", "");
        let fixture = open_with_packages(&[("libfoobar", &text)]);
        let db = LocalDatabase::open(fixture.path()).unwrap();

        assert_eq!(
            db.search(["lib*"]).first().map(|(_, relevance)| relevance.kind),
            Some(MatchKind::Glob)
        );
        assert!(db.search(["lib*x"]).is_empty(), "a pattern is anchored to the whole name");
    }

    #[test]
    fn a_glob_term_never_matches_the_description() {
        let text = desc_text("bar", "a package about foo things", "");
        let fixture = open_with_packages(&[("bar", &text)]);
        let db = LocalDatabase::open(fixture.path()).unwrap();

        assert!(db.search(["*foo*"]).is_empty());
    }

    /// The name is tested before `desc` is consulted. So an unreadable `desc` costs a pattern
    /// nothing it could have answered from the name alone.
    #[test]
    fn a_corrupt_desc_package_is_still_found_by_a_pattern_on_its_name() {
        let fixture = DbFixture::new();
        fixture.package("bad-1.0.0-1").desc("not a valid desc at all").build();
        let db = LocalDatabase::open(fixture.path()).unwrap();

        let hits = db.search(["ba*"]);
        let names: Vec<&str> = hits.iter().map(|(pkg, _)| pkg.name().as_ref()).collect();
        assert_eq!(names, ["bad"]);
        assert_eq!(hits.first().map(|(_, relevance)| relevance.kind), Some(MatchKind::Glob));
    }

    /// The same holds for a plain term, at each rank that the name alone decides.
    #[test]
    fn a_corrupt_desc_package_is_still_found_by_a_part_of_its_name() {
        let fixture = DbFixture::new();
        fixture.package("foobar-1.0.0-1").desc("%DEPENDS%\n=1\n").build();
        let db = LocalDatabase::open(fixture.path()).unwrap();
        assert!(db.get_str("foobar").unwrap().eager().is_err());

        for (term, kind) in [
            ("foobar", MatchKind::ExactName),
            ("foo", MatchKind::NameStartsWith),
            ("oba", MatchKind::NameContains),
        ] {
            let kinds: Vec<_> =
                db.search([term]).iter().map(|(_, relevance)| relevance.kind).collect();
            assert_eq!(kinds, [kind], "{term}");
        }
    }

    #[test]
    fn a_group_substring_is_not_a_match() {
        let text = desc_text("bar", "unrelated", "%GROUPS%\nfoobar\n\n");
        let fixture = open_with_packages(&[("bar", &text)]);
        let db = LocalDatabase::open(fixture.path()).unwrap();

        assert!(db.search(["foo"]).is_empty());
    }

    #[test]
    fn search_ignores_a_blank_query() {
        let text = desc_text("foo", "unrelated", "");
        let fixture = open_with_packages(&[("foo", &text)]);
        let db = LocalDatabase::open(fixture.path()).unwrap();

        assert!(db.search(["   "]).is_empty());
    }

    #[test]
    fn search_ignores_an_empty_term_list() {
        let text = desc_text("foo", "unrelated", "");
        let fixture = open_with_packages(&[("foo", &text)]);
        let db = LocalDatabase::open(fixture.path()).unwrap();

        assert!(db.search([]).is_empty());
    }

    #[test]
    fn search_sorts_most_relevant_first_then_shorter_then_by_name() {
        let fixture = open_with_packages(&[
            ("foobar", &desc_text("foobar", "unrelated", "")),
            ("foo", &desc_text("foo", "unrelated", "")),
            ("fooalpha", &desc_text("fooalpha", "unrelated", "")),
            ("fooabc", &desc_text("fooabc", "unrelated", "")),
        ]);
        let db = LocalDatabase::open(fixture.path()).unwrap();

        let hits = db.search(["foo"]);
        let names: Vec<&str> = hits.iter().map(|(pkg, _)| pkg.name().as_ref()).collect();

        assert_eq!(names, ["foo", "fooabc", "foobar", "fooalpha"]);
        assert_eq!(hits.first().map(|(_, relevance)| relevance.kind), Some(MatchKind::ExactName));
    }

    #[test]
    fn search_requires_every_term_to_match() {
        let fixture = open_with_packages(&[
            // Matches "foo" (name) but not "bar" anywhere — must be excluded.
            ("foo", &desc_text("foo", "unrelated", "")),
            // Matches both "foo" (name) and "bar" (description).
            ("foobase", &desc_text("foobase", "something about bar", "")),
        ]);
        let db = LocalDatabase::open(fixture.path()).unwrap();

        let hits = db.search(["foo", "bar"]);
        let names: Vec<&str> = hits.iter().map(|(pkg, _)| pkg.name().as_ref()).collect();

        assert_eq!(names, ["foobase"]);
    }

    #[test]
    fn search_scores_by_the_best_tier_any_term_achieved() {
        let fixture = open_with_packages(&[
            // Only ever description-contains both terms.
            ("other", &desc_text("other", "a firefox compatible web browser", "")),
            // Exactly matches "firefox" and only description-contains "browser" — the
            // combined score must stay at ExactName, not drop to DescriptionContains.
            ("firefox", &desc_text("firefox", "a fast private safe web browser", "")),
        ]);
        let db = LocalDatabase::open(fixture.path()).unwrap();

        let hits = db.search(["firefox", "browser"]);
        let names: Vec<&str> = hits.iter().map(|(pkg, _)| pkg.name().as_ref()).collect();

        assert_eq!(names, ["firefox", "other"]);
        assert_eq!(hits.first().map(|(_, relevance)| relevance.kind), Some(MatchKind::ExactName));
    }

    #[test]
    fn search_skips_a_package_whose_desc_cannot_be_read() {
        let fixture = open_with_packages(&[("good", &desc_text("good", "mentions foo", ""))]);
        fixture.package("bad-1.0.0-1").desc("not a valid desc at all").build();
        let db = LocalDatabase::open(fixture.path()).unwrap();

        let hits = db.search(["foo"]);
        let names: Vec<&str> = hits.iter().map(|(pkg, _)| pkg.name().as_ref()).collect();

        assert_eq!(names, ["good"], "the package with an unreadable desc must be silently skipped");
    }

    /// A search that an exact name match already answers must not read `desc` at all. This is
    /// `LocalDatabase::open`'s "identity is free" property, extended to search.
    #[test]
    fn an_exact_name_search_reads_no_desc() {
        let fixture = open_with_packages(&[
            ("foo", &desc_text("foo", "unrelated", "")),
            ("bar", &desc_text("bar", "unrelated", "")),
        ]);
        let db = LocalDatabase::open(fixture.path()).unwrap();

        let hits = db.search(["foo"]);
        assert_eq!(hits.first().map(|(_, relevance)| relevance.kind), Some(MatchKind::ExactName));

        let foo = db.get_str("foo").unwrap();
        assert!(!foo.is_eager_loaded(), "an exact name match must not force a desc read");
    }

    /// The multi-term case. Every term hitting the name exactly still needs no `desc`. A term
    /// that does not must still be able to consult one.
    #[test]
    fn a_term_beyond_an_exact_name_match_still_consults_desc() {
        let fixture = open_with_packages(&[("foo", &desc_text("foo", "a web browser", ""))]);
        let db = LocalDatabase::open(fixture.path()).unwrap();

        let hits = db.search(["foo", "browser"]);
        assert_eq!(
            hits.first().map(|(_, relevance)| relevance.kind),
            Some(MatchKind::ExactName),
            "the best tier across terms still wins"
        );
        let foo = db.get_str("foo").unwrap();
        assert!(foo.is_eager_loaded(), "the second term can only be answered from desc");
        assert!(!foo.is_desc_loaded(), "a search must not force the full typed parse");
    }

    #[test]
    fn search_still_finds_a_corrupt_desc_package_by_exact_name() {
        let fixture = DbFixture::new();
        fixture.package("bad-1.0.0-1").desc("not a valid desc at all").build();
        let db = LocalDatabase::open(fixture.path()).unwrap();

        let hits = db.search(["bad"]);
        let names: Vec<&str> = hits.iter().map(|(pkg, _)| pkg.name().as_ref()).collect();

        assert_eq!(names, ["bad"]);
        assert_eq!(hits.first().map(|(_, relevance)| relevance.kind), Some(MatchKind::ExactName));
    }
}
