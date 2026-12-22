//! The sorts of a list of repository packages, and the menu that chooses one.
//!
//! The list of the repositories itself has no sort: its order is the priority that `pacman.conf`
//! gives each one.

use std::cmp::Reverse;

use relm4::gtk;
use relm4::gtk::prelude::*;

use crate::accessible;
use crate::i18n::{self, tr};
use crate::package_list::PackageRow;

/// How the packages of a repository or of a group are sorted.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Sort {
    #[default]
    Name,
    /// The largest installed size first. The end of a row shows the size.
    Size,
    /// The installed packages first.
    Installed,
    /// By repository, in priority order.
    Repository,
}

impl Sort {
    /// The label of the sort in the menu.
    pub(crate) fn label(self) -> String {
        match self {
            Self::Name => tr!("gui-sort-name"),
            Self::Size => tr!("gui-sort-size"),
            Self::Installed => tr!("gui-sort-installed"),
            Self::Repository => tr!("gui-sort-repository"),
        }
    }
}

/// A row of a repository package, with the size that sorts it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Sortable {
    pub(crate) row: PackageRow,
    /// The installed size in bytes.
    pub(crate) size: u64,
}

/// The rows of `packages`, sorted by `sort`. `packages` is in name order, which each sort keeps
/// between two equal packages.
pub(crate) fn rows(packages: &[Sortable], sort: Sort) -> Vec<PackageRow> {
    let mut sorted: Vec<&Sortable> = packages.iter().collect();
    match sort {
        Sort::Name => {}
        Sort::Size => sorted.sort_by_key(|package| Reverse(package.size)),
        Sort::Installed => sorted.sort_by_key(|package| !package.row.installed),
        Sort::Repository => sorted.sort_by_key(|package| package.row.repository),
    }
    sorted
        .into_iter()
        .enumerate()
        .map(|(order, package)| {
            let mut row = package.row.clone();
            row.order = order;
            if sort == Sort::Size {
                row.detail = i18n::size(package.size);
            }
            row
        })
        .collect()
}

/// A menu of `sorts`, each with its label. `choose` receives the sort the user chooses.
pub(crate) fn menu<S: Copy + 'static>(
    sorts: impl IntoIterator<Item = (String, S)>,
    choose: impl Fn(S) + 'static,
) -> gtk::DropDown {
    let (labels, sorts): (Vec<String>, Vec<S>) = sorts.into_iter().unzip();
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    let menu = gtk::DropDown::from_strings(&labels);
    menu.set_valign(gtk::Align::Center);
    accessible::name(&menu, &tr!("gui-sort"));
    menu.connect_selected_notify(move |menu| {
        let chosen = usize::try_from(menu.selected()).ok().and_then(|index| sorts.get(index));
        if let Some(sort) = chosen {
            choose(*sort);
        }
    });
    menu
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package_list::PackageKey;

    fn package(name: &str, repository: usize, size: u64, installed: bool) -> Sortable {
        let row = PackageRow {
            order: 0,
            key: PackageKey::Repository(repository, name.to_owned()),
            name: name.to_owned(),
            version: "1-1".to_owned(),
            description: String::new(),
            detail: "core".to_owned(),
            badge: None,
            explicit: None,
            orphan: false,
            foreign: false,
            installed,
            repository: Some(repository),
            held: None,
        };
        Sortable { row, size }
    }

    #[test]
    fn each_sort_keeps_the_name_order_between_equal_packages() {
        let packages = [
            package("a", 1, 10, false),
            package("b", 0, 30, true),
            package("c", 1, 30, false),
            package("d", 0, 20, true),
        ];
        let names = |sort| -> Vec<String> {
            rows(&packages, sort).into_iter().map(|row| row.name).collect()
        };
        assert_eq!(names(Sort::Name), ["a", "b", "c", "d"]);
        assert_eq!(names(Sort::Size), ["b", "c", "d", "a"]);
        assert_eq!(names(Sort::Installed), ["b", "d", "a", "c"]);
        assert_eq!(names(Sort::Repository), ["b", "d", "a", "c"]);
        let orders: Vec<usize> =
            rows(&packages, Sort::Size).into_iter().map(|row| row.order).collect();
        assert_eq!(orders, [0, 1, 2, 3]);
    }

    #[test]
    fn a_sort_by_size_shows_the_size_in_place_of_the_repository() {
        let packages = [package("a", 0, 2048, false)];
        let detail = |sort| rows(&packages, sort).first().map(|row| row.detail.clone());
        assert_eq!(detail(Sort::Repository).as_deref(), Some("core"));
        assert_eq!(detail(Sort::Size), Some(i18n::size(2048)));
    }
}
