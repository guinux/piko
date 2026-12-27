//! How a package matched a search query.
//!
//! [`MatchKind`] and [`Relevance`] are shared between the local and repository searches, so both
//! rank hits the same way. The ordering a user sees does not depend on which database answered.
//! The searches themselves differ, because the two package types do, and live in
//! `local::search` and `repo::search`. [`hide_installed`] combines the two, and [`compare`]
//! orders their hits in one list.

use std::cmp::{Ordering, Reverse};

use alpm_types::{Name, RelationOrSoname};

use crate::glob::{Glob, is_pattern};
use crate::local::{LocalDatabase, LocalPackage};
use crate::repo::{RepoDatabase, RepoPackage, SearchHit};

/// How a package matched a single search term.
///
/// Variants are declared least-relevant first, so the derived [`Ord`] ranks
/// [`MatchKind::ExactName`] highest. [`LocalDatabase::search`](crate::local::LocalDatabase::search)
/// and [`RepoDatabase::search`](crate::repo::RepoDatabase::search) both sort hits by this
/// order, most relevant first. A package that matches a single term in more than one way is
/// scored by its single best match. A search with several terms requires every term to match;
/// the per-term [`MatchKind`]s then combine by taking the best of them. See those methods for
/// the exact rule.
#[derive(Clone, Copy, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum MatchKind {
    /// The package's `%DESC%` contains the query.
    DescriptionContains,
    /// The query exactly matches one of the package's `%GROUPS%`. It ranks above a description:
    /// a user who types `xorg` looks for the members of the group, not for every description
    /// that names it.
    ExactGroup,
    /// The package name contains the query.
    NameContains,
    /// The package name starts with the query.
    NameStartsWith,
    /// The query is a glob pattern. It matches the whole of the package name, of one of its
    /// `%PROVIDES%` names, or of one of its `%GROUPS%` entries.
    ///
    /// This ranks above the two unanchored name tiers and below the two exact ones. That is
    /// where its specificity sits. A glob is anchored to the whole string, unlike a prefix or
    /// a substring. It still names a set rather than one string. The position only shows in a
    /// search mixing a pattern with a plain term, since a pattern can score nothing else.
    ///
    /// `%DESC%` is deliberately not matched. A pattern anchored to the whole string cannot
    /// match a sentence. Matching it unanchored would make `*` select every package there
    /// is.
    Glob,
    /// The query exactly matches the name of one of the package's `%PROVIDES%`.
    ExactProvides,
    /// The query exactly matches the package name.
    ExactName,
}

/// How well a package matched a search: its [`MatchKind`], then how closely it matched within
/// that tier. A greater value is more relevant.
///
/// Within a name tier ([`MatchKind::NameStartsWith`], [`MatchKind::NameContains`]), a term that
/// starts a segment of the name (`-`, `_`, `.` and `+` separate them) ranks first: `python-vim`
/// before `neovim`. Then the shorter name ranks first: `vim-ale` before `vim-spell-af`, because
/// fewer characters were not asked for. Within [`MatchKind::DescriptionContains`], a term found
/// as a whole word ranks first. The other tiers compare by their kind alone.
#[derive(Clone, Copy, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[non_exhaustive]
pub struct Relevance {
    /// The tier of the match.
    pub kind: MatchKind,
    /// Whether the term starts a segment of the name, or is a whole word of the description.
    pub at_word: bool,
    /// The length of the name in characters, in a name tier; 0 otherwise. Reversed, so the
    /// shorter name is the greater value.
    length: Reverse<usize>,
}

impl Relevance {
    /// The relevance of a match of `kind` for `term`, against the lowercased `name` and
    /// `searchable`.
    fn of(kind: MatchKind, name: &str, searchable: Option<&Searchable>, term: &Term) -> Self {
        let Term::Text(query) = term else {
            return Self { kind, at_word: false, length: Reverse(0) };
        };
        let (at_word, length) = match kind {
            MatchKind::NameStartsWith => (true, name.chars().count()),
            MatchKind::NameContains => (starts_a_segment(name, query), name.chars().count()),
            MatchKind::DescriptionContains => {
                let whole = searchable.is_some_and(|each| is_a_word(&each.description, query));
                (whole, 0)
            }
            _ => (false, 0),
        };
        Self { kind, at_word, length: Reverse(length) }
    }
}

/// Whether `query` occurs in `name` at the start of a segment: at its start, or after `-`,
/// `_`, `.` or `+`.
fn starts_a_segment(name: &str, query: &str) -> bool {
    name.match_indices(query).any(|(at, _)| {
        name.get(..at)
            .is_none_or(|before| before.chars().next_back().is_none_or(|c| "-_.+".contains(c)))
    })
}

/// Whether `query` occurs in `text` as a whole word: with no letter or digit just before or
/// just after it.
fn is_a_word(text: &str, query: &str) -> bool {
    text.match_indices(query).any(|(at, found)| {
        let before = text.get(..at).and_then(|before| before.chars().next_back());
        let after =
            text.get(at.saturating_add(found.len())..).and_then(|after| after.chars().next());
        !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
    })
}

/// Where a search hit comes from, as [`compare`] orders it in a list that holds the hits of the
/// local database and of every repository.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Placement<'a> {
    /// How well the package matched.
    pub relevance: Relevance,
    /// Whether the hit is an installed package.
    pub installed: bool,
    /// The package name.
    pub name: &'a str,
    /// The position of its repository in `pacman.conf`. An installed hit can carry any value:
    /// [`hide_installed`] leaves no repository hit of the same name.
    pub repository: usize,
}

/// Orders two search hits of one list: the more relevant first, then an installed package, then
/// by name across every repository, then by repository priority for one name that two
/// repositories hold.
///
/// Repository priority comes last on purpose. A result list read by name is what a user scans,
/// and the priority matters only to tell two copies of one package apart.
#[must_use]
pub fn compare(left: &Placement<'_>, right: &Placement<'_>) -> Ordering {
    right
        .relevance
        .cmp(&left.relevance)
        .then_with(|| right.installed.cmp(&left.installed))
        .then_with(|| left.name.cmp(right.name))
        .then_with(|| left.repository.cmp(&right.repository))
}

/// One search term, prepared once for a whole search.
#[derive(Debug)]
pub(crate) enum Term {
    /// Matched case-insensitively by equality, prefix or substring — what every term without a
    /// glob metacharacter does.
    Text(String),
    /// Matched as a whole-string glob against the name, each `%PROVIDES%` name and each
    /// `%GROUPS%` entry.
    Glob(Glob),
}

impl Term {
    /// Whether this term is the plain text `name`.
    fn is_text(&self, name: &str) -> bool {
        matches!(self, Self::Text(query) if query == name)
    }
}

/// Trims `terms`, drops the blank ones, lowercases each, and compiles the ones carrying a glob
/// metacharacter.
///
/// The compile happens here, once per search. Compiling inside the per-package loop would
/// decode the same pattern once per (package, term) pair. On a real `extra` that is
/// about 15 000 times per term. This is the same reason each side's `combined_match` hoists the
/// package's own lowercasing out of [`best_match`].
///
/// A pattern is lowercased before it is compiled, exactly as a text term is, so `PYTHON-*`
/// matches `python-foo`. [`Glob`] itself is case-sensitive. The target side depends on that,
/// and normalising is this search's business rather than the matcher's.
pub(crate) fn prepare<'q>(terms: impl IntoIterator<Item = &'q str>) -> Vec<Term> {
    terms
        .into_iter()
        .map(str::trim)
        .filter(|term| !term.is_empty())
        .map(str::to_lowercase)
        .map(|term| if is_pattern(&term) { Term::Glob(Glob::new(&term)) } else { Term::Text(term) })
        .collect()
}

/// Scores every package in `packages` against `terms`, returning only those that matched
/// **every** term, each with its [`Relevance`].
///
/// Comparisons are case-insensitive. Blank (or all-whitespace) terms are dropped. If nothing
/// is left after that, nothing matches. That covers an empty `terms` and every term blank
/// alike. "No term" is never treated as an automatic pass.
///
/// A term carrying `*`, `?` or `[` is a glob pattern. It is matched against the whole name,
/// `%PROVIDES%` name or `%GROUPS%` entry. See [`MatchKind::Glob`]. Each package appears at most
/// once, scored by the single highest [`Relevance`] any one of its (all-matching) terms
/// achieved. The AND requirement above already guarantees every term matched *something*, so
/// this score is purely a ranking signal. A package that matches one term exactly stays ranked
/// at [`MatchKind::ExactName`], even if a second term only matched its description. Results are
/// sorted most-relevant-first, then by name to break ties deterministically.
///
/// `searchable` builds a package's `desc` text, or `None` when its `desc` cannot be read. It is
/// called only when some term is not the package's exact name.
pub(crate) fn rank<'a, 'q, P>(
    packages: &'a [P],
    terms: impl IntoIterator<Item = &'q str>,
    name: impl Fn(&P) -> &Name,
    searchable: impl Fn(&P) -> Option<Searchable>,
) -> Vec<(&'a P, Relevance)> {
    let terms = prepare(terms);
    if terms.is_empty() {
        return Vec::new();
    }

    let mut hits: Vec<(&'a P, Relevance)> = packages
        .iter()
        .filter_map(|package| {
            combined_match(name(package), || searchable(package), &terms)
                .map(|kind| (package, kind))
        })
        .collect();

    hits.sort_by(|(left, left_kind), (right, right_kind)| {
        right_kind.cmp(left_kind).then_with(|| name(left).cmp(name(right)))
    });
    hits
}

/// The best [`Relevance`] achieved across `terms`, if the package matches every one of them.
///
/// `terms` must be non-empty. Returns `None` as soon as any term fails to match at all, which
/// is the AND requirement, without evaluating the remaining terms.
///
/// The package's own lowercased text is built **here**, once, rather than inside
/// [`best_match`] per term. Matching is case-insensitive. The lowercasing covers the name,
/// every `%PROVIDES%` entry, the description and every group. Doing it once per (package, term)
/// pair would allocate `terms.len()` times more than the search needs. On the real `extra`
/// repository (about 15 000 packages), a three-term search allocates a third as much this way.
fn combined_match(
    name: &Name,
    searchable: impl FnOnce() -> Option<Searchable>,
    terms: &[Term],
) -> Option<Relevance> {
    let name = name.as_ref().to_lowercase();

    // An exact name match outranks everything and needs nothing from `desc`. A search whose
    // every term hits the name never builds a `Searchable`.
    let searchable = if every_term_is_the_name(terms, &name) { None } else { searchable() };

    let mut best: Option<Relevance> = None;
    for term in terms {
        let kind = best_match(&name, searchable.as_ref(), term)?;
        let relevance = Relevance::of(kind, &name, searchable.as_ref(), term);
        best = Some(best.map_or(relevance, |current| current.max(relevance)));
    }
    best
}

/// Whether every term in `terms` is the plain text `name`.
///
/// When it is, the package's `desc` answers nothing already answered at
/// [`MatchKind::ExactName`]. So neither side builds a [`Searchable`] for it.
pub(crate) fn every_term_is_the_name(terms: &[Term], name: &str) -> bool {
    terms.iter().all(|term| term.is_text(name))
}

/// A package's searchable `desc` text, lowercased once.
///
/// One type for both databases. The two sides read their fields from different places, so each
/// keeps its own constructor. A second copy of the struct would be a second place for the
/// tiers below to drift apart.
pub(crate) struct Searchable {
    /// Every `%PROVIDES%` entry that names a package. A soname is not one, and is never
    /// matched.
    pub provides: Vec<String>,
    pub description: String,
    pub groups: Vec<String>,
}

impl Searchable {
    /// Lowercases the `%PROVIDES%` entries that name a package, dropping the sonames.
    pub(crate) fn provide_names<'p>(
        provides: impl IntoIterator<Item = &'p RelationOrSoname>,
    ) -> Vec<String> {
        provides
            .into_iter()
            .filter_map(|provide| match provide {
                RelationOrSoname::Relation(relation) => Some(relation.name.as_ref().to_lowercase()),
                _ => None,
            })
            .collect()
    }
}

/// The single highest-ranked way a package matches `term`, if any.
///
/// `name` and everything in `searchable` must already be trimmed and lowercased, as
/// [`prepare`] has already done for the term. `searchable` is `None` when the caller either
/// knows it is not needed, or could not read the package's `desc`.
pub(crate) fn best_match(
    name: &str,
    searchable: Option<&Searchable>,
    term: &Term,
) -> Option<MatchKind> {
    match term {
        Term::Text(query) => {
            if name == query {
                // Nothing else could outrank this, so there is no reason to inspect `desc`.
                return Some(MatchKind::ExactName);
            }
            // The name needs no `searchable`, so a package whose `desc` cannot be read is still
            // found by a part of its name.
            let in_desc = searchable.and_then(|searchable| {
                [
                    searchable
                        .provides
                        .iter()
                        .any(|provide| provide == query)
                        .then_some(MatchKind::ExactProvides),
                    searchable
                        .description
                        .contains(query)
                        .then_some(MatchKind::DescriptionContains),
                    searchable
                        .groups
                        .iter()
                        .any(|group| group == query)
                        .then_some(MatchKind::ExactGroup),
                ]
                .into_iter()
                .flatten()
                .max()
            });
            [
                in_desc,
                name.starts_with(query).then_some(MatchKind::NameStartsWith),
                name.contains(query).then_some(MatchKind::NameContains),
            ]
            .into_iter()
            .flatten()
            .max()
        }
        Term::Glob(glob) => {
            // Tested before `searchable`, so a package whose `desc` cannot be read is still
            // found by a pattern its name matches.
            if glob.matches(name) {
                return Some(MatchKind::Glob);
            }
            let searchable = searchable?;
            (searchable.provides.iter().any(|provide| glob.matches(provide))
                || searchable.groups.iter().any(|group| glob.matches(group)))
            .then_some(MatchKind::Glob)
        }
    }
}

/// Drops a repository search hit whenever `installed` already has a package of that name.
///
/// [`LocalDatabase::search`] and [`crate::repo::RepoDatabase::search`] each match
/// independently against their own database. A package that is both installed and present in
/// a repository is found by both. piko's `search` subcommand shows it once, as the local hit,
/// and calls this function to drop the repository one. The check is by name alone, not by
/// whether the local search matched the same terms. An installed package hides its repository
/// entry even when only the repository's description matches a term the installed one's does
/// not.
#[must_use]
pub fn hide_installed<'a>(
    hits: Vec<SearchHit<'a>>,
    installed: &LocalDatabase,
) -> Vec<SearchHit<'a>> {
    hits.into_iter().filter(|(package, _)| installed.get(package.name()).is_none()).collect()
}

/// Which database answered a name lookup that checked installed packages before any repository.
#[derive(Debug)]
pub enum LocalOrRepo<'a> {
    /// `name` is installed.
    Local(&'a LocalPackage),
    /// `name` is not installed, but present in `dbs[.0]`.
    Repo(usize, &'a RepoPackage),
}

/// Resolves `name` against `local` first, then `dbs` in file (priority) order.
///
/// `piko files` and `piko info` both default to this rule when neither `--installed` nor `--repo`
/// narrows the source.
#[must_use]
pub fn resolve_installed_or_repo<'a>(
    local: &'a LocalDatabase,
    dbs: &'a [RepoDatabase],
    name: &str,
) -> Option<LocalOrRepo<'a>> {
    if let Some(package) = local.get_str(name) {
        return Some(LocalOrRepo::Local(package));
    }
    dbs.iter()
        .enumerate()
        .find_map(|(index, db)| db.get_str(name).map(|package| (index, package)))
        .map(|(index, package)| LocalOrRepo::Repo(index, package))
}

/// The repository an installed package named `name` comes from: the first of `dbs`, in file
/// (priority) order, that holds a package of that name.
///
/// This is the rule `pacman -Qm` applies in reverse. A package that no repository holds is
/// foreign, and has no repository. The versions are not compared: a package one release behind
/// its repository still comes from it.
#[must_use]
pub fn repository_of<'a>(dbs: &'a [RepoDatabase], name: &str) -> Option<&'a RepoDatabase> {
    dbs.iter().find(|db| db.get_str(name).is_some())
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;

    /// A placement of `name`, matched by its name prefix.
    fn placed(name: &str, installed: bool, repository: usize) -> Placement<'_> {
        let relevance =
            Relevance::of(MatchKind::NameStartsWith, name, None, &Term::Text("vim".to_owned()));
        Placement { relevance, installed, name, repository }
    }

    /// One list orders its hits by relevance, then installed first, then by name across the
    /// repositories, then by repository for one name.
    #[test]
    fn hits_are_ordered_by_relevance_then_installed_then_name_then_repository() {
        let mut hits = [
            placed("vim-ab", false, 0),
            placed("vim-zz", false, 0),
            placed("vim-aa", false, 1),
            placed("vim-zz", true, 2),
            placed("vim-ab", false, 1),
            placed("vim-longer", false, 0),
        ];
        hits.sort_by(compare);
        let order: Vec<(&str, bool, usize)> =
            hits.iter().map(|hit| (hit.name, hit.installed, hit.repository)).collect();
        assert_eq!(
            order,
            [
                ("vim-zz", true, 2),
                ("vim-aa", false, 1),
                ("vim-ab", false, 0),
                ("vim-ab", false, 1),
                ("vim-zz", false, 0),
                ("vim-longer", false, 0),
            ]
        );
    }
    use crate::fixture::{DbFixture, RepoFixture};
    use crate::repo::RepoDatabase;

    fn local_db(fixture: &DbFixture, packages: &[&str]) -> LocalDatabase {
        for name in packages {
            fixture.package(&format!("{name}-1.0.0-1")).with_defaults().build();
        }
        LocalDatabase::open(fixture.path()).unwrap()
    }

    /// A minimal, valid v2 repository `desc`, with `name` substituted in.
    fn repo_desc_text(name: &str) -> String {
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
An example package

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

"
        )
    }

    fn repo_db(fixture: &RepoFixture, packages: &[&str]) -> RepoDatabase {
        named_repo_db(fixture, "core", packages)
    }

    fn named_repo_db(fixture: &RepoFixture, repo: &str, packages: &[&str]) -> RepoDatabase {
        let entries: Vec<(String, Vec<u8>)> = packages
            .iter()
            .map(|name| (format!("{name}-1.0.0-1/desc"), repo_desc_text(name).into_bytes()))
            .collect();
        let entry_refs: Vec<(&str, &[u8])> =
            entries.iter().map(|(path, content)| (path.as_str(), content.as_slice())).collect();
        let path = fixture.write_gzip_archive(&format!("{repo}.db"), &entry_refs);
        RepoDatabase::open(path).unwrap()
    }

    #[test]
    fn drops_a_repo_hit_for_an_installed_package() {
        let local_fixture = DbFixture::new();
        let local = local_db(&local_fixture, &["foo"]);
        let repo_fixture = RepoFixture::new();
        let repo = repo_db(&repo_fixture, &["foo", "foobar"]);

        let hits = hide_installed(repo.search(["foo"]), &local);
        let names: Vec<&str> = hits.iter().map(|(pkg, _)| pkg.name().as_ref()).collect();

        assert_eq!(names, ["foobar"], "foo is installed, so its repo hit must be dropped");
    }

    #[test]
    fn keeps_every_hit_when_nothing_is_installed() {
        let local_fixture = DbFixture::new();
        let local = local_db(&local_fixture, &[]);
        let repo_fixture = RepoFixture::new();
        let repo = repo_db(&repo_fixture, &["foo", "foobar"]);

        let hits = hide_installed(repo.search(["foo"]), &local);
        let names: Vec<&str> = hits.iter().map(|(pkg, _)| pkg.name().as_ref()).collect();

        assert_eq!(names, ["foo", "foobar"]);
    }

    #[test]
    fn an_installed_package_comes_from_the_first_repository_that_holds_it() {
        let fixture = RepoFixture::new();
        let dbs = [
            named_repo_db(&fixture, "core", &["bash"]),
            named_repo_db(&fixture, "extra", &["bash", "vim"]),
        ];

        let name_of = |name| repository_of(&dbs, name).map(|db| db.name().to_string());

        assert_eq!(name_of("bash").as_deref(), Some("core"), "core is listed first");
        assert_eq!(name_of("vim").as_deref(), Some("extra"));
        assert_eq!(name_of("foreign"), None, "a foreign package has no repository");
    }
}
