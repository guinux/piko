//! Ranking a repository database's packages against one or more free-text search terms.
//!
//! See [`crate::search`] for [`MatchKind`] itself and the equivalent local-database
//! implementation this mirrors.

use super::package::RepoPackage;
use crate::search::{Relevance, Searchable, rank};

/// One package that matched a search query, together with why it matched.
///
/// See [`super::RepoDatabase::search`].
pub(crate) type SearchHit<'a> = (&'a RepoPackage, Relevance);

/// Ranks `packages` against `terms`, as [`crate::search::rank`] documents.
pub(crate) fn search<'a, 'q>(
    packages: &'a [RepoPackage],
    terms: impl IntoIterator<Item = &'q str>,
) -> Vec<SearchHit<'a>> {
    rank(packages, terms, RepoPackage::name, |package| Some(searchable_from(package)))
}

/// A package's searchable `desc` text, lowercased once.
///
/// None of it forces the full parse of [`RepoPackage::desc`]: `%PROVIDES%` and `%GROUPS%` are
/// parsed at open, and `%DESC%` is read from the retained text. On 15 808 packages, that is 33 ms
/// instead of 265 ms, and 38 MB of memory instead of 107 MB. A package whose full `desc` does not
/// parse stays searchable, and [`RepoPackage::desc`] still returns the failure on every access.
fn searchable_from(package: &RepoPackage) -> Searchable {
    Searchable {
        provides: Searchable::provide_names(package.provides()),
        description: package.description().to_lowercase(),
        groups: package.groups().iter().map(|group| group.to_lowercase()).collect(),
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use std::sync::Arc;

    use crate::desc_compat::UnknownSectionPolicy;

    use super::{
        super::{eager, package::FilesSource, repo_name::RepoName},
        *,
    };
    use crate::{
        eager::RelationBudget,
        entry_name::EntryName,
        limits::Limits,
        search::{MatchKind, best_match, prepare},
    };

    /// Builds a package the way [`super::super::database`] does: eager fields parsed now, and
    /// the text retained for the deferred parse. Going through the real path keeps these tests
    /// honest about which accessor is free and which one loads.
    fn package(name: &str, desc_text: &str) -> RepoPackage {
        let entry = EntryName::parse(&format!("{name}-1.0.0-1")).unwrap();
        let (eager, _) = eager::parse(desc_text, &mut RelationBudget::new(usize::MAX)).unwrap();
        let files =
            Arc::new(FilesSource::unavailable(RepoName::parse("test").unwrap(), Limits::default()));
        RepoPackage::new(entry, eager, desc_text.into(), UnknownSectionPolicy::default(), files)
    }

    /// Scores one package against one query, the way [`combined_match`] would.
    ///
    /// This does the preparation `combined_match` hoists: lowercasing, and compiling a glob
    /// term. So these tests keep exercising the tier logic itself, rather than the caching
    /// around it.
    fn best_match_of(package: &RepoPackage, query: &str) -> Option<MatchKind> {
        let name = package.name().as_ref().to_lowercase();
        let searchable = searchable_from(package);
        let terms = prepare([query]);
        best_match(&name, Some(&searchable), terms.first()?)
    }

    /// A minimal, valid v2 `desc` — no `%MD5SUM%` — with `name`/`description` substituted in,
    /// and optional `%PROVIDES%`/`%GROUPS%` sections appended.
    fn desc_text(name: &str, description: &str, extra: &str) -> String {
        format!(
            "\
%FILENAME%
{name}-1.0.0-1-x86_64.pkg.tar.zst

%NAME%
{name}

%BASE%
{name}

%VERSION%
1.0.0-1

%DESC%
{description}

%CSIZE%
1234

%ISIZE%
5678

%SHA256SUM%
e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855

%ARCH%
x86_64

%BUILDDATE%
1733737242

%PACKAGER%
Foobar McFooface <foobar@mcfooface.org>

{extra}"
        )
    }

    #[test]
    fn exact_name_outranks_everything_else() {
        let text = desc_text("foo", "unrelated text", "%PROVIDES%\nfoo\n\n");
        let pkg = package("foo", &text);

        assert_eq!(best_match_of(&pkg, "foo"), Some(MatchKind::ExactName));
    }

    #[test]
    fn matching_is_case_insensitive() {
        let text = desc_text("foo", "unrelated", "");
        let packages = [package("foo", &text)];

        let hits = search(&packages, ["FOO"]);
        assert_eq!(hits.first().map(|(_, relevance)| relevance.kind), Some(MatchKind::ExactName));
    }

    #[test]
    fn exact_provides_outranks_name_prefix() {
        // "foobar" starts with "foo" (NameStartsWith), but also exactly provides "foo". The
        // exact-provides match must win.
        let text = desc_text("foobar", "unrelated", "%PROVIDES%\nfoo\n\n");
        let pkg = package("foobar", &text);

        assert_eq!(best_match_of(&pkg, "foo"), Some(MatchKind::ExactProvides));
    }

    #[test]
    fn name_starts_with_outranks_name_contains() {
        let text = desc_text("foobar", "unrelated", "");
        let pkg = package("foobar", &text);

        assert_eq!(best_match_of(&pkg, "foo"), Some(MatchKind::NameStartsWith));
    }

    #[test]
    fn name_contains_is_found_mid_string() {
        let text = desc_text("libfoobar", "unrelated", "");
        let pkg = package("libfoobar", &text);

        assert_eq!(best_match_of(&pkg, "foo"), Some(MatchKind::NameContains));
    }

    #[test]
    fn description_contains_is_the_fallback() {
        let text = desc_text("bar", "a package about foo things", "");
        let pkg = package("bar", &text);

        assert_eq!(best_match_of(&pkg, "foo"), Some(MatchKind::DescriptionContains));
    }

    /// The description is read from the text, so an invalid field elsewhere in the `desc` does
    /// not hide it, and a search converts no `desc`.
    #[test]
    fn a_description_is_found_when_another_field_is_invalid() {
        let text = desc_text("foo", "a web browser", "").replace("x86_64\n\n", "not an arch!\n\n");
        let packages = [package("foo", &text)];

        assert_eq!(search(&packages, ["browser"]).len(), 1);
        assert!(packages.iter().all(|package| package.desc().is_err()), "the arch must be invalid");
    }

    #[test]
    fn exact_group_matches_but_ranks_lowest() {
        let text = desc_text("bar", "unrelated", "%GROUPS%\nfoo\n\n");
        let pkg = package("bar", &text);

        assert_eq!(best_match_of(&pkg, "foo"), Some(MatchKind::ExactGroup));
    }

    #[test]
    fn a_glob_term_matches_the_whole_name() {
        let text = desc_text("libfoobar", "unrelated", "");
        let pkg = package("libfoobar", &text);

        assert_eq!(best_match_of(&pkg, "lib*"), Some(MatchKind::Glob));
        assert_eq!(best_match_of(&pkg, "*foo*"), Some(MatchKind::Glob));
        assert_eq!(best_match_of(&pkg, "libfoo?ar"), Some(MatchKind::Glob));
    }

    /// A pattern is anchored, unlike the substring tiers beside it.
    #[test]
    fn a_glob_term_is_anchored() {
        let text = desc_text("python3-extra", "unrelated", "");
        let pkg = package("python3-extra", &text);

        assert_eq!(best_match_of(&pkg, "pyth*n"), None);
        assert_eq!(best_match_of(&pkg, "pyth*n*"), Some(MatchKind::Glob));
    }

    #[test]
    fn a_glob_term_matches_a_provides_name_and_a_group() {
        let provides = desc_text("bar", "unrelated", "%PROVIDES%\nlibfoo\n\n");
        assert_eq!(best_match_of(&package("bar", &provides), "libf*"), Some(MatchKind::Glob));

        let groups = desc_text("bar", "unrelated", "%GROUPS%\ntools\n\n");
        assert_eq!(best_match_of(&package("bar", &groups), "too*"), Some(MatchKind::Glob));
    }

    /// A pattern anchored to the whole string cannot match a sentence. Matching it unanchored
    /// would make `*` select every package there is. So `%DESC%` has no glob tier.
    #[test]
    fn a_glob_term_never_matches_the_description() {
        let text = desc_text("bar", "a package about foo things", "");
        let pkg = package("bar", &text);

        assert_eq!(best_match_of(&pkg, "*foo*"), None);
    }

    #[test]
    fn a_glob_term_is_lowercased_before_it_is_compiled() {
        let text = desc_text("python-foo", "unrelated", "");
        let packages = [package("python-foo", &text)];

        let hits = search(&packages, ["PYTHON-*"]);
        assert_eq!(hits.first().map(|(_, relevance)| relevance.kind), Some(MatchKind::Glob));
    }

    /// The tier sits below the two exact ones and above the two unanchored name ones. That is
    /// only visible in a search mixing a pattern with a plain term, since a pattern alone can
    /// score nothing else. Here `foo` scores `ExactName` for the plain term and `Glob` for the
    /// pattern, keeping the higher. `foobar` scores `NameStartsWith` and `Glob`, keeping `Glob`.
    #[test]
    fn a_glob_hit_ranks_below_an_exact_name_and_above_a_name_prefix() {
        let packages = [
            package("foobar", &desc_text("foobar", "unrelated", "")),
            package("foo", &desc_text("foo", "unrelated", "")),
        ];

        let hits = search(&packages, ["foo", "fo*"]);
        let scored: Vec<(&str, MatchKind)> =
            hits.iter().map(|(pkg, kind)| (pkg.name().as_ref(), kind.kind)).collect();

        assert_eq!(scored, [("foo", MatchKind::ExactName), ("foobar", MatchKind::Glob)]);
    }

    /// A pattern that happens to match a name exactly still scores `Glob`. The exact tiers are
    /// about a term that *is* the string, and a pattern never is one.
    #[test]
    fn a_glob_matching_a_whole_name_is_still_a_glob_hit() {
        let packages = [package("foo", &desc_text("foo", "unrelated", ""))];

        let hits = search(&packages, ["fo*"]);
        assert_eq!(hits.first().map(|(_, relevance)| relevance.kind), Some(MatchKind::Glob));
    }

    #[test]
    fn a_group_substring_is_not_a_match() {
        let text = desc_text("bar", "unrelated", "%GROUPS%\nfoobar\n\n");
        let pkg = package("bar", &text);

        assert_eq!(best_match_of(&pkg, "foo"), None);
    }

    #[test]
    fn no_match_returns_none() {
        let text = desc_text("bar", "unrelated", "");
        let pkg = package("bar", &text);

        assert_eq!(best_match_of(&pkg, "zzz"), None);
    }

    #[test]
    fn search_ignores_a_blank_query() {
        let text = desc_text("foo", "unrelated", "");
        let packages = [package("foo", &text)];

        assert!(search(&packages, ["   "]).is_empty());
    }

    #[test]
    fn search_ignores_an_empty_term_list() {
        let text = desc_text("foo", "unrelated", "");
        let packages = [package("foo", &text)];

        assert!(search(&packages, []).is_empty());
    }

    #[test]
    fn search_drops_blank_terms_from_a_mixed_list() {
        let text = desc_text("foo", "unrelated", "");
        let packages = [package("foo", &text)];

        let hits = search(&packages, ["foo", "  "]);
        assert_eq!(hits.first().map(|(pkg, _)| pkg.name().as_ref()), Some("foo"));
    }

    #[test]
    fn search_sorts_most_relevant_first_then_shorter_then_by_name() {
        let exact = package("foo", &desc_text("foo", "unrelated", ""));
        let prefix_b = package("foobar", &desc_text("foobar", "unrelated", ""));
        let prefix_a = package("fooalpha", &desc_text("fooalpha", "unrelated", ""));
        let prefix_c = package("fooabc", &desc_text("fooabc", "unrelated", ""));
        let packages = [prefix_b, exact, prefix_a, prefix_c];

        let hits = search(&packages, ["foo"]);
        let names: Vec<&str> = hits.iter().map(|(pkg, _)| pkg.name().as_ref()).collect();

        assert_eq!(names, ["foo", "fooabc", "foobar", "fooalpha"]);
        assert_eq!(hits.first().map(|(_, relevance)| relevance.kind), Some(MatchKind::ExactName));
    }

    /// A term that starts a segment of the name ranks before one inside a word, whatever the
    /// lengths.
    #[test]
    fn a_term_that_starts_a_segment_ranks_before_one_inside_a_word() {
        let inside = package("neovim", &desc_text("neovim", "unrelated", ""));
        let segment = package("python-vim", &desc_text("python-vim", "unrelated", ""));
        let packages = [inside, segment];

        let hits = search(&packages, ["vim"]);
        let names: Vec<&str> = hits.iter().map(|(pkg, _)| pkg.name().as_ref()).collect();

        assert_eq!(names, ["python-vim", "neovim"]);
        assert!(hits.iter().all(|(_, relevance)| relevance.kind == MatchKind::NameContains));
    }

    /// A description that holds the term as a whole word ranks before one that holds it inside
    /// a word.
    #[test]
    fn a_whole_word_of_the_description_ranks_before_a_part_of_a_word() {
        let part = package("aaa", &desc_text("aaa", "an editorial tool", ""));
        let word = package("zzz", &desc_text("zzz", "a text editor", ""));
        let packages = [part, word];

        let hits = search(&packages, ["editor"]);
        let names: Vec<&str> = hits.iter().map(|(pkg, _)| pkg.name().as_ref()).collect();

        assert_eq!(names, ["zzz", "aaa"]);
    }

    /// An exact group ranks above a description that names the group.
    #[test]
    fn an_exact_group_ranks_above_a_description() {
        let described = package("aaa", &desc_text("aaa", "a tool for xorg", ""));
        let member = package("zzz", &desc_text("zzz", "unrelated", "%GROUPS%\nxorg\n\n"));
        let packages = [described, member];

        let hits = search(&packages, ["xorg"]);
        let names: Vec<&str> = hits.iter().map(|(pkg, _)| pkg.name().as_ref()).collect();

        assert_eq!(names, ["zzz", "aaa"]);
    }

    #[test]
    fn search_skips_packages_with_no_match() {
        let matching = package("foo", &desc_text("foo", "unrelated", ""));
        let not_matching = package("bar", &desc_text("bar", "unrelated", ""));
        let packages = [matching, not_matching];

        let hits = search(&packages, ["foo"]);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits.first().map(|(pkg, _)| pkg.name().as_ref()), Some("foo"));
    }

    #[test]
    fn search_requires_every_term_to_match() {
        // Matches "foo" (name) but not "zzz" anywhere. Must be excluded.
        let partial = package("foo", &desc_text("foo", "unrelated", ""));
        // Matches both "foo" (name) and "bar" (description).
        let full = package("foobase", &desc_text("foobase", "something about bar", ""));
        let packages = [partial, full];

        let hits = search(&packages, ["foo", "bar"]);
        let names: Vec<&str> = hits.iter().map(|(pkg, _)| pkg.name().as_ref()).collect();

        assert_eq!(names, ["foobase"]);
    }

    #[test]
    fn search_scores_by_the_best_tier_any_term_achieved() {
        // Exactly matches "firefox" (ExactName) and only description-contains "browser"
        // (DescriptionContains). The combined score must stay at ExactName, not drop to
        // DescriptionContains.
        let exact_plus_weak =
            package("firefox", &desc_text("firefox", "a fast private safe web browser", ""));
        // Only ever description-contains both terms.
        let weak_plus_weak =
            package("other", &desc_text("other", "a firefox compatible web browser", ""));
        let packages = [weak_plus_weak, exact_plus_weak];

        let hits = search(&packages, ["firefox", "browser"]);
        let names: Vec<&str> = hits.iter().map(|(pkg, _)| pkg.name().as_ref()).collect();

        assert_eq!(names, ["firefox", "other"]);
        assert_eq!(hits.first().map(|(_, relevance)| relevance.kind), Some(MatchKind::ExactName));
    }
}
