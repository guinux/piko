//! Which installed packages a package cannot work without, by the dependencies they declare.

use std::collections::{HashMap, HashSet};

use alpm_types::{RelationOrSoname, SonameV1};

use super::Input;

/// The dependencies between the packages of a transaction and those of the system.
///
/// A relation is followed by its name alone, to each package that has the name or provides it. The
/// plan already satisfies the versions. A package that the transaction removes keeps its place, as
/// it can be the one that held a library.
pub(super) struct Requirements<'a> {
    /// The names that each package needs.
    needs: HashMap<&'a str, Vec<String>>,
    /// The packages that answer to each name.
    answers: HashMap<String, Vec<&'a str>>,
}

impl<'a> Requirements<'a> {
    /// The dependencies of the incoming packages, and of the installed ones that none replaces.
    ///
    /// An entry that cannot be read declares nothing.
    pub(super) fn new(input: &Input<'a>) -> Self {
        let mut graph = Self { needs: HashMap::new(), answers: HashMap::new() };
        for package in &input.incoming {
            graph.add(package.entry.name_str(), package.depends, package.provides);
        }
        for package in input.local.iter() {
            let name = package.name().as_ref();
            if !graph.needs.contains_key(name) {
                match package.desc() {
                    Ok(desc) => graph.add(name, desc.depends(), desc.provides()),
                    Err(_) => graph.add(name, &[], &[]),
                }
            }
        }
        graph
    }

    fn add(&mut self, name: &'a str, depends: &[RelationOrSoname], provides: &[RelationOrSoname]) {
        self.needs.insert(name, depends.iter().map(self::name_of).collect());
        self.answers.entry(name.to_owned()).or_default().push(name);
        for provided in provides {
            self.answers.entry(self::name_of(provided)).or_default().push(name);
        }
    }

    /// Whether `package` is one of `wanted`, or needs one of them, through any number of others.
    pub(super) fn lead_to(&self, package: &'a str, wanted: &HashSet<&str>) -> bool {
        let mut seen = HashSet::from([package]);
        let mut queue = vec![package];
        while let Some(name) = queue.pop() {
            if wanted.contains(name) {
                return true;
            }
            let needs = self.needs.get(name).into_iter().flatten();
            for answer in needs.filter_map(|need| self.answers.get(need)).flatten() {
                if seen.insert(answer) {
                    queue.push(answer);
                }
            }
        }
        false
    }
}

/// The name in `relation`, without its version: `foo` in `foo>=2`, `libfoo.so` in
/// `libfoo.so=1-64`. The version of `lib:libfoo.so.1` is a part of its name.
pub(super) fn name_of(relation: &RelationOrSoname) -> String {
    match relation {
        RelationOrSoname::Relation(relation) => relation.name.to_string(),
        RelationOrSoname::SonameV1(
            SonameV1::Basic(name)
            | SonameV1::Unversioned { name, .. }
            | SonameV1::Explicit { name, .. },
        ) => name.to_string(),
        RelationOrSoname::SonameV2(soname) => soname.to_string(),
    }
}
