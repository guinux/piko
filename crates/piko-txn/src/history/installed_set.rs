//! What tells one set of installed packages from another.
//!
//! The dates of the packages cannot: they come from a clock that can be wrong, and a package that is
//! gone has none.

use std::{collections::BTreeSet, path::Path};

use alpm_types::Sha256Checksum;
use piko_db::{EntryName, local::LocalDatabase, local::LocalPackage};

/// The checksum of the set `entries`, `<name>-<version>` each. Their order does not change it.
///
/// It is written in the history store, so another build must compute the same one.
pub(crate) fn checksum<'a>(entries: impl IntoIterator<Item = &'a str>) -> Sha256Checksum {
    let sorted: BTreeSet<&str> = entries.into_iter().collect();
    let lines: String = sorted.into_iter().flat_map(|entry| [entry, "\n"]).collect();
    Sha256Checksum::calculate_from(lines)
}

/// The checksum of the packages installed in `dbpath`. `None` when the database cannot be read: an
/// undo then compares dates, as for the entry of an older build.
pub(super) fn read_checksum(dbpath: &Path) -> Option<Sha256Checksum> {
    let local = LocalDatabase::open(dbpath.join("local")).ok()?;
    Some(self::checksum(local.iter().map(LocalPackage::entry).map(EntryName::as_str)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The value is on disk in the history of each system.
    #[test]
    fn the_checksum_of_a_set_does_not_depend_on_its_order() {
        let expected = "b92e22038ef093b36dc92245479189961a6124acc8ef2cdddf27a5d6f822ceb8";
        assert_eq!(checksum(["foo-1.0-1", "bar-1:2.0-1"]).to_string(), expected);
        assert_eq!(checksum(["bar-1:2.0-1", "foo-1.0-1"]).to_string(), expected);
        assert_ne!(checksum(["foo-1.0-1"]).to_string(), expected);
    }
}
