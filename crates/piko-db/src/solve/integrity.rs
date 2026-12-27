//! Whether the installed packages can all be installed together, as `pacman -Dk` asks.
//!
//! A transaction keeps this true for the packages it touches, and leaves an old problem alone. So
//! a system reaches a state with a problem through `--nodeps`, `--overwrite` or a file edited by
//! hand, and nothing names the problem until a later transaction meets it.

use std::collections::{BTreeMap, HashMap, HashSet};

use alpm_types::{Name, PackageRelation, RelationOrSoname};

use super::universe::{LookupBudget, Solvable, SolvableId, Universe, UniverseOptions};
use crate::{Limits, Result, SharedError, local::LocalDatabase};

/// What [`check_installed`] found.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct Integrity {
    /// The packages with a `desc` that cannot be read. When there is one, the dependencies and
    /// the conflicts are not checked: what this package provides is unknown, so each package
    /// that needs it would look broken.
    pub unreadable_desc: Vec<(Name, SharedError)>,
    /// The packages with a `files` that cannot be read. Their files are in no [`SharedFile`].
    pub unreadable_files: Vec<(Name, SharedError)>,
    /// Each dependency that no installed package satisfies, in database order.
    pub unsatisfied: Vec<Unsatisfied>,
    /// Each pair of packages in conflict, once, in database order.
    pub conflicts: Vec<InstalledConflict>,
    /// Each file that several packages own, sorted by path. A directory is not one: packages share
    /// it on purpose.
    pub shared_files: Vec<SharedFile>,
}

/// A dependency of an installed package that no installed package satisfies.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct Unsatisfied {
    /// The package.
    pub package: Name,
    /// The dependency, from its `%DEPENDS%`.
    pub dependency: RelationOrSoname,
}

/// Two installed packages that conflict.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct InstalledConflict {
    /// The package that declares the conflict.
    pub package: Name,
    /// The package it conflicts with.
    pub other: Name,
    /// The `%CONFLICTS%` entry that `other` matches, by its name or by its `%PROVIDES%`.
    pub conflict: PackageRelation,
}

/// A file that several installed packages own.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct SharedFile {
    /// The path, relative to the installation root.
    pub path: String,
    /// The owners, two or more, in database order.
    pub owners: Vec<Name>,
}

/// Checks the dependencies, the conflicts and the file lists of every installed package against
/// each other. It reads the local database alone, never the files on the system.
///
/// # Errors
///
/// [`Error::TooManySolvables`](crate::Error::TooManySolvables) and
/// [`Error::TooManyLookups`](crate::Error::TooManyLookups) if the database passes a bound of
/// `limits`. An entry that cannot be read is no error: it is in the [`Integrity`].
pub fn check_installed(local: &LocalDatabase, limits: &Limits) -> Result<Integrity> {
    let mut found = Integrity::default();
    for package in local {
        if let Err(error) = package.eager() {
            found.unreadable_desc.push((package.name().clone(), error));
        }
    }
    if found.unreadable_desc.is_empty() {
        let universe = Universe::build(local, [], UniverseOptions::new().limits(*limits))?;
        let mut lookups = LookupBudget::new(limits.solve_max_lookups);
        for solvable in universe.iter() {
            self::unsatisfied(&universe, &solvable, &mut lookups, &mut found.unsatisfied)?;
        }
        found.conflicts = self::conflicts(&universe, &mut lookups)?;
    }
    self::shared_files(local, &mut found);
    Ok(found)
}

/// Adds each dependency of `solvable` that nothing satisfies. A package can satisfy its own.
fn unsatisfied(
    universe: &Universe<'_>,
    solvable: &Solvable<'_>,
    lookups: &mut LookupBudget,
    found: &mut Vec<Unsatisfied>,
) -> Result<()> {
    for dependency in solvable.installed_depends().unwrap_or_default() {
        if universe.satisfiers_within(dependency, lookups)?.is_empty() {
            found.push(Unsatisfied {
                package: solvable.name().clone(),
                dependency: dependency.clone(),
            });
        }
    }
    Ok(())
}

/// Each pair of packages in conflict. Two packages that both declare it are one pair, where
/// `check_conflict` (`conflict.c:160`) lists two.
fn conflicts(
    universe: &Universe<'_>,
    lookups: &mut LookupBudget,
) -> Result<Vec<InstalledConflict>> {
    let mut seen: HashSet<(SolvableId, SolvableId)> = HashSet::new();
    let mut found = Vec::new();
    for solvable in universe.iter() {
        for conflict in solvable.conflicts() {
            for id in universe.matching(conflict, lookups)? {
                let pair = (solvable.id().min(id), solvable.id().max(id));
                // A package that provides what it conflicts with keeps the others away.
                if id == solvable.id() || !seen.insert(pair) {
                    continue;
                }
                let Some(other) = universe.get(id) else { continue };
                found.push(InstalledConflict {
                    package: solvable.name().clone(),
                    other: other.name().clone(),
                    conflict: conflict.clone(),
                });
            }
        }
    }
    Ok(found)
}

/// Fills [`Integrity::shared_files`] and [`Integrity::unreadable_files`].
fn shared_files(local: &LocalDatabase, found: &mut Integrity) {
    let mut first: HashMap<&str, &Name> = HashMap::new();
    let mut shared: BTreeMap<&str, Vec<Name>> = BTreeMap::new();
    for package in local {
        let paths = match package.file_list() {
            Ok(paths) => paths,
            Err(error) => {
                found.unreadable_files.push((package.name().clone(), error));
                continue;
            }
        };
        for path in paths.filter(|path| !path.ends_with('/')) {
            let owner = *first.entry(path).or_insert(package.name());
            // A list can name one path twice, which is a defect of that list.
            if owner == package.name() {
                continue;
            }
            let owners = shared.entry(path).or_insert_with(|| vec![owner.clone()]);
            if owners.last() != Some(package.name()) {
                owners.push(package.name().clone());
            }
        }
    }
    found.shared_files = shared
        .into_iter()
        .map(|(path, owners)| SharedFile { path: path.to_owned(), owners })
        .collect();
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;
    use crate::fixture::{DbFixture, PackageSpec, Scenario};

    fn check(packages: impl IntoIterator<Item = PackageSpec>) -> Integrity {
        let scenario = packages.into_iter().fold(Scenario::new(), Scenario::installed).build();
        check_installed(scenario.local(), &Limits::default()).unwrap()
    }

    fn unsatisfied(found: &Integrity) -> Vec<(String, String)> {
        let text = |each: &Unsatisfied| (each.package.to_string(), each.dependency.to_string());
        found.unsatisfied.iter().map(text).collect()
    }

    #[test]
    fn a_dependency_that_nothing_satisfies_is_found() {
        let found = check([
            PackageSpec::new("app", "1-1").depends(["lib>=2", "tool", "libx.so=1-64", "gone"]),
            PackageSpec::new("lib", "1-1"),
            PackageSpec::new("other", "1-1").provides(["tool", "libx.so=1-64"]),
            PackageSpec::new("own", "1-1").provides(["virtual"]).depends(["virtual"]),
        ]);
        let missing = |dependency: &str| ("app".to_owned(), dependency.to_owned());
        assert_eq!(unsatisfied(&found), [missing("lib>=2"), missing("gone")]);
        assert!(found.conflicts.is_empty() && found.shared_files.is_empty());
    }

    /// Both declare it, and it is one problem. `mta` provides what it conflicts with, so that no
    /// other package provides it, and does not conflict with itself.
    #[test]
    fn a_conflict_between_two_installed_packages_is_found_once() {
        let found = check([
            PackageSpec::new("aaa", "1-1").conflicts(["bbb<2"]),
            PackageSpec::new("bbb", "1-1").conflicts(["aaa"]),
            PackageSpec::new("ccc", "1-1").conflicts(["bbb>1"]),
            PackageSpec::new("mta", "1-1").provides(["smtp"]).conflicts(["smtp"]),
            PackageSpec::new("mtb", "1-1").provides(["smtp"]),
        ]);
        let pairs: Vec<[String; 3]> = found
            .conflicts
            .iter()
            .map(|each| {
                [each.package.to_string(), each.other.to_string(), each.conflict.to_string()]
            })
            .collect();
        assert_eq!(pairs, [["aaa", "bbb", "bbb<2"], ["mta", "mtb", "smtp"]]);
    }

    /// Three owners of one file are one problem, and a directory is none.
    #[test]
    fn a_file_with_several_owners_is_found_and_a_directory_is_not() {
        let db = DbFixture::new();
        for (name, own) in [("aaa", "a"), ("bbb", "b"), ("ccc", "c")] {
            let package = PackageSpec::new(name, "1-1");
            db.package(&package.entry())
                .desc(&package.local_desc())
                .files(&format!("%FILES%\netc/\netc/{own}\netc/shared\n\n"))
                .build();
        }
        let local = LocalDatabase::open(db.path()).unwrap();

        let found = check_installed(&local, &Limits::default()).unwrap();

        assert_eq!(found.shared_files.len(), 1);
        let shared = found.shared_files.first().unwrap();
        assert_eq!(shared.path, "etc/shared");
        let owners: Vec<String> = shared.owners.iter().map(ToString::to_string).collect();
        assert_eq!(owners, ["aaa", "bbb", "ccc"]);
    }

    /// `app` needs `lib`, and the `desc` of `lib` cannot be read. The check must say that, and not
    /// that `app` is broken.
    #[test]
    fn an_unreadable_entry_is_reported_and_accuses_no_other_package() {
        let db = DbFixture::new();
        let app = PackageSpec::new("app", "1-1").depends(["lib"]);
        db.package(&app.entry()).desc(&app.local_desc()).files("%FILES%\n").build();
        let lib = format!("{}%DEPENDS%\n=1\n\n", PackageSpec::new("lib", "1-1").local_desc());
        db.package("lib-1-1").desc(&lib).files("not a file list\n").build();
        let local = LocalDatabase::open(db.path()).unwrap();

        let found = check_installed(&local, &Limits::default()).unwrap();

        let named = |unreadable: &[(Name, SharedError)]| -> Vec<String> {
            unreadable.iter().map(|(name, _)| name.to_string()).collect()
        };
        assert_eq!(named(&found.unreadable_desc), ["lib"]);
        assert_eq!(named(&found.unreadable_files), ["lib"]);
        assert!(found.unsatisfied.is_empty(), "{:?}", found.unsatisfied);
    }

    #[test]
    fn the_lookups_are_bounded() {
        let scenario = Scenario::new()
            .installed(PackageSpec::new("app", "1-1").depends(["lib"]))
            .installed(PackageSpec::new("lib", "1-1"))
            .build();
        let limits = Limits { solve_max_lookups: 0, ..Limits::default() };
        assert!(matches!(
            check_installed(scenario.local(), &limits),
            Err(crate::Error::TooManyLookups { max: 0 })
        ));
    }
}
