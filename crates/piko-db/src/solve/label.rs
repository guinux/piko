//! How a frontend prints one candidate.

use std::fmt;

use piko_i18n::{Localize, Message};

use crate::solve::{Origin, SolvableId, Universe};

/// How a candidate prints: `name version (origin)`.
///
/// The origin matters. "glibc (installed)" and "glibc (core)" are different candidates. An
/// explanation that could not tell them apart would be unreadable exactly when it matters.
///
/// `Display` is English. The message translates the word for an installed package and for a
/// package file, and quotes the name of a repository as it is.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CandidateLabel {
    /// `name version`.
    package: String,
    origin: LabelOrigin,
}

/// The origin a [`CandidateLabel`] prints, with the name of the repository in place of its index.
#[derive(Clone, Debug, Eq, PartialEq)]
enum LabelOrigin {
    Installed,
    Repository(String),
    File,
    /// The id names no candidate of the universe.
    Unknown,
}

impl CandidateLabel {
    /// `name version` without the origin, for a sentence that already states it.
    #[must_use]
    pub fn package(&self) -> &str {
        &self.package
    }

    /// The label of the installed package `package`, spelled `name version`.
    #[cfg(test)]
    pub(crate) fn installed(package: &str) -> Self {
        Self { package: package.to_owned(), origin: LabelOrigin::Installed }
    }

    /// The label of `package`, spelled `name version`, in the repository `repository`.
    #[cfg(test)]
    pub(crate) fn in_repository(package: &str, repository: &str) -> Self {
        Self { package: package.to_owned(), origin: LabelOrigin::Repository(repository.to_owned()) }
    }

    /// The label of the package file that holds `package`, spelled `name version`.
    #[cfg(test)]
    pub(crate) fn file(package: &str) -> Self {
        Self { package: package.to_owned(), origin: LabelOrigin::File }
    }
}

impl fmt::Display for CandidateLabel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let package = &self.package;
        match &self.origin {
            LabelOrigin::Installed => write!(f, "{package} (installed)"),
            LabelOrigin::Repository(repository) => write!(f, "{package} ({repository})"),
            LabelOrigin::File => write!(f, "{package} (file)"),
            LabelOrigin::Unknown => f.write_str(package),
        }
    }
}

impl Localize for CandidateLabel {
    fn message(&self) -> Message {
        let message = match &self.origin {
            LabelOrigin::Installed => Message::new("solve-candidate-installed"),
            LabelOrigin::Repository(repository) => {
                Message::new("solve-candidate-repository").arg("repository", repository.as_str())
            }
            LabelOrigin::File => Message::new("solve-candidate-file"),
            LabelOrigin::Unknown => return Message::new("solve-candidate-unknown"),
        };
        message.arg("package", self.package.as_str())
    }
}

/// The label of the candidate `id`.
///
/// This is public because a frontend sometimes names a candidate outside an explanation, in a
/// prompt listing the providers of a dependency. It must spell it the same way, or the two
/// drift.
#[must_use]
pub fn describe_candidate(universe: &Universe<'_>, id: SolvableId) -> CandidateLabel {
    let Some(solvable) = universe.get(id) else {
        return CandidateLabel { package: "<unknown>".to_owned(), origin: LabelOrigin::Unknown };
    };
    let origin = match solvable.origin() {
        Origin::Installed => LabelOrigin::Installed,
        Origin::Repository(index) => LabelOrigin::Repository(
            universe.repository_name(index).map_or_else(|| "?".to_owned(), ToString::to_string),
        ),
        Origin::File(_) => LabelOrigin::File,
    };
    CandidateLabel { package: format!("{} {}", solvable.name(), solvable.version()), origin }
}

#[cfg(test)]
mod tests {
    use piko_i18n::{Catalog, Language, Placeables};

    use super::*;

    fn every_label() -> [CandidateLabel; 4] {
        [
            CandidateLabel::installed("a 1-1"),
            CandidateLabel::in_repository("a 1-1", "core"),
            CandidateLabel::file("a 1-1"),
            CandidateLabel { package: "<unknown>".to_owned(), origin: LabelOrigin::Unknown },
        ]
    }

    #[test]
    fn the_english_catalog_renders_each_label_as_display_does() {
        let catalog = Catalog::new(Language::English, Placeables::Plain);
        for label in every_label() {
            assert_eq!(catalog.try_format(&label.message()), Ok(label.to_string()));
        }
    }

    #[test]
    fn the_origin_is_translated_and_the_repository_is_not() {
        let catalog = Catalog::new(Language::French, Placeables::Plain);
        let rendered = every_label().map(|label| catalog.format(&label.message()));
        assert_eq!(rendered, ["a 1-1 (installé)", "a 1-1 (core)", "a 1-1 (fichier)", "<inconnu>"]);
    }
}
