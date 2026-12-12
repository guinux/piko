//! Resolving a package name to a single sync-repository package, honoring `pacman.conf`'s
//! repository order (priority) and each repository's `Usage` directive.
//!
//! [`SyncRepos::find_literal_satisfier`] mirrors the *literal name* step of libalpm's
//! `resolvedep` (`deps.c`). It walks configured repositories in file order, which **is**
//! priority. It skips any whose `Usage` lacks `Install` and `Upgrade`
//! (`db->usage & (ALPM_DB_USAGE_INSTALL|ALPM_DB_USAGE_UPGRADE)`). It returns the first exact
//! name match. This is the "a name can legitimately exist in both `core` and `extra`" case. It
//! is the order-and-gate piece of dependency resolution, which stands on its own ahead of the
//! rest.
//!
//! [`IgnoreList`] additionally applies `pacman.conf`'s `IgnorePkg`/`IgnoreGroup`, matching
//! `alpm_pkg_should_ignore` (`package.c`). A literal match whose name or whose group is ignored
//! is treated as if that repository did not carry it at all. Resolution then falls through to
//! the next repository in priority order. That is libalpm's non-interactive path through
//! `resolvedep`, where `prompt == 0` means warn and `continue` rather than asking
//! `ALPM_QUESTION_INSTALL_IGNOREPKG`. piko never asks that question. An ignored package is
//! reported and left alone, never installed.
//!
//! Nothing is logged here, since `piko-db` never calls a logging macro. The reason travels as a
//! return value instead. [`IgnoreList::reason`] answers *which* list covered a package and which
//! pattern matched. [`SyncRepos::ignored_satisfiers`] answers what an empty
//! [`SyncRepos::find_satisfiers`] threw away. Without them, an ignored match and a genuinely
//! absent one are indistinguishable. A caller reporting "not found in any configured repository"
//! for an ignored package then states something false.
//!
//! [`SyncRepos::find_literal_satisfier`] also honors a version constraint, if `dep` carries one
//! (`foo>=1.0`, `foo=1.2.3-1`, ...). This is `_alpm_depcmp_literal`'s other half in `deps.c`:
//! name equality *and* `dep_vercmp(pkg->version, dep->mod, dep->version)`. Nothing here
//! reimplements comparison or parsing. `PackageRelation`'s `FromStr` impl already splits a
//! dependency string into `name`/`version_requirement`, where a bare name yields `None`,
//! matching `ALPM_DEP_MOD_ANY`'s "any version satisfies".
//! [`alpm_types::VersionRequirement::is_satisfied_by`] already evaluates the operator. That
//! includes `dep_vercmp`'s own `parseEVR`-derived rule: a constraint with no `pkgrel` is
//! satisfied by any `pkgrel` of a matching `pkgver`. The only piece piko supplies is one
//! conversion:
//! [`crate::repo::RepoPackage::version`]'s [`alpm_types::FullVersion`] (mandatory `pkgrel`)
//! becomes the [`alpm_types::Version`] (optional `pkgrel`) `VersionRequirement` compares
//! against. That is a lossless `From` conversion the crate already provides. A version mismatch
//! is treated exactly like an [`IgnoreList`] mismatch. That repository's match is skipped, and
//! resolution falls through to the next repository in priority order. `resolvedep`'s per-db loop
//! does the same when `_alpm_depcmp_literal` returns false.
//!
//! [`SyncRepos::find_satisfiers`] implements the rest of `resolvedep`'s two-step control flow.
//! That includes its `%PROVIDES%` step. That step covers a soname (`lib:libfoo.so.1`,
//! `libfoo.so=1-64`, ...) as well as a plain named relation (`provides = python` satisfying a
//! dependency on `python3`). It returns every match rather than picking one. Real libalpm
//! collects a `providers` list and asks `ALPM_QUESTION_SELECT_PROVIDER` when there is more than
//! one. This module asks nothing. It returns the whole list and leaves the choice to the caller.
//! The planner is where that choice is made. [`crate::solve::ambiguities`] returns the question
//! as data, and [`crate::solve::Request::choose_provider`] answers it, so that a library still
//! prompts nobody. Two steps, in this exact order, mirroring `resolvedep` (`deps.c`)
//! field-for-field:
//!
//! 1. **Literal match first, and only.** If [`SyncRepos::find_literal_satisfier`] finds a match,
//!    that single package *is* the result. Step 2 is not even attempted. This is where "a
//!    package automatically provides its own name and version" comes from. Self-satisfaction is
//!    `_alpm_depcmp_literal`, not something a package needs to list in its own `%PROVIDES%`.
//!    Real libalpm's step 1 `return`s immediately on a literal hit, before ever looking at
//!    `%PROVIDES%`. Only the earliest-priority repository's literal match is ever considered
//!    here, same as [`SyncRepos::find_literal_satisfier`] alone.
//! 2. **`%PROVIDES%` scan, only if step 1 found nothing usable** (absent everywhere, or every
//!    occurrence was `IgnorePkg`'d or version-mismatched). Unlike step 1, this does not stop at
//!    the first repository. Every `Usage`-gated, non-ignored package across *every* configured
//!    repository whose `%PROVIDES%` satisfies `dep` is collected, in repository-then-scan order.
//!    That is real libalpm's `providers` list, gathered across all `dbs` rather than truncated
//!    at the first hit. A package literally named `dep`'s name is skipped here even when its
//!    version did not satisfy step 1. That matches `resolvedep`'s own
//!    `pkg->name_hash != dep->name_hash` guard: a same-named-but-wrong-version package cannot
//!    reappear as its own "provider". For a soname target this step is the *only* one that ever
//!    runs, since a soname is never a package's own name. A `%PROVIDES%` entry then counts only
//!    if it is [`alpm_types::RelationOrSoname`]'s derived structural equality with `dep`. That
//!    is the **alpm-soname** "exact match" rule, with no compatible-range notion to evaluate.
//!    For a plain name/version target, a `%PROVIDES%` entry only counts if it is itself an
//!    exact-version provide (`foo=1.2.3`, i.e. `VersionComparison::Equal`) whenever `dep`
//!    carries a version constraint. `_alpm_depcmp_provides` (`deps.c`) never lets an unversioned
//!    provide satisfy a versioned dependency, nor a non-`=` one. That is matched here
//!    field-for-field.
//!
//! This intentionally does **not** use the `alpm-soname` crate. That crate *extracts* soname
//! data from ELF files (`SONAME`/`NEEDED` fields) to *produce* `%DEPENDS%`/`%PROVIDES%` entries
//! at package-build time (`makepkg`'s `autodeps`). piko is a database reader. It only ever
//! *consumes* those entries once a repository has recorded them as text. So there is no ELF file
//! to scan, and nothing for `alpm-soname` to do here.
//!
//! Three things this module does **not** do live in [`crate::solve`] instead. They are
//! conflict/replacement handling, the already-installed-provider short-circuit real libalpm's
//! `resolvedep` applies before prompting, and the provider question itself. Those are
//! `solve::solve_with_removals`/`solve::sysupgrade`, `solve::universe`'s installed-providers
//! pass, and `solve::ambiguities`, reached through `piko plan`/`piko install`/`piko update`.
//! This module remains the single-query API neither concept belongs in.
//!
//! Other libalpm call sites gate on a different `Usage` mask entirely.
//! `alpm_sync_get_new_version` (`-Qu`, [`crate::local::LocalDatabase::check_updates`] here) applies no
//! gate at all, and sync.c's `-Su` target collection gates on `Upgrade` alone. So this module
//! intentionally does not become a shared primitive for those. Each caller's gate is a distinct
//! policy, not a variation to parameterize away.

use alpm_types::{PackageRelation, RelationOrSoname};

use crate::{
    config::DbUsage,
    depcmp,
    repo::{RepoDatabase, RepoName, RepoPackage},
};

/// The first installed package that satisfies `dep`, if any — `alpm_find_satisfier` (`deps.c`)
/// over the local database.
///
/// The repository-side functions below answer "what could I install". This answers "what is
/// already here", a different question with different callers. libalpm's hook engine asks it
/// for every `Depends` line of every triggered hook (`hook.c:507`), and `pacman -Qi` asks it for
/// every optional dependency it marks ` [installed]` (`package.c:163`).
///
/// # A package with an unreadable `desc` is an error, not a package that provides nothing
///
/// Name and version come from the directory name and are always available, so the *literal*
/// half of `_alpm_depcmp` can always be evaluated. `%PROVIDES%` cannot, since it needs `desc`.
/// The failure is returned rather than treated as an entry with no `%PROVIDES%`. That treatment
/// would silently answer "not satisfied" for a dependency that is in fact met. This is the
/// crate's lazy-loading rule (see [`Lazy`](crate::Lazy)), applied to a question with a sharp cost.
/// Getting it wrong means skipping a hook the system needed.
///
/// The read is the **eager** tier, [`crate::local::LocalPackage::eager`], never the full typed parse.
/// `%PROVIDES%` is the only field this needs. The eager tier is the tier that holds it.
///
/// The typed parse converts `%LICENSE%`, `%PACKAGER%`, `%VALIDATION%` and the checksum fields
/// as well. So it fails on an entry whose relation sections are readable. One malformed field
/// in one unrelated entry would then answer "not satisfied" for every hook `Depends`. A
/// `PreTransaction` hook with `AbortOnFail` refuses the transaction on that answer.
///
/// # Errors
///
/// [`crate::SharedError`] if an entry's relation sections cannot be read, and no earlier package
/// satisfied `dep` literally.
pub fn installed_satisfier<'a>(
    local: &'a crate::local::LocalDatabase,
    dep: &PackageRelation,
) -> std::result::Result<Option<&'a crate::local::LocalPackage>, crate::SharedError> {
    for package in local.iter() {
        if depcmp::literal_satisfies(package.name(), package.version(), dep) {
            return Ok(Some(package));
        }
        if depcmp::satisfies(package.name(), package.version(), package.eager()?.provides(), dep) {
            return Ok(Some(package));
        }
    }
    Ok(None)
}

/// One configured repository, paired with its opened database.
#[derive(Clone, Copy, Debug)]
pub struct SyncRepo<'a> {
    usage: DbUsage,
    database: &'a RepoDatabase,
}

impl<'a> SyncRepo<'a> {
    /// Pairs an opened database with the `Usage` its `pacman.conf` section configured.
    #[must_use]
    pub const fn new(usage: DbUsage, database: &'a RepoDatabase) -> Self {
        Self { usage, database }
    }
}

/// A package resolved by [`SyncRepos::find_literal_satisfier`]/[`SyncRepos::find_satisfiers`],
/// and which repository it came from.
#[derive(Clone, Copy, Debug)]
pub struct Resolved<'a> {
    repo: &'a RepoName,
    package: &'a RepoPackage,
}

impl<'a> Resolved<'a> {
    /// The repository that provided the match.
    #[must_use]
    pub const fn repo(&self) -> &'a RepoName {
        self.repo
    }

    /// The matched package.
    #[must_use]
    pub const fn package(&self) -> &'a RepoPackage {
        self.package
    }
}

/// `pacman.conf`'s `IgnorePkg`/`IgnoreGroup` lists, each entry a shell-glob pattern matched the
/// same way `alpm_pkg_should_ignore` does (`_alpm_fnmatch`, `package.c`). A package is ignored if
/// its own name matches any `IgnorePkg` pattern. It is also ignored if any of its `%GROUPS%`
/// matches any `IgnoreGroup` pattern.
///
/// The default ([`IgnoreList::NONE`], two empty lists) ignores nothing. That is the same as an
/// absent `IgnorePkg`/`IgnoreGroup` directive.
///
/// Both lists are compiled once, by [`Self::new`]. The test runs once for each repository
/// package while a [`crate::solve::Universe`] is built.
#[derive(Clone, Debug, Default)]
pub struct IgnoreList {
    packages: PatternList,
    groups: PatternList,
}

impl IgnoreList {
    /// The lists that ignore nothing.
    pub const NONE: &'static Self =
        &Self { packages: PatternList::EMPTY, groups: PatternList::EMPTY };

    /// Compiles `pacman.conf`'s `IgnorePkg` and `IgnoreGroup` values (see
    /// [`crate::config::Options::ignore_pkg`]/[`crate::config::Options::ignore_group`]).
    #[must_use]
    pub fn new(packages: &[String], groups: &[String]) -> Self {
        Self {
            packages: PatternList::new(packages.to_vec()),
            groups: PatternList::new(groups.to_vec()),
        }
    }

    /// Why a package with this name and these `%GROUPS%` is ignored, or `None` if it is not.
    ///
    /// The whole of `alpm_pkg_should_ignore` lives here, and every other question about
    /// ignoring is asked through it. It takes a name and a group list rather than a package. An
    /// *installed* package is then judged by the same rule. `check_literal` (`sync.c:93`)
    /// tests both the repository candidate and the installed one, and the two can carry
    /// different `%GROUPS%`.
    ///
    /// `IgnorePkg` is tested before `IgnoreGroup`, matching libalpm's own order, so a package
    /// covered by both reports the name match.
    #[must_use]
    pub fn reason(&self, name: &str, groups: &[alpm_types::Group]) -> Option<IgnoreReason> {
        if let Some(pattern) = self.packages.matching_pattern(name) {
            return Some(IgnoreReason::Package { pattern: pattern.to_owned() });
        }
        groups.iter().find_map(|group| {
            self.groups.matching_pattern(group).map(|pattern| IgnoreReason::Group {
                group: group.clone(),
                pattern: pattern.to_owned(),
            })
        })
    }

    /// Whether `IgnoreGroup` names any pattern, so that a group test can match at all.
    pub(crate) fn has_groups(&self) -> bool {
        !self.groups.is_empty()
    }

    /// [`Self::reason`] for a repository package.
    #[must_use]
    pub fn reason_for(&self, package: &RepoPackage) -> Option<IgnoreReason> {
        self.reason(package.name().as_ref(), package.groups())
    }

    /// Whether `package` is covered by either list.
    ///
    /// Crate-visible because [`crate::solve::Universe`] applies the same filter when it interns
    /// repository candidates. Two copies of `alpm_pkg_should_ignore` would be two chances to
    /// disagree.
    pub(crate) fn ignores(&self, package: &RepoPackage) -> bool {
        self.reason_for(package).is_some()
    }
}

/// Which of `pacman.conf`'s two lists covered a package, and the pattern that did it.
///
/// libalpm has no equivalent. `alpm_pkg_should_ignore` returns an `int`, and each of its five
/// call sites supplies the context from what it already knows. piko's callers are further from
/// the test. [`crate::solve::Universe`] applies it while interning candidates, and the message is
/// printed much later. So the reason travels with the package instead of being reconstructed.
/// Naming the pattern matters when the entry is a glob. `IgnorePkg = linux*` covering
/// `linux-firmware` is otherwise a surprise with no visible cause.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum IgnoreReason {
    /// The package's own name matched an `IgnorePkg` pattern.
    Package {
        /// The `IgnorePkg` entry that matched.
        pattern: String,
    },
    /// One of the package's `%GROUPS%` matched an `IgnoreGroup` pattern.
    Group {
        /// The group the package belongs to.
        group: String,
        /// The `IgnoreGroup` entry that matched it.
        pattern: String,
    },
}

impl IgnoreReason {
    /// The `pacman.conf` directive this reason came from, for a message that tells the user
    /// which list to edit.
    #[must_use]
    pub const fn directive(&self) -> &'static str {
        match self {
            Self::Package { .. } => "IgnorePkg",
            Self::Group { .. } => "IgnoreGroup",
        }
    }
}

impl std::fmt::Display for IgnoreReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Package { pattern } => write!(f, "IgnorePkg = {pattern}"),
            Self::Group { group, pattern } => {
                write!(f, "IgnoreGroup = {pattern}, via group {group}")
            }
        }
    }
}

/// A list of shell-glob patterns, compiled once, and scanned as libalpm's
/// `_alpm_fnmatch_patterns` scans it (`util.c:1528`).
///
/// `IgnorePkg`, `IgnoreGroup`, `--overwrite`, `NoExtract`, `NoUpgrade` and a hook's `Target`
/// all use this one type. libalpm uses the one function for all of them. A second copy would be
/// a second chance for these rules to drift.
///
/// # The list is scanned backwards, and a `!` inverts
///
/// Neither is decoration, and the obvious `patterns.iter().any(..)` gets both wrong:
///
/// - A pattern beginning with `!` **de-selects** what it matches. A leading literal `!` or `\`
///   is escaped by a `\`, which is stripped.
/// - The scan runs from the **last** pattern to the first. It stops at the first one that
///   matches, so a later entry overrides an earlier one. `pacman.conf(5)` states it directly:
///   "Subsequent matches will override previous ones."
///
/// The two only matter together. With no `!` anywhere, forward-`any` and this agree. So a list
/// that carries no inversion hides the difference entirely, which covers most
/// `IgnorePkg`/`IgnoreGroup` lists. Hook triggers make it visible. The "this directory but
/// nothing inside it" idiom is two patterns, the second inverted. It is what
/// `/usr/share/libalpm/hooks/gtk-update-icon-cache.hook` and `60-depmod.hook` are both built out
/// of on a real Arch system.
///
/// Only the scan is here. Whether one pattern covers one string is [`crate::glob::Glob`], which
/// every pattern rule in the crate shares: glibc's `fnmatch` grammar.
///
/// # Compiled once
///
/// A hook's `Target` list is tested against every path a transaction adds or removes, and
/// `NoExtract` against every member extraction reads. Compiling a pattern costs about 15 times
/// a match. On this machine, matching the installed hooks against an upgrade of every installed
/// package took 18 s when each test compiled its patterns again.
#[derive(Clone, Debug, Default)]
pub struct PatternList {
    /// The patterns as given, sigils included.
    given: Vec<String>,
    /// Each pattern with its sigil stripped and compiled, and whether it inverts.
    compiled: Vec<(bool, crate::glob::Glob)>,
}

/// Two lists are equal when they were given the same patterns: the compiled form follows.
impl PartialEq for PatternList {
    fn eq(&self, other: &Self) -> bool {
        self.given == other.given
    }
}

impl Eq for PatternList {}

impl PatternList {
    /// The list that selects nothing.
    pub const EMPTY: Self = Self { given: Vec::new(), compiled: Vec::new() };

    /// Compiles `patterns`, in the order given.
    #[must_use]
    pub fn new(patterns: Vec<String>) -> Self {
        let compiled = patterns
            .iter()
            .map(|pattern| {
                let inverted = pattern.starts_with('!');
                // `_alpm_fnmatch_patterns` strips one leading character for either sigil. `!`
                // because it was consumed as the inversion marker, `\` because it escapes a
                // literal one.
                let bare = if inverted || pattern.starts_with('\\') {
                    pattern.get(1..).unwrap_or_default()
                } else {
                    pattern.as_str()
                };
                (inverted, crate::glob::Glob::new(bare))
            })
            .collect();
        Self { given: patterns, compiled }
    }

    /// The patterns as given, sigils included.
    #[must_use]
    pub fn as_slice(&self) -> &[String] {
        &self.given
    }

    /// Whether the list holds no pattern, and so selects nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.given.is_empty()
    }

    /// Whether this list selects `text`.
    #[must_use]
    pub fn matches(&self, text: &str) -> bool {
        self.matching_pattern(text).is_some()
    }

    /// Whether this list selects a thing that has several `spellings`, as a path has with and
    /// without its root.
    ///
    /// One scan decides: the last pattern that covers any spelling wins. With one scan for each
    /// spelling, a `!` pattern would exclude the spelling it is written in, and an earlier `*`
    /// would still select the other.
    #[must_use]
    pub fn matches_any(&self, spellings: &[&str]) -> bool {
        self.compiled
            .iter()
            .rev()
            .find(|(_, glob)| spellings.iter().any(|text| glob.matches(text)))
            .is_some_and(|(inverted, _)| !inverted)
    }

    /// The pattern this list selected `text` with, or `None` when nothing selects it.
    ///
    /// The whole backwards-with-inversion scan lives here, and [`Self::matches`] is a
    /// `is_some()` over it. Two copies of `_alpm_fnmatch_patterns` would be two chances to
    /// disagree. The `!` rule is exactly the part that is easy to get subtly wrong.
    ///
    /// The pattern returned is always a selecting one. A scan that stops on an inverted pattern
    /// answers `None`, since that entry de-selects `text` rather than choosing it. The `!` or
    /// `\` sigil is stripped from what comes back, so the caller quotes the glob that was
    /// compiled.
    #[must_use]
    pub fn matching_pattern(&self, text: &str) -> Option<&str> {
        let (inverted, glob) = self.compiled.iter().rev().find(|(_, glob)| glob.matches(text))?;
        (!inverted).then_some(glob.as_str())
    }
}

/// An ordered set of sync repositories — `pacman.conf`'s file order, which **is** repository
/// priority.
#[derive(Clone, Debug, Default)]
pub struct SyncRepos<'a> {
    repos: Vec<SyncRepo<'a>>,
    ignores: IgnoreList,
}

impl<'a> SyncRepos<'a> {
    /// Builds a priority-ordered set from `repos`, given in `pacman.conf`'s file order.
    ///
    /// Ignores nothing until [`Self::with_ignores`] is applied.
    #[must_use]
    pub fn new(repos: impl IntoIterator<Item = SyncRepo<'a>>) -> Self {
        Self { repos: repos.into_iter().collect(), ignores: IgnoreList::default() }
    }

    /// Applies `pacman.conf`'s `IgnorePkg`/`IgnoreGroup` to every subsequent
    /// [`Self::find_literal_satisfier`] call.
    #[must_use]
    pub fn with_ignores(mut self, ignores: IgnoreList) -> Self {
        self.ignores = ignores;
        self
    }

    /// Finds `dep`'s highest-priority literal match. That is the first repository, in file
    /// order, whose `Usage` includes `Install` or `Upgrade` and that carries a matching package.
    /// A matching package is named exactly `dep.name`, satisfies `dep.version_requirement` (if
    /// any), and is not ignored per [`Self::with_ignores`].
    ///
    /// See the module doc for the libalpm step this mirrors and what it excludes.
    #[must_use]
    pub fn find_literal_satisfier(&self, dep: &PackageRelation) -> Option<Resolved<'a>> {
        self.repos
            .iter()
            .filter(|repo| {
                repo.usage.contains(DbUsage::INSTALL) || repo.usage.contains(DbUsage::UPGRADE)
            })
            .find_map(|repo| {
                let package = repo.database.get(&dep.name)?;
                // The name matched by construction, so only the version half is left. See
                // `depcmp` for the `_alpm_depcmp_literal` rule both callers share.
                let satisfies = depcmp::version_satisfies(package.version(), dep);
                if !satisfies || self.ignores.ignores(package) {
                    return None;
                }
                Some(Resolved { repo: repo.database.name(), package })
            })
    }

    /// Finds every package satisfying `dep`. [`Self::find_literal_satisfier`] runs first. If that
    /// finds nothing usable, this collects every package across every repository whose
    /// `%PROVIDES%` satisfies `dep`. That is real libalpm's `ALPM_QUESTION_SELECT_PROVIDER` list,
    /// with nothing asked about it here.
    ///
    /// A planner narrows that list from an answer instead ([`crate::solve::ambiguities`]). See the
    /// module doc for the exact two-step control flow this mirrors. Empty when nothing satisfies
    /// `dep` anywhere.
    #[must_use]
    pub fn find_satisfiers(&self, dep: &RelationOrSoname) -> Vec<Resolved<'a>> {
        if let RelationOrSoname::Relation(relation) = dep
            && let Some(literal) = self.find_literal_satisfier(relation)
        {
            return vec![literal];
        }
        self.find_providers(dep)
    }

    /// The `%PROVIDES%`-based step: every `Usage`-gated, non-ignored, non-literally-named
    /// package across every configured repository whose `%PROVIDES%` satisfies `dep`, in
    /// repository-then-scan order. See [`Self::find_satisfiers`]/the module doc for why a
    /// literally-named package is excluded here regardless of its own version.
    fn find_providers(&self, dep: &RelationOrSoname) -> Vec<Resolved<'a>> {
        self.repos
            .iter()
            .filter(|repo| {
                repo.usage.contains(DbUsage::INSTALL) || repo.usage.contains(DbUsage::UPGRADE)
            })
            .flat_map(|repo| {
                repo.database.iter().filter_map(move |package| {
                    if is_literally_named(dep, package) || self.ignores.ignores(package) {
                        return None;
                    }
                    package
                        .provides()
                        .iter()
                        .any(|provided| depcmp::provides_satisfies(provided, dep))
                        .then(|| Resolved { repo: repo.database.name(), package })
                })
            })
            .collect()
    }

    /// Every package that would have satisfied `dep` had [`Self::with_ignores`] not covered
    /// it, paired with the reason it was covered.
    ///
    /// This exists only to explain an empty [`Self::find_satisfiers`]. Nothing in resolution
    /// calls it, and it never turns an ignored package into a usable one. piko reports an ignored
    /// package and leaves it alone, where pacman asks `ALPM_QUESTION_INSTALL_IGNOREPKG` and may
    /// install it anyway.
    ///
    /// Unlike [`Self::find_literal_satisfier`], this does not stop at the highest-priority
    /// repository. A caller explaining "nothing came back" wants every copy that was passed
    /// over, not the one that would have won. The version constraint still applies. A repository
    /// copy that is both ignored *and* too old did not fail because it was ignored. Reporting it
    /// would name the wrong cause.
    #[must_use]
    pub fn ignored_satisfiers(&self, dep: &RelationOrSoname) -> Vec<(Resolved<'a>, IgnoreReason)> {
        self.repos
            .iter()
            .filter(|repo| {
                repo.usage.contains(DbUsage::INSTALL) || repo.usage.contains(DbUsage::UPGRADE)
            })
            .flat_map(|repo| {
                repo.database.iter().filter_map(move |package| {
                    if !satisfies(package, dep) {
                        return None;
                    }
                    let reason = self.ignores.reason_for(package)?;
                    Some((Resolved { repo: repo.database.name(), package }, reason))
                })
            })
            .collect()
    }
}

/// Whether `package` satisfies `dep` at all, by its own name and version or by `%PROVIDES%`.
///
/// `_alpm_depcmp`'s two halves in one call, without any of `resolvedep`'s policy. No `Usage`
/// gate, no `IgnoreList`, no repository priority, and no exclusion of a literally-named package
/// from the `%PROVIDES%` step. It answers "could this package have been the answer". That is the
/// question both [`SyncRepos::ignored_satisfiers`] and
/// [`crate::solve::Universe::ignored_satisfiers`] ask about a package that was already filtered
/// out. Two copies of it would be two chances to name the wrong cause.
pub(crate) fn satisfies(package: &RepoPackage, dep: &RelationOrSoname) -> bool {
    match dep {
        RelationOrSoname::Relation(relation) if relation.name == *package.name() => {
            depcmp::version_satisfies(package.version(), relation)
        }
        _ => package.provides().iter().any(|provided| depcmp::provides_satisfies(provided, dep)),
    }
}

/// Whether `package`'s own name is `dep`'s name. This is the case `resolvedep`'s `%PROVIDES%`
/// step explicitly excludes (`pkg->name_hash != dep->name_hash` in `deps.c`), since
/// self-satisfaction is entirely the literal step's job. Never true for a soname `dep`, because a
/// soname is not a package name.
fn is_literally_named(dep: &RelationOrSoname, package: &RepoPackage) -> bool {
    matches!(dep, RelationOrSoname::Relation(relation) if relation.name == *package.name())
}

#[cfg(test)]
#[expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "a failing assertion in a test should abort it loudly"
)]
mod tests {
    use super::*;
    use crate::fixture::{BuiltScenario, PackageSpec, RepoFixture, Scenario};

    /// Every repository in `scenario`, gated on `Usage = All`.
    ///
    /// [`Scenario`] deliberately carries no `Usage`. That is a `pacman.conf` policy, not a
    /// property of the packages. The tests that exercise the gate set it per repository
    /// themselves.
    fn sync_repos(scenario: &BuiltScenario) -> SyncRepos<'_> {
        SyncRepos::new(scenario.repos().iter().map(|db| SyncRepo::new(DbUsage::ALL, db)))
    }

    /// A minimal, valid v2 repository `desc`, with `name`/`version` substituted in.
    fn repo_desc_text(name: &str, version: &str) -> String {
        format!(
            "\
%FILENAME%
{name}-{version}-x86_64.pkg.tar.zst

%NAME%
{name}

%BASE%
{name}

%VERSION%
{version}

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

    fn repo_db(fixture: &RepoFixture, file_name: &str, packages: &[(&str, &str)]) -> RepoDatabase {
        let entries: Vec<(String, Vec<u8>)> = packages
            .iter()
            .map(|(name, version)| {
                (format!("{name}-{version}/desc"), repo_desc_text(name, version).into_bytes())
            })
            .collect();
        let entry_refs: Vec<(&str, &[u8])> =
            entries.iter().map(|(path, content)| (path.as_str(), content.as_slice())).collect();
        let path = fixture.write_gzip_archive(file_name, &entry_refs);
        RepoDatabase::open(path).unwrap()
    }

    /// A single-package repo whose `desc` carries `%GROUPS%`, for [`IgnoreList`]'s group half.
    fn repo_db_with_group(
        fixture: &RepoFixture,
        file_name: &str,
        name: &str,
        version: &str,
        group: &str,
    ) -> RepoDatabase {
        let mut desc = repo_desc_text(name, version);
        desc.push_str(&format!("%GROUPS%\n{group}\n\n"));
        let path = fixture
            .write_gzip_archive(file_name, &[(&format!("{name}-{version}/desc"), desc.as_bytes())]);
        RepoDatabase::open(path).unwrap()
    }

    /// A single-package repo whose `desc` carries `%PROVIDES%`, for soname resolution tests.
    fn repo_db_with_provides(
        fixture: &RepoFixture,
        file_name: &str,
        name: &str,
        version: &str,
        provides: &[&str],
    ) -> RepoDatabase {
        let mut desc = repo_desc_text(name, version);
        desc.push_str("%PROVIDES%\n");
        for entry in provides {
            desc.push_str(entry);
            desc.push('\n');
        }
        desc.push('\n');
        let path = fixture
            .write_gzip_archive(file_name, &[(&format!("{name}-{version}/desc"), desc.as_bytes())]);
        RepoDatabase::open(path).unwrap()
    }

    fn dep(s: &str) -> PackageRelation {
        s.parse().unwrap()
    }

    fn relation(s: &str) -> RelationOrSoname {
        s.parse().unwrap()
    }

    #[test]
    fn finds_a_package_in_the_only_configured_repo() {
        let scenario = Scenario::new().repo("core", [PackageSpec::new("foo", "1.0.0-1")]).build();
        let repos = sync_repos(&scenario);

        let resolved = repos.find_literal_satisfier(&dep("foo")).unwrap();

        assert_eq!(resolved.repo().as_str(), "core");
        assert_eq!(resolved.package().version().to_string(), "1.0.0-1");
    }

    #[test]
    fn the_earlier_listed_repo_wins_when_both_carry_the_name() {
        let scenario = Scenario::new()
            .repo("core", [PackageSpec::new("foo", "1.0.0-1")])
            .repo("extra", [PackageSpec::new("foo", "2.0.0-1")])
            .build();
        let repos = sync_repos(&scenario);

        let resolved = repos.find_literal_satisfier(&dep("foo")).unwrap();

        assert_eq!(
            resolved.repo().as_str(),
            "core",
            "the earlier-listed repo must win even though the later one has a newer version"
        );
    }

    #[test]
    fn a_repo_without_install_or_upgrade_usage_is_skipped() {
        let fixture = RepoFixture::new();
        let core = repo_db(&fixture, "core.db", &[("foo", "1.0.0-1")]);
        let extra = repo_db(&fixture, "extra.db", &[("foo", "2.0.0-1")]);
        let repos = SyncRepos::new([
            SyncRepo::new(DbUsage::SYNC, &core), // no Install/Upgrade: not a valid target source
            SyncRepo::new(DbUsage::ALL, &extra),
        ]);

        let resolved = repos.find_literal_satisfier(&dep("foo")).unwrap();

        assert_eq!(
            resolved.repo().as_str(),
            "extra",
            "core must be skipped: its Usage lacks Install/Upgrade"
        );
    }

    #[test]
    fn a_repo_with_search_only_usage_still_never_matches() {
        let fixture = RepoFixture::new();
        let core = repo_db(&fixture, "core.db", &[("foo", "1.0.0-1")]);
        let repos = SyncRepos::new([SyncRepo::new(DbUsage::SEARCH, &core)]);

        assert!(repos.find_literal_satisfier(&dep("foo")).is_none());
    }

    #[test]
    fn returns_none_when_no_repo_has_the_name() {
        let fixture = RepoFixture::new();
        let core = repo_db(&fixture, "core.db", &[("bar", "1.0.0-1")]);
        let repos = SyncRepos::new([SyncRepo::new(DbUsage::ALL, &core)]);

        assert!(repos.find_literal_satisfier(&dep("foo")).is_none());
    }

    #[test]
    fn an_empty_repo_set_matches_nothing() {
        let repos = SyncRepos::new([]);
        assert!(repos.find_literal_satisfier(&dep("foo")).is_none());
    }

    #[test]
    fn a_package_matching_ignore_pkg_is_skipped_in_every_repo_that_carries_it() {
        // Unlike Usage, IgnorePkg matches by name alone. It is global, not per repository. So a
        // name ignored once is ignored everywhere it appears, not just in the earliest listing.
        let fixture = RepoFixture::new();
        let core = repo_db(&fixture, "core.db", &[("foo", "1.0.0-1")]);
        let extra = repo_db(&fixture, "extra.db", &[("foo", "2.0.0-1")]);
        let ignore_pkg = vec!["foo".to_owned()];
        let repos = SyncRepos::new([
            SyncRepo::new(DbUsage::ALL, &core),
            SyncRepo::new(DbUsage::ALL, &extra),
        ])
        .with_ignores(IgnoreList::new(&ignore_pkg, &[]));

        assert!(repos.find_literal_satisfier(&dep("foo")).is_none());
    }

    #[test]
    fn ignore_pkg_does_not_affect_an_unrelated_name() {
        let fixture = RepoFixture::new();
        let core = repo_db(&fixture, "core.db", &[("foo", "1.0.0-1"), ("bar", "1.0.0-1")]);
        let ignore_pkg = vec!["foo".to_owned()];
        let repos = SyncRepos::new([SyncRepo::new(DbUsage::ALL, &core)])
            .with_ignores(IgnoreList::new(&ignore_pkg, &[]));

        assert!(repos.find_literal_satisfier(&dep("foo")).is_none());
        assert!(repos.find_literal_satisfier(&dep("bar")).is_some());
    }

    #[test]
    fn ignore_pkg_is_matched_as_a_glob_pattern() {
        let fixture = RepoFixture::new();
        let core = repo_db(&fixture, "core.db", &[("foo-utils", "1.0.0-1")]);
        let ignore_pkg = vec!["foo-*".to_owned()];
        let repos = SyncRepos::new([SyncRepo::new(DbUsage::ALL, &core)])
            .with_ignores(IgnoreList::new(&ignore_pkg, &[]));

        assert!(repos.find_literal_satisfier(&dep("foo-utils")).is_none());
    }

    /// The pattern list, exercised directly rather than through `IgnorePkg`.
    mod fnmatch_patterns {
        use super::super::PatternList;

        fn patterns(list: &[&str]) -> Vec<String> {
            list.iter().map(|entry| (*entry).to_owned()).collect()
        }

        /// Whether `list` selects `text`.
        fn selects(list: &[String], text: &str) -> bool {
            PatternList::new(list.to_vec()).matches(text)
        }

        fn matching_pattern<'a>(list: &'a PatternList, text: &str) -> Option<&'a str> {
            list.matching_pattern(text)
        }

        #[test]
        fn a_plain_list_selects_what_it_matches() {
            let list = patterns(&["usr/share/icons/*", "etc/foo.conf"]);
            assert!(selects(&list, "usr/share/icons/hicolor"));
            assert!(selects(&list, "etc/foo.conf"));
            assert!(!selects(&list, "usr/bin/foo"));
        }

        /// The idiom two real hooks on an Arch system are built out of: select a directory,
        /// then de-select everything below it. The whole point is that the second pattern
        /// wins over the first, so a forward `any()` gets it exactly backwards.
        #[test]
        fn an_inverted_pattern_deselects_what_an_earlier_one_selected() {
            let list = patterns(&["usr/share/icons/*", "!usr/share/icons/*/?*"]);

            assert!(selects(&list, "usr/share/icons/hicolor"), "the directory itself");
            assert!(
                !selects(&list, "usr/share/icons/hicolor/48x48/apps/foo.png"),
                "a file below it was selected; the ! was ignored or the scan ran forwards"
            );
        }

        /// The scan stops at the first pattern that matches, counting from the end, so order
        /// decides the answer. Reversing the same two patterns reverses the verdict.
        #[test]
        fn the_last_matching_pattern_decides() {
            let deny_then_allow = patterns(&["!usr/lib/*", "usr/lib/*"]);
            let allow_then_deny = patterns(&["usr/lib/*", "!usr/lib/*"]);

            assert!(selects(&deny_then_allow, "usr/lib/libc.so"));
            assert!(!selects(&allow_then_deny, "usr/lib/libc.so"));
        }

        /// A leading literal `!` or `\` is escaped with a backslash, which is stripped before
        /// matching. Otherwise a path really called `!odd` could not be named at all.
        #[test]
        fn a_backslash_escapes_a_literal_leading_sigil() {
            assert!(selects(&patterns(&[r"\!odd"]), "!odd"));
            assert!(!selects(&patterns(&[r"\!odd"]), r"\!odd"));
        }

        /// An empty list selects nothing, which is what an absent directive means.
        #[test]
        fn an_empty_list_selects_nothing() {
            assert!(!selects(&[], "anything"));
        }

        /// A `[` with no closing `]` is an ordinary character, as `fnmatch` reads it. It
        /// neither matches everything nor refuses the list.
        #[test]
        fn an_unclosed_bracket_is_an_ordinary_character() {
            let list = patterns(&["foo[bar"]);
            assert!(selects(&list, "foo[bar"));
            assert!(!selects(&list, "foob"));
            assert_eq!(matching_pattern(&PatternList::new(list), "foo[bar"), Some("foo[bar"));
        }

        /// The pattern that comes back is the one that decided, not merely one that matches.
        /// With the backwards scan the *last* entry wins, so an earlier one matching too must
        /// not be the one reported.
        #[test]
        fn the_pattern_reported_is_the_one_the_backwards_scan_stopped_on() {
            let list = PatternList::new(patterns(&["linux*", "lin*"]));
            assert_eq!(matching_pattern(&list, "linux-firmware"), Some("lin*"));
        }

        /// An inverted entry de-selects, so there is no selecting pattern to name.
        #[test]
        fn an_inverted_match_names_no_pattern() {
            let list = PatternList::new(patterns(&["linux*", "!linux-firmware"]));
            assert_eq!(matching_pattern(&list, "linux-firmware"), None);
            assert_eq!(matching_pattern(&list, "linux"), Some("linux*"));
        }

        /// The sigil is stripped from what is reported, so the caller quotes the glob that was
        /// actually compiled.
        #[test]
        fn the_escaping_backslash_is_not_reported() {
            let list = PatternList::new(patterns(&[r"\!odd"]));
            assert_eq!(matching_pattern(&list, "!odd"), Some("!odd"));
        }
    }

    /// `IgnorePkg` is tested before `IgnoreGroup`, so a package covered by both reports the
    /// name. That is the reason that names one package rather than a whole group.
    #[test]
    fn a_reason_names_the_list_and_the_pattern_that_matched() {
        let packages = vec!["linux*".to_owned()];
        let groups = vec!["base-devel".to_owned()];
        let ignores = IgnoreList::new(&packages, &groups);

        assert_eq!(
            ignores.reason("linux-firmware", &[]),
            Some(IgnoreReason::Package { pattern: "linux*".to_owned() })
        );
        assert_eq!(
            ignores.reason("gcc", &["base-devel".to_owned()]),
            Some(IgnoreReason::Group {
                group: "base-devel".to_owned(),
                pattern: "base-devel".to_owned(),
            })
        );
        assert_eq!(
            ignores.reason("linux-headers", &["base-devel".to_owned()]),
            Some(IgnoreReason::Package { pattern: "linux*".to_owned() }),
            "IgnorePkg is tested first, as in alpm_pkg_should_ignore"
        );
        assert_eq!(ignores.reason("bash", &["core".to_owned()]), None);
    }

    /// An ignored match and an absent one must be tellable apart. `find_satisfiers` answers the
    /// same empty result for both, so the reason has to come from somewhere else.
    #[test]
    fn an_ignored_match_is_reported_rather_than_only_dropped() {
        let scenario = Scenario::new().repo("core", [PackageSpec::new("gedit", "46.2-1")]).build();
        let ignore_pkg = vec!["gedit".to_owned()];
        let repos = sync_repos(&scenario).with_ignores(IgnoreList::new(&ignore_pkg, &[]));

        assert!(repos.find_satisfiers(&relation("gedit")).is_empty());
        let ignored = repos.ignored_satisfiers(&relation("gedit"));
        assert_eq!(ignored.len(), 1);
        assert_eq!(ignored[0].0.package().name().as_ref(), "gedit");
        assert_eq!(ignored[0].1, IgnoreReason::Package { pattern: "gedit".to_owned() });
    }

    /// A copy that is both ignored *and* too old did not fail because it was ignored. Naming
    /// it would send the user to `pacman.conf` over a version constraint.
    #[test]
    fn a_version_mismatch_is_not_reported_as_an_ignored_match() {
        let scenario = Scenario::new().repo("core", [PackageSpec::new("gedit", "46.2-1")]).build();
        let ignore_pkg = vec!["gedit".to_owned()];
        let repos = sync_repos(&scenario).with_ignores(IgnoreList::new(&ignore_pkg, &[]));

        assert!(repos.ignored_satisfiers(&relation("gedit>=47")).is_empty());
    }

    #[test]
    fn a_package_in_an_ignored_group_is_skipped() {
        let scenario = Scenario::new()
            .repo("core", [PackageSpec::new("foo", "1.0.0-1").groups(["base-devel"])])
            .build();
        let ignore_group = vec!["base-devel".to_owned()];
        let repos = sync_repos(&scenario).with_ignores(IgnoreList::new(&[], &ignore_group));

        assert!(repos.find_literal_satisfier(&dep("foo")).is_none());
    }

    #[test]
    fn a_package_in_an_unrelated_group_is_not_ignored() {
        let fixture = RepoFixture::new();
        let core = repo_db_with_group(&fixture, "core.db", "foo", "1.0.0-1", "base-devel");
        let ignore_group = vec!["some-other-group".to_owned()];
        let repos = SyncRepos::new([SyncRepo::new(DbUsage::ALL, &core)])
            .with_ignores(IgnoreList::new(&[], &ignore_group));

        assert!(repos.find_literal_satisfier(&dep("foo")).is_some());
    }

    #[test]
    fn a_malformed_ignore_pattern_falls_back_to_an_exact_match() {
        let fixture = RepoFixture::new();
        let core = repo_db(&fixture, "core.db", &[("foo", "1.0.0-1")]);
        let ignore_pkg = vec!["[unbalanced".to_owned()];
        let repos = SyncRepos::new([SyncRepo::new(DbUsage::ALL, &core)])
            .with_ignores(IgnoreList::new(&ignore_pkg, &[]));

        assert!(
            repos.find_literal_satisfier(&dep("foo")).is_some(),
            "an invalid glob must not accidentally ignore an unrelated exact name"
        );
    }

    #[test]
    fn an_exact_version_constraint_matches_the_same_version() {
        let fixture = RepoFixture::new();
        let core = repo_db(&fixture, "core.db", &[("foo", "1.0.0-1")]);
        let repos = SyncRepos::new([SyncRepo::new(DbUsage::ALL, &core)]);

        assert!(repos.find_literal_satisfier(&dep("foo=1.0.0-1")).is_some());
    }

    #[test]
    fn an_exact_version_constraint_rejects_a_different_pkgrel() {
        let fixture = RepoFixture::new();
        let core = repo_db(&fixture, "core.db", &[("foo", "1.0.0-1")]);
        let repos = SyncRepos::new([SyncRepo::new(DbUsage::ALL, &core)]);

        assert!(repos.find_literal_satisfier(&dep("foo=1.0.0-2")).is_none());
    }

    #[test]
    fn an_exact_constraint_with_no_pkgrel_matches_any_pkgrel() {
        let fixture = RepoFixture::new();
        let core = repo_db(&fixture, "core.db", &[("foo", "1.0.0-3")]);
        let repos = SyncRepos::new([SyncRepo::new(DbUsage::ALL, &core)]);

        assert!(
            repos.find_literal_satisfier(&dep("foo=1.0.0")).is_some(),
            "a constraint with no pkgrel must be satisfied regardless of the package's pkgrel, \
             mirroring dep_vercmp/parseEVR"
        );
    }

    #[test]
    fn a_greater_or_equal_constraint_is_satisfied_by_a_newer_version() {
        let fixture = RepoFixture::new();
        let core = repo_db(&fixture, "core.db", &[("foo", "2.0.0-1")]);
        let repos = SyncRepos::new([SyncRepo::new(DbUsage::ALL, &core)]);

        assert!(repos.find_literal_satisfier(&dep("foo>=1.0.0-1")).is_some());
    }

    #[test]
    fn a_less_than_constraint_rejects_a_newer_version() {
        let fixture = RepoFixture::new();
        let core = repo_db(&fixture, "core.db", &[("foo", "2.0.0-1")]);
        let repos = SyncRepos::new([SyncRepo::new(DbUsage::ALL, &core)]);

        assert!(repos.find_literal_satisfier(&dep("foo<1.0.0-1")).is_none());
    }

    #[test]
    fn a_greater_than_constraint_rejects_the_same_version() {
        let fixture = RepoFixture::new();
        let core = repo_db(&fixture, "core.db", &[("foo", "1.0.0-1")]);
        let repos = SyncRepos::new([SyncRepo::new(DbUsage::ALL, &core)]);

        assert!(repos.find_literal_satisfier(&dep("foo>1.0.0-1")).is_none());
    }

    #[test]
    fn a_less_than_or_equal_constraint_is_satisfied_by_the_same_version() {
        let fixture = RepoFixture::new();
        let core = repo_db(&fixture, "core.db", &[("foo", "1.0.0-1")]);
        let repos = SyncRepos::new([SyncRepo::new(DbUsage::ALL, &core)]);

        assert!(repos.find_literal_satisfier(&dep("foo<=1.0.0-1")).is_some());
    }

    #[test]
    fn a_less_than_or_equal_constraint_rejects_a_newer_version() {
        let fixture = RepoFixture::new();
        let core = repo_db(&fixture, "core.db", &[("foo", "2.0.0-1")]);
        let repos = SyncRepos::new([SyncRepo::new(DbUsage::ALL, &core)]);

        assert!(repos.find_literal_satisfier(&dep("foo<=1.0.0-1")).is_none());
    }

    #[test]
    fn an_epoch_outranks_a_numerically_lower_pkgver() {
        let fixture = RepoFixture::new();
        let core = repo_db(&fixture, "core.db", &[("foo", "1:0.5.0-1")]);
        let repos = SyncRepos::new([SyncRepo::new(DbUsage::ALL, &core)]);

        assert!(
            repos.find_literal_satisfier(&dep("foo>=1.0.0-1")).is_some(),
            "epoch 1 must outrank epoch 0's 1.0.0, matching alpm_pkg_vercmp/parseEVR"
        );
    }

    #[test]
    fn a_required_epoch_rejects_a_package_with_no_epoch() {
        let fixture = RepoFixture::new();
        let core = repo_db(&fixture, "core.db", &[("foo", "2.0.0-1")]);
        let repos = SyncRepos::new([SyncRepo::new(DbUsage::ALL, &core)]);

        assert!(
            repos.find_literal_satisfier(&dep("foo>=1:1.0.0-1")).is_none(),
            "a missing epoch defaults to 0, matching parseEVR, so epoch 0's 2.0.0 cannot satisfy \
             an epoch->=1 constraint despite a numerically higher pkgver"
        );
    }

    #[test]
    fn a_version_mismatch_falls_through_to_a_lower_priority_repo_that_satisfies_it() {
        let fixture = RepoFixture::new();
        let core = repo_db(&fixture, "core.db", &[("foo", "1.0.0-1")]);
        let extra = repo_db(&fixture, "extra.db", &[("foo", "2.0.0-1")]);
        let repos = SyncRepos::new([
            SyncRepo::new(DbUsage::ALL, &core),
            SyncRepo::new(DbUsage::ALL, &extra),
        ]);

        let resolved = repos.find_literal_satisfier(&dep("foo>=2.0.0-1")).unwrap();

        assert_eq!(
            resolved.repo().as_str(),
            "extra",
            "core's version does not satisfy the constraint"
        );
    }

    #[test]
    fn a_version_mismatch_in_every_repo_resolves_to_nothing() {
        let fixture = RepoFixture::new();
        let core = repo_db(&fixture, "core.db", &[("foo", "1.0.0-1")]);
        let repos = SyncRepos::new([SyncRepo::new(DbUsage::ALL, &core)]);

        assert!(repos.find_literal_satisfier(&dep("foo>=2.0.0-1")).is_none());
    }

    #[test]
    fn find_satisfiers_returns_the_single_literal_match_without_a_provides_scan() {
        let fixture = RepoFixture::new();
        let core = repo_db(&fixture, "core.db", &[("foo", "1.0.0-1")]);
        let repos = SyncRepos::new([SyncRepo::new(DbUsage::ALL, &core)]);

        let matches = repos.find_satisfiers(&relation("foo>=1.0.0-1"));

        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].repo().as_str(), "core");
        assert_eq!(matches[0].package().name().as_ref(), "foo");
    }

    #[test]
    fn a_literal_match_wins_even_when_another_package_explicitly_provides_the_same_thing() {
        let fixture = RepoFixture::new();
        let core = repo_db_with_provides(&fixture, "core.db", "foo", "1.0.0-1", &["foo=1.0.0-1"]);
        let extra =
            repo_db_with_provides(&fixture, "extra.db", "decoy", "1.0.0-1", &["foo=1.0.0-1"]);
        let repos = SyncRepos::new([
            SyncRepo::new(DbUsage::ALL, &core),
            SyncRepo::new(DbUsage::ALL, &extra),
        ]);

        let matches = repos.find_satisfiers(&relation("foo"));

        assert_eq!(
            matches.len(),
            1,
            "step 1 (literal) returning a match must short-circuit step 2 (provides) entirely"
        );
        assert_eq!(matches[0].package().name().as_ref(), "foo");
    }

    #[test]
    fn a_named_provide_satisfies_a_bare_dependency_with_no_literal_package() {
        let fixture = RepoFixture::new();
        let core =
            repo_db_with_provides(&fixture, "core.db", "libimpl", "1.0.0-1", &["virtual-foo"]);
        let repos = SyncRepos::new([SyncRepo::new(DbUsage::ALL, &core)]);

        let matches = repos.find_satisfiers(&relation("virtual-foo"));

        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].package().name().as_ref(), "libimpl");
    }

    #[test]
    fn an_unversioned_named_provide_does_not_satisfy_a_versioned_dependency() {
        let fixture = RepoFixture::new();
        let core =
            repo_db_with_provides(&fixture, "core.db", "libimpl", "1.0.0-1", &["virtual-foo"]);
        let repos = SyncRepos::new([SyncRepo::new(DbUsage::ALL, &core)]);

        assert!(
            repos.find_satisfiers(&relation("virtual-foo>=1.0.0")).is_empty(),
            "_alpm_depcmp_provides never lets an unversioned provide satisfy a versioned dependency"
        );
    }

    #[test]
    fn an_exact_versioned_named_provide_satisfies_a_compatible_constraint() {
        let fixture = RepoFixture::new();
        let core = repo_db_with_provides(
            &fixture,
            "core.db",
            "libimpl",
            "1.0.0-1",
            &["virtual-foo=2.0.0"],
        );
        let repos = SyncRepos::new([SyncRepo::new(DbUsage::ALL, &core)]);

        let matches = repos.find_satisfiers(&relation("virtual-foo>=1.0.0"));

        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].package().name().as_ref(), "libimpl");
    }

    #[test]
    fn an_exact_versioned_named_provide_rejects_an_incompatible_constraint() {
        let fixture = RepoFixture::new();
        let core = repo_db_with_provides(
            &fixture,
            "core.db",
            "libimpl",
            "1.0.0-1",
            &["virtual-foo=1.0.0"],
        );
        let repos = SyncRepos::new([SyncRepo::new(DbUsage::ALL, &core)]);

        assert!(repos.find_satisfiers(&relation("virtual-foo>=2.0.0")).is_empty());
    }

    #[test]
    fn a_literally_named_package_is_excluded_from_its_own_provides_scan() {
        let fixture = RepoFixture::new();
        // "foo" is 1.0.0-1, which fails a `>=2.0.0` constraint. It also lists a newer
        // self-provide, explicitly and unusually. That provide would satisfy the same constraint
        // if it were considered. It must not be, matching resolvedep's
        // `pkg->name_hash != dep->name_hash` guard.
        let core = repo_db_with_provides(&fixture, "core.db", "foo", "1.0.0-1", &["foo=3.0.0"]);
        let repos = SyncRepos::new([SyncRepo::new(DbUsage::ALL, &core)]);

        assert!(repos.find_satisfiers(&relation("foo>=2.0.0")).is_empty());
    }

    #[test]
    fn multiple_named_providers_across_repos_are_all_returned_in_priority_order() {
        let scenario = Scenario::new()
            .repo("core", [PackageSpec::new("impl-a", "1.0.0-1").provides(["virtual-foo"])])
            .repo("extra", [PackageSpec::new("impl-b", "1.0.0-1").provides(["virtual-foo"])])
            .build();
        let repos = sync_repos(&scenario);

        let matches = repos.find_satisfiers(&relation("virtual-foo"));

        let names: Vec<_> =
            matches.iter().map(|resolved| resolved.package().name().as_ref()).collect();
        assert_eq!(names, ["impl-a", "impl-b"]);
    }

    #[test]
    fn a_sonamev2_dependency_is_satisfied_by_an_identical_provide() {
        let fixture = RepoFixture::new();
        let core = repo_db_with_provides(
            &fixture,
            "core.db",
            "example",
            "1.0.0-1",
            &["lib:libexample.so.1"],
        );
        let repos = SyncRepos::new([SyncRepo::new(DbUsage::ALL, &core)]);

        let matches = repos.find_satisfiers(&relation("lib:libexample.so.1"));

        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].package().name().as_ref(), "example");
    }

    #[test]
    fn a_sonamev2_dependency_rejects_a_provide_with_a_different_version() {
        let fixture = RepoFixture::new();
        let core = repo_db_with_provides(
            &fixture,
            "core.db",
            "example",
            "1.0.0-1",
            &["lib:libexample.so.1"],
        );
        let repos = SyncRepos::new([SyncRepo::new(DbUsage::ALL, &core)]);

        assert!(
            repos.find_satisfiers(&relation("lib:libexample.so.2")).is_empty(),
            "a soname match must be exact, not compatible-range like a version constraint"
        );
    }

    #[test]
    fn a_sonamev1_dependency_is_satisfied_by_an_identical_provide() {
        let fixture = RepoFixture::new();
        let core = repo_db_with_provides(
            &fixture,
            "core.db",
            "example",
            "1.0.0-1",
            &["example.so=1.0.0-64"],
        );
        let repos = SyncRepos::new([SyncRepo::new(DbUsage::ALL, &core)]);

        let matches = repos.find_satisfiers(&relation("example.so=1.0.0-64"));

        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].package().name().as_ref(), "example");
    }

    #[test]
    fn a_sonamev1_request_does_not_match_an_otherwise_equivalent_sonamev2_provide() {
        // Same shared object and version, but a different `alpm-soname` format on each side.
        // The literal `RelationOrSoname` equality this relies on treats them as distinct.
        let fixture = RepoFixture::new();
        let core = repo_db_with_provides(
            &fixture,
            "core.db",
            "example",
            "1.0.0-1",
            &["lib:libexample.so.1"],
        );
        let repos = SyncRepos::new([SyncRepo::new(DbUsage::ALL, &core)]);

        assert!(repos.find_satisfiers(&relation("libexample.so=1-64")).is_empty());
    }

    #[test]
    fn a_soname_dependency_with_no_matching_provide_resolves_to_nothing() {
        let fixture = RepoFixture::new();
        let core = repo_db_with_provides(&fixture, "core.db", "example", "1.0.0-1", &[]);
        let repos = SyncRepos::new([SyncRepo::new(DbUsage::ALL, &core)]);

        assert!(repos.find_satisfiers(&relation("lib:libexample.so.1")).is_empty());
    }

    #[test]
    fn a_repo_without_install_or_upgrade_usage_is_skipped_for_soname_resolution() {
        let fixture = RepoFixture::new();
        let core = repo_db_with_provides(
            &fixture,
            "core.db",
            "example",
            "1.0.0-1",
            &["lib:libexample.so.1"],
        );
        let repos = SyncRepos::new([SyncRepo::new(DbUsage::SEARCH, &core)]);

        assert!(repos.find_satisfiers(&relation("lib:libexample.so.1")).is_empty());
    }

    #[test]
    fn a_soname_provider_matching_ignore_pkg_is_excluded_while_the_other_remains() {
        let fixture = RepoFixture::new();
        let core = repo_db_with_provides(
            &fixture,
            "core.db",
            "example",
            "1.0.0-1",
            &["lib:libexample.so.1"],
        );
        let extra = repo_db_with_provides(
            &fixture,
            "extra.db",
            "other-example",
            "1.0.0-1",
            &["lib:libexample.so.1"],
        );
        let ignore_pkg = vec!["example".to_owned()];
        let repos = SyncRepos::new([
            SyncRepo::new(DbUsage::ALL, &core),
            SyncRepo::new(DbUsage::ALL, &extra),
        ])
        .with_ignores(IgnoreList::new(&ignore_pkg, &[]));

        let matches = repos.find_satisfiers(&relation("lib:libexample.so.1"));

        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].package().name().as_ref(), "other-example");
    }

    #[test]
    fn multiple_soname_providers_across_repos_are_all_returned_in_priority_order() {
        let fixture = RepoFixture::new();
        let core = repo_db_with_provides(
            &fixture,
            "core.db",
            "example",
            "1.0.0-1",
            &["lib:libexample.so.1"],
        );
        let extra = repo_db_with_provides(
            &fixture,
            "extra.db",
            "other-example",
            "2.0.0-1",
            &["lib:libexample.so.1"],
        );
        let repos = SyncRepos::new([
            SyncRepo::new(DbUsage::ALL, &core),
            SyncRepo::new(DbUsage::ALL, &extra),
        ]);

        let matches = repos.find_satisfiers(&relation("lib:libexample.so.1"));

        let names: Vec<_> =
            matches.iter().map(|resolved| resolved.package().name().as_ref()).collect();
        assert_eq!(names, ["example", "other-example"]);
    }

    /// `installed_satisfier` reads the eager tier, which holds `%PROVIDES%`.
    ///
    /// The entry named `aaa` carries an `%ARCH%` the typed parse refuses. Two things must
    /// still work past it. A package listed after it is found. Its own `%PROVIDES%` is read.
    ///
    /// The hook engine's `Depends` check is the only caller, and it reads an error as "nothing
    /// satisfies this". One malformed field would otherwise answer for every hook.
    #[test]
    fn a_desc_only_the_typed_parse_refuses_still_answers_a_dependency() {
        let db = crate::fixture::DbFixture::new();
        let refused = crate::fixture::MINIMAL_DESC_V1
            .replacen("%NAME%\nfoo", "%NAME%\naaa", 1)
            .replacen("%BASE%\nfoo", "%BASE%\naaa", 1)
            .replacen("%ARCH%\nx86_64", "%ARCH%\nnot an arch", 1)
            + "%PROVIDES%\nsnapshot-tool\n\n";
        db.package("aaa-1.0.0-1").desc(&refused).files(crate::fixture::MINIMAL_FILES).build();
        db.package("timeshift-1.0.0-1").with_defaults().build();

        let local = crate::local::LocalDatabase::open(db.path()).unwrap();
        let broken = local.iter().find(|package| package.name().as_ref() == "aaa").unwrap();
        assert!(broken.desc().is_err(), "the fixture must carry a typed parse the parser refuses");
        assert!(broken.eager().is_ok(), "the relation sections are readable");

        let literal = installed_satisfier(&local, &"timeshift".parse().unwrap()).unwrap();
        assert_eq!(literal.map(|package| package.name().as_ref()), Some("timeshift"));

        let provided = installed_satisfier(&local, &"snapshot-tool".parse().unwrap()).unwrap();
        assert_eq!(provided.map(|package| package.name().as_ref()), Some("aaa"));
    }
}
