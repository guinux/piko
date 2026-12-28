//! What a plan decided that its steps do not show, as sentences for the user: the packages
//! `IgnorePkg` holds back, what a pattern selected, the order that a dependency cycle leaves open.
//!
//! libalpm logs most of these while it plans. Here each one is a [`PlanNote`], so every frontend
//! says the same thing. A service sends them, and its client renders them in the language of its
//! user.
//!
//! Text that a mirror or `pacman.conf` chose is escaped by [`fn@crate::printable`].

use piko_i18n::{Arg, Message};

use crate::printable;
use crate::resolve::IgnoreReason;
use crate::solve::{
    BlockedReplacement, Expansion, Fidelity, IgnoredChange, IgnoredTarget, IgnoredUpgrade, Origin,
    Plan, PlanDiagnostic, ResolutionNotes, SolvableId, Universe,
};

/// How many names an expansion lists before it stops and counts the rest.
const EXPANSION_PREVIEW: usize = 20;

/// One sentence about a plan, to show before the user confirms it.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct PlanNote {
    /// Whether it is something to check before the plan is accepted. Otherwise the note only
    /// explains the plan, and nothing is wrong.
    pub is_warning: bool,
    /// The sentence.
    pub message: Message,
    /// The lines that support it. A terminal prints each one below the sentence.
    pub details: Vec<Message>,
}

impl PlanNote {
    const fn warning(message: Message) -> Self {
        Self { is_warning: true, message, details: Vec::new() }
    }

    const fn note(message: Message) -> Self {
        Self { is_warning: false, message, details: Vec::new() }
    }

    /// Says that `count` provider questions were not asked, as
    /// [`InstallQuestions::withheld`](crate::solve::InstallQuestions::withheld) reports. Each one
    /// takes its default.
    #[must_use]
    pub fn withheld(count: usize) -> Self {
        Self::warning(Message::new("solve-note-questions-withheld").arg("count", count))
    }

    /// The sentence with its details, as one message, for a frontend that shows one line for each
    /// note.
    #[must_use]
    pub fn joined(&self) -> Message {
        if self.details.is_empty() {
            return self.message.clone();
        }
        Message::new("solve-note-detailed")
            .arg("note", self.message.clone())
            .arg("details", Arg::list(self.details.iter().cloned(), "solve-note-join"))
    }
}

/// Which installed packages a request speaks for.
///
/// A broken dependency belongs to a package the transaction does not touch. Reporting it fits
/// a request that already decides something about every installed package. It is noise for an
/// install of `foo`, which was asked about `foo`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reach {
    /// A full system upgrade.
    WholeSystem,
    /// An install or a removal of named targets, and an undo.
    NamedTargets,
}

impl Expansion {
    /// What the pattern selected. A step list whose packages have no visible cause needs it: the
    /// pattern is the cause, and the steps do not show it.
    #[must_use]
    pub fn note(&self) -> PlanNote {
        let pattern = printable(&self.pattern);
        let message = if self.groups.is_empty() {
            Message::new("solve-note-matched")
        } else {
            Message::new("solve-note-matched-groups").arg("groups", self.groups.len())
        };
        let mut note =
            PlanNote::note(message.arg("pattern", pattern).arg("packages", self.names.len()));
        let list = |id, items| Message::new(id).arg("list", listed(items));
        if self.groups.is_empty() {
            note.details.push(list("solve-note-names", &self.names));
        } else {
            note.details.push(list("solve-note-groups", &self.groups));
            note.details.push(list("solve-note-packages", &self.names));
        }
        note
    }
}

impl IgnoredTarget {
    /// Says that a named group or a pattern left this package out, as `resolvedep` does
    /// (`deps.c:670`).
    #[must_use]
    pub fn note(&self) -> PlanNote {
        let package = format!("{}-{}", self.name, self.version);
        let message = Message::new("solve-note-ignoring-package").arg("package", package);
        PlanNote {
            details: covered_by(self.name.as_ref(), &self.reason),
            ..PlanNote::warning(message)
        }
    }
}

impl IgnoredChange {
    /// Says that `IgnorePkg` or `IgnoreGroup` holds this change back, for the reason `reason`.
    /// `installed` and `available` are each a name and a version.
    ///
    /// The three wordings are libalpm's (`sync.c:96`, `sync.c:106`, `sync.c:156`). Without them, a
    /// package that is held back looks like one the repositories have no new version of.
    #[must_use]
    pub fn note(
        self,
        installed: (&str, &str),
        available: (&str, &str),
        reason: &IgnoreReason,
    ) -> PlanNote {
        let (old_name, old_version) = installed;
        let (new_name, new_version) = available;
        let message = match self {
            Self::Upgrade => Message::new("solve-note-ignoring-upgrade")
                .arg("name", old_name)
                .arg("old", old_version)
                .arg("new", new_version),
            Self::Downgrade => Message::new("solve-note-ignoring-downgrade")
                .arg("name", old_name)
                .arg("old", old_version)
                .arg("new", new_version),
            Self::Replacement => Message::new("solve-note-ignoring-replacement")
                .arg("old", format!("{old_name}-{old_version}"))
                .arg("new", format!("{new_name}-{new_version}")),
        };
        PlanNote { details: covered_by(old_name, reason), ..PlanNote::warning(message) }
    }
}

impl ResolutionNotes<'_> {
    /// What the targets resolved to that the steps do not show: what each pattern selected, then
    /// what was left out, and why.
    ///
    /// The groups are not among them: whether a group was taken whole is the answer of
    /// [`InstallQuestions::groups`](crate::solve::InstallQuestions::groups).
    #[must_use]
    pub fn notes(&self, universe: &Universe<'_>) -> Vec<PlanNote> {
        let expansions = self.expansions.iter().map(Expansion::note);
        let targets = self.ignored.iter().map(IgnoredTarget::note);
        let upgrades = self.ignored_upgrades.iter().filter_map(|each| held_back(universe, each));
        let blocked = self.blocked_replacements.iter().filter_map(|each| blocked(universe, each));
        expansions.chain(targets).chain(upgrades).chain(blocked).collect()
    }
}

impl Plan {
    /// What was noticed while the steps were put together: the dependencies that could not order
    /// them, the broken dependencies of the packages that stay ([`Reach::WholeSystem`] only), then
    /// the requirements where the solver did not take the first choice of libalpm.
    #[must_use]
    pub fn notes(&self, universe: &Universe<'_>, reach: Reach) -> Vec<PlanNote> {
        let mut notes: Vec<PlanNote> =
            self.diagnostics().iter().map(|each| diagnostic(universe, each)).collect();
        let warn = |id, count| PlanNote::warning(Message::new(id).arg("count", count));
        if self.diagnostics_dropped() > 0 {
            notes.push(warn("solve-note-problems-dropped", self.diagnostics_dropped()));
        }
        if reach == Reach::WholeSystem {
            for broken in self.broken_dependencies() {
                let message = Message::new("solve-note-broken-dependency")
                    .arg("name", name_of(universe, broken.dependent))
                    .arg("relation", relation_of(universe, broken.dependent, broken.dependency));
                notes.push(PlanNote::warning(message));
            }
            if self.broken_dependencies_dropped() > 0 {
                notes.push(warn("solve-note-broken-dropped", self.broken_dependencies_dropped()));
            }
        }
        notes.extend(divergences(universe, self));
        notes
    }
}

/// The replacement or the version that a full upgrade did not take, or `None` for an id this
/// universe does not hold.
fn held_back(universe: &Universe<'_>, ignored: &IgnoredUpgrade) -> Option<PlanNote> {
    let installed = universe.get(ignored.installed)?;
    Some(ignored.kind.note(
        (installed.name().as_ref(), &installed.version().to_string()),
        (ignored.name.as_ref(), &ignored.version.to_string()),
        &ignored.reason,
    ))
}

/// Says that a full upgrade left a replacement out, because the transaction already holds another
/// package of that name.
///
/// This is the `cannot replace %s by %s` of libalpm (`sync.c:173`). It also names the repository
/// of the replacement and the package that stands in its place, because the two have one name.
fn blocked(universe: &Universe<'_>, blocked: &BlockedReplacement) -> Option<PlanNote> {
    let full_name =
        |id| universe.get(id).map(|package| format!("{}-{}", package.name(), package.version()));
    let Origin::Repository(index) = universe.get(blocked.replacement)?.origin() else {
        return None;
    };
    let message = Message::new("solve-note-blocked-replacement")
        .arg("old", full_name(blocked.installed)?)
        .arg("new", full_name(blocked.replacement)?)
        .arg("repository", universe.repository_name(index)?.to_string())
        .arg("held", full_name(blocked.held)?);
    Some(PlanNote::warning(message))
}

fn diagnostic(universe: &Universe<'_>, diagnostic: &PlanDiagnostic) -> PlanNote {
    let (id, package) = match diagnostic {
        PlanDiagnostic::DependencyCycle { package } => ("solve-note-dependency-cycle", *package),
        PlanDiagnostic::DependsUnreadable { package } => {
            ("solve-note-depends-unreadable", *package)
        }
    };
    PlanNote::warning(Message::new(id).arg("name", name_of(universe, package)))
}

/// Names the requirements where the solver did not take the first choice of libalpm, if there are
/// any.
///
/// This is not a failure: pacman plans the transaction too. It plans another one, of the same size
/// or larger, because its answer depends on the order of the targets.
fn divergences(universe: &Universe<'_>, plan: &Plan) -> Option<PlanNote> {
    let Fidelity::Diverged { requirements } = plan.fidelity() else { return None };
    let mut note =
        PlanNote::note(Message::new("solve-note-divergences").arg("count", requirements));
    note.details.extend(plan.divergences().iter().map(|divergence| {
        Message::new("solve-note-divergence")
            .arg("name", name_of(universe, divergence.dependent))
            .arg("relation", relation_of(universe, divergence.dependent, divergence.dependency))
            .arg("taken", name_of(universe, divergence.selected))
            .arg("preferred", name_of(universe, divergence.preferred))
    }));
    if plan.divergences_dropped() > 0 {
        let dropped = plan.divergences_dropped();
        note.details.push(Message::new("solve-note-divergences-dropped").arg("count", dropped));
    }
    Some(note)
}

/// The line that says why the package `name` is ignored, unless the note already shows it.
///
/// `IgnorePkg = gedit` for `gedit` explains itself, and pacman prints nothing more. A pattern or a
/// group does not: with `IgnorePkg = linux*`, the user has to guess why `linux-firmware` stays.
fn covered_by(name: &str, reason: &IgnoreReason) -> Vec<Message> {
    match reason {
        IgnoreReason::Package { pattern } if pattern == name => Vec::new(),
        other => {
            let reason = printable(&other.to_string());
            vec![Message::new("solve-note-ignored-by").arg("reason", reason)]
        }
    }
}

/// The name of the package `id`.
fn name_of(universe: &Universe<'_>, id: SolvableId) -> Arg {
    universe.get(id).map_or_else(
        || Message::new("solve-candidate-unknown").into(),
        |package| package.name().to_string().into(),
    )
}

/// The `%DEPENDS%` entry number `dependency` of `package`, or `?` when it cannot be read.
fn relation_of(universe: &Universe<'_>, package: SolvableId, dependency: usize) -> String {
    universe
        .get(package)
        .and_then(|solvable| solvable.depends().ok())
        .and_then(|depends| depends.get(dependency).map(ToString::to_string))
        .unwrap_or_else(|| "?".to_owned())
}

/// `items` with commas between them, cut off at [`EXPANSION_PREVIEW`] entries. A group name is
/// `%GROUPS%` text, which a mirror chooses, so each item is escaped.
fn listed(items: &[String]) -> Arg {
    let shown: Vec<String> =
        items.iter().take(EXPANSION_PREVIEW).map(|item| printable(item)).collect();
    let rest = items.len().saturating_sub(shown.len());
    let shown = shown.join(", ");
    if rest == 0 {
        return shown.into();
    }
    Message::new("solve-note-and-more").arg("shown", shown).arg("rest", rest).into()
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use piko_i18n::{Catalog, Language, Placeables};

    use super::*;

    fn english(message: &Message) -> String {
        Catalog::new(Language::English, Placeables::Plain).try_format(message).unwrap()
    }

    fn expansion(groups: &[&str], names: usize) -> Expansion {
        Expansion {
            pattern: "app-*".to_owned(),
            groups: groups.iter().map(|&group| group.to_owned()).collect(),
            names: (0..names).map(|index| format!("app-{index}")).collect(),
        }
    }

    fn upgrade(kind: IgnoredChange, reason: &IgnoreReason) -> PlanNote {
        kind.note(("linux-firmware", "1-1"), ("linux-firmware", "2-1"), reason)
    }

    /// One note of each kind that needs no universe.
    fn every_note() -> Vec<PlanNote> {
        let pattern = IgnoreReason::Package { pattern: "linux*".to_owned() };
        let group = IgnoreReason::Group { group: "base".to_owned(), pattern: "base".to_owned() };
        let target = IgnoredTarget {
            name: "linux".parse().unwrap(),
            version: "6.1-1".parse().unwrap(),
            reason: group.clone(),
        };
        vec![
            PlanNote::withheld(2),
            expansion(&[], 1).note(),
            expansion(&["apps"], 25).note(),
            target.note(),
            upgrade(IgnoredChange::Upgrade, &pattern),
            upgrade(IgnoredChange::Downgrade, &pattern),
            upgrade(IgnoredChange::Replacement, &group),
        ]
    }

    #[test]
    fn every_language_renders_each_note() {
        for language in Language::ALL {
            let catalog = Catalog::new(*language, Placeables::Plain);
            for note in every_note() {
                for message in note.details.iter().chain([&note.message, &note.joined()]) {
                    let rendered = catalog.try_format(message);
                    assert!(rendered.is_ok(), "{language:?}: {rendered:?}");
                }
            }
        }
    }

    /// The rule that covers a package is named only when the package does not show it.
    #[test]
    fn a_held_back_package_names_the_pattern_that_covers_it() {
        let own_name = IgnoreReason::Package { pattern: "linux-firmware".to_owned() };
        let note = upgrade(IgnoredChange::Upgrade, &own_name);
        assert!(note.is_warning);
        let line = "linux-firmware: ignoring package upgrade (1-1 => 2-1)";
        assert_eq!(english(&note.joined()), line);

        let pattern = IgnoreReason::Package { pattern: "linux*".to_owned() };
        let note = upgrade(IgnoredChange::Upgrade, &pattern);
        assert_eq!(english(&note.message), line);
        assert_eq!(english(&note.joined()), format!("{line} (IgnorePkg = linux*)"));
    }

    /// A long expansion counts what it does not list, and a group name of a mirror is escaped.
    #[test]
    fn an_expansion_lists_its_first_names() {
        let note = expansion(&["apps\u{1b}[2J"], 22).note();
        assert_eq!(english(&note.message), "app-* matched 1 group and 22 packages");
        let details: Vec<String> = note.details.iter().map(english).collect();
        let [groups, packages] = details.as_slice() else { unreachable!("{details:?}") };
        assert!(!groups.contains('\u{1b}'), "{groups}");
        assert!(packages.starts_with("Packages: app-0, app-1, "), "{packages}");
        assert!(packages.ends_with("app-19, and 2 more"), "{packages}");
    }
}
