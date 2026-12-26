//! The English `Display` and the [`Message`] of each planning failure, for a frontend in
//! another process: a service sends the message, and its client renders it in the language of
//! its user.
//!
//! A [`Diagnosis`](crate::solve::Diagnosis) is the exception. It is a shape, its facts and its
//! remedies, each with its own message, so a frontend shows each one on its own line. The
//! message of a failure that carries one is the message of its shape.
//!
//! Each message renders in English exactly as the type's `Display` writes it. The tests below
//! build one value of every variant and compare the two.

use std::fmt;

use piko_i18n::{Localize, Message};

use crate::solve::{
    BrokenRequirement, BrokenRequirements, ExpansionFailure, InstallFailure, NamedRemovalFailure,
    RemovalFailure, Side, TargetResolutionFailure,
};

impl fmt::Display for ExpansionFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoMatch { pattern, side: Side::Installable } => write!(
                f,
                "no package or group matching {pattern} was found in any configured repository"
            ),
            Self::NoMatch { pattern, side: Side::Installed } => {
                write!(f, "no installed package or group matches {pattern}")
            }
            Self::TooBroad { pattern, limit } => {
                write!(f, "{pattern} matches more than {limit} packages")
            }
            Self::AllIgnored { pattern, .. } => {
                write!(f, "every package matching {pattern} is ignored")
            }
            Self::Versioned(target) => {
                write!(f, "{target} is a glob pattern with a version requirement")
            }
        }
    }
}

impl Localize for ExpansionFailure {
    fn message(&self) -> Message {
        match self {
            Self::NoMatch { pattern, side: Side::Installable } => {
                Message::new("solve-pattern-not-found").arg("pattern", pattern)
            }
            Self::NoMatch { pattern, side: Side::Installed } => {
                Message::new("solve-pattern-not-installed").arg("pattern", pattern)
            }
            // The limit as text: it is a bound, not a number of items to choose a plural for.
            Self::TooBroad { pattern, limit } => Message::new("solve-pattern-too-broad")
                .arg("pattern", pattern)
                .arg("limit", limit.to_string()),
            Self::AllIgnored { pattern, .. } => {
                Message::new("solve-pattern-ignored").arg("pattern", pattern)
            }
            Self::Versioned(target) => {
                Message::new("solve-pattern-versioned").arg("target", target)
            }
        }
    }
}

impl fmt::Display for TargetResolutionFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDependencyString(target) => {
                write!(f, "{target} is not a valid dependency string")
            }
            Self::NotFound { target, nearest: None } => {
                write!(f, "no package satisfying {target} was found in any configured repository")
            }
            Self::NotFound { target, nearest: Some(nearest) } => write!(
                f,
                "no package satisfying {target} was found in any configured repository; \
                 the closest candidate is {nearest}"
            ),
            Self::Pattern(failure) => failure.fmt(f),
            Self::Ignored { target, .. } => {
                write!(f, "every package satisfying {target} is ignored")
            }
        }
    }
}

impl Localize for TargetResolutionFailure {
    fn message(&self) -> Message {
        match self {
            Self::InvalidDependencyString(target) => {
                Message::new("solve-target-invalid").arg("target", target)
            }
            Self::NotFound { target, nearest: None } => {
                Message::new("solve-target-not-found").arg("target", target)
            }
            Self::NotFound { target, nearest: Some(nearest) } => {
                Message::new("solve-target-not-found-nearest")
                    .arg("target", target)
                    .arg("nearest", nearest.message())
            }
            Self::Pattern(failure) => failure.message(),
            Self::Ignored { target, .. } => {
                Message::new("solve-target-ignored").arg("target", target)
            }
        }
    }
}

impl fmt::Display for InstallFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Target(failure) => failure.fmt(f),
            Self::Unsatisfiable(diagnosis) => diagnosis.shape().fmt(f),
            Self::BreaksDependencies(_) => {
                f.write_str("the transaction would break dependencies of installed packages")
            }
            Self::LostFileCandidate => f.write_str("the universe lost a package file candidate"),
            Self::Planner(error) => error.fmt(f),
        }
    }
}

impl Localize for InstallFailure {
    fn message(&self) -> Message {
        match self {
            Self::Target(failure) => failure.message(),
            Self::Unsatisfiable(diagnosis) => diagnosis.shape().message(),
            Self::BreaksDependencies(_) => Message::new("solve-breaks-dependencies"),
            Self::LostFileCandidate => Message::new("solve-lost-file-candidate"),
            Self::Planner(error) => error.message(),
        }
    }
}

impl BrokenRequirements {
    /// One line for each dependency, then one that counts those that are not listed.
    #[must_use]
    pub fn facts(&self) -> Vec<Message> {
        let more = (self.dropped > 0)
            .then(|| Message::new("solve-breaks-more").arg("count", self.dropped));
        self.shown.iter().map(Localize::message).chain(more).collect()
    }
}

impl fmt::Display for BrokenRequirement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { package, relation, satisfier, incoming } = self;
        match incoming {
            Some(version) => write!(f, "installing {satisfier} {version}")?,
            None => write!(f, "removing {satisfier}")?,
        }
        write!(f, " breaks {relation}, which {package} requires")
    }
}

impl Localize for BrokenRequirement {
    fn message(&self) -> Message {
        let message = match &self.incoming {
            Some(version) => Message::new("solve-install-breaks").arg("version", version.as_str()),
            None => Message::new("solve-removal-breaks"),
        };
        message
            .arg("satisfier", self.satisfier.as_str())
            .arg("relation", self.relation.as_str())
            .arg("package", self.package.as_str())
    }
}

impl fmt::Display for RemovalFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotInstalled(name) => write!(f, "no installed package or group named {name}"),
            Self::WouldBreakSystem(diagnosis) => diagnosis.shape().fmt(f),
            Self::Planner(error) => error.fmt(f),
        }
    }
}

impl Localize for RemovalFailure {
    fn message(&self) -> Message {
        match self {
            Self::NotInstalled(name) => Message::new("solve-not-installed").arg("name", name),
            Self::WouldBreakSystem(diagnosis) => diagnosis.shape().message(),
            Self::Planner(error) => error.message(),
        }
    }
}

impl fmt::Display for NamedRemovalFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotInstalled(name) => write!(f, "package {name} is not installed"),
        }
    }
}

impl Localize for NamedRemovalFailure {
    fn message(&self) -> Message {
        match self {
            Self::NotInstalled(name) => {
                Message::new("solve-package-not-installed").arg("name", name)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::solve::CandidateLabel;

    /// One value of every variant, each with its English `Display`.
    fn every_failure() -> Vec<(String, Message)> {
        let expansions = [
            ExpansionFailure::NoMatch { pattern: "gnome-*".to_owned(), side: Side::Installable },
            ExpansionFailure::NoMatch { pattern: "gnome-*".to_owned(), side: Side::Installed },
            ExpansionFailure::TooBroad { pattern: "*".to_owned(), limit: 4096 },
            ExpansionFailure::AllIgnored { pattern: "linux*".to_owned(), candidates: Vec::new() },
            ExpansionFailure::Versioned("python-*>=3.0".to_owned()),
        ];
        let targets = [
            TargetResolutionFailure::InvalidDependencyString("foo>=".to_owned()),
            TargetResolutionFailure::NotFound { target: "foo".to_owned(), nearest: None },
            TargetResolutionFailure::NotFound {
                target: "foo>=2".to_owned(),
                nearest: Some(CandidateLabel::installed("foo 1.0-1")),
            },
            TargetResolutionFailure::Pattern(ExpansionFailure::Versioned("a*>1".to_owned())),
            TargetResolutionFailure::Ignored { target: "linux".to_owned(), candidates: Vec::new() },
        ];
        let broken_list = BrokenRequirements::default();
        let installs =
            [InstallFailure::LostFileCandidate, InstallFailure::BreaksDependencies(broken_list)];
        let broken = [Some("26.11.0-1".to_owned()), None].map(|incoming| BrokenRequirement {
            package: "poppler-glib".to_owned(),
            relation: "poppler=26.12.0".to_owned(),
            satisfier: "poppler".to_owned(),
            incoming,
        });
        let removals = [RemovalFailure::NotInstalled("foo".to_owned())];
        let named = [NamedRemovalFailure::NotInstalled("foo".to_owned())];

        let mut all = Vec::new();
        all.extend(expansions.iter().map(|each| (each.to_string(), each.message())));
        all.extend(targets.iter().map(|each| (each.to_string(), each.message())));
        all.extend(installs.iter().map(|each| (each.to_string(), each.message())));
        all.extend(broken.iter().map(|each| (each.to_string(), each.message())));
        all.extend(removals.iter().map(|each| (each.to_string(), each.message())));
        all.extend(named.iter().map(|each| (each.to_string(), each.message())));
        all
    }

    #[test]
    fn the_english_catalog_renders_each_failure_as_display_does() {
        let catalog =
            piko_i18n::Catalog::new(piko_i18n::Language::English, piko_i18n::Placeables::Plain);
        for (display, message) in every_failure() {
            assert_eq!(catalog.try_format(&message).as_deref(), Ok(display.as_str()));
        }
    }

    #[test]
    fn every_language_renders_each_failure() {
        for language in piko_i18n::Language::ALL {
            let catalog = piko_i18n::Catalog::new(*language, piko_i18n::Placeables::Plain);
            for (_, message) in every_failure() {
                let rendered = catalog.try_format(&message);
                assert!(rendered.is_ok(), "{language:?}: {rendered:?}");
            }
        }
    }
}
