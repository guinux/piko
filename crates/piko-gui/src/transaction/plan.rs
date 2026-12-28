//! The plan as the review page shows it: the steps the service described, grouped.
//!
//! The service decides the plan and describes each step: its versions, its sizes and why it
//! is in the plan (`PlanDetails`). This module only sorts the steps into the groups the page
//! shows. A plan the service did not describe, a removal with `nodeps`, is shown from its bare
//! steps, with no size.

use piko_db::printable;
use piko_i18n::Message;
use piko_txn::conflict::Overwrite;

use crate::transaction::client::{self, Conflict, Detail, Details, Options, Request, Step};

/// One package of the plan, as its row shows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Line {
    pub(crate) name: String,
    /// The version the step installs, or removes.
    pub(crate) version: String,
    /// The installed version an install replaces.
    pub(crate) from: Option<String>,
    /// The bytes the row shows: the download of an install, the installed size of a removal.
    pub(crate) size: Option<u64>,
    /// Why the package is in the plan, when that is not simply because the user asked.
    pub(crate) reason: Option<Reason>,
}

/// Why a package is in the plan, as its row says it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Reason {
    /// The named package of the plan depends on it.
    RequiredBy(String),
    /// It replaces the named installed package.
    Replaces(String),
    /// The named incoming package replaces it.
    ReplacedBy(String),
    /// It conflicts with the named incoming package.
    ConflictsWith(String),
    /// It needs the named package, which is removed.
    Needs(String),
    /// Nothing left installed needs it.
    Unneeded,
    /// The request has no solution while it stays.
    Blocking,
}

/// How the transaction changes the space the packages take on the disk.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Change {
    /// The packages take this many bytes more.
    Grows(u64),
    /// The packages take this many bytes less.
    Shrinks(u64),
}

/// The plan, in groups.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Summary {
    /// The packages installed for the first time.
    pub(crate) install: Vec<Line>,
    /// The installed packages replaced by a newer version.
    pub(crate) upgrade: Vec<Line>,
    /// The installed packages replaced by an older version.
    pub(crate) downgrade: Vec<Line>,
    /// The installed packages installed again, at the same version.
    pub(crate) reinstall: Vec<Line>,
    /// The installed packages removed.
    pub(crate) remove: Vec<Line>,
    /// How the disk use changes, when the service said it.
    pub(crate) disk: Option<Change>,
}

/// The plan the service described. Each group is in name order.
pub(crate) fn summarize(details: &Details) -> Summary {
    let mut summary = Summary::default();
    // With nothing to download, as in every undo, a column of zeros says nothing.
    let downloads = details.steps.iter().any(|detail| detail.download > 0);
    for detail in &details.steps {
        let group = match detail.change.as_str() {
            piko_dbus::change::INSTALL => &mut summary.install,
            piko_dbus::change::UPGRADE => &mut summary.upgrade,
            piko_dbus::change::DOWNGRADE => &mut summary.downgrade,
            piko_dbus::change::REINSTALL => &mut summary.reinstall,
            piko_dbus::change::REMOVE => &mut summary.remove,
            // A change this version does not know: no group says it rightly.
            _ => continue,
        };
        let size = if detail.change == piko_dbus::change::REMOVE {
            Some(detail.installed)
        } else {
            downloads.then_some(detail.download)
        };
        group.push(Line {
            name: printable(&detail.name),
            version: printable(&detail.version),
            from: (!detail.from.is_empty()).then(|| printable(&detail.from)),
            size,
            reason: reason(detail),
        });
    }
    sort(&mut summary);
    summary.disk = Some(if details.disk_change >= 0 {
        Change::Grows(details.disk_change.unsigned_abs())
    } else {
        Change::Shrinks(details.disk_change.unsigned_abs())
    });
    summary
}

/// The plan of bare steps, for a plan the service did not describe: a removal with `nodeps`.
pub(crate) fn summarize_steps(steps: &[Step]) -> Summary {
    let mut summary = Summary::default();
    for step in steps {
        let line = Line {
            name: printable(&step.name),
            version: printable(&step.version),
            from: None,
            size: None,
            reason: None,
        };
        if step.action == piko_dbus::step::REMOVE {
            summary.remove.push(line);
        } else {
            summary.install.push(line);
        }
    }
    sort(&mut summary);
    summary
}

/// Whether a notice of `level`, sent before the plan, makes the plan of an update one to review.
///
/// A note does not: it names a mirror that is behind. A `solve-note-` message does not either,
/// whatever its level: it is about what the steps leave out, and the updates screen already lists
/// the packages that `IgnorePkg` holds back. The end page shows both.
pub(crate) fn calls_for_review(level: &str, message: Option<&Message>) -> bool {
    level != piko_dbus::level::NOTE
        && !message.is_some_and(|message| message.id().starts_with("solve-note-"))
}

/// Whether the plan of `request` runs as soon as it comes, with no page to review it.
///
/// Only an update of the system does, and only when its plan is the list the updates screen showed
/// before the user asked for it: each step the service described updates a listed package to the
/// listed version, no listed update is missing, no notice calls for a review
/// ([`calls_for_review`]), and there is no removal that `HoldPkg` covers. So an update that refreshes
/// the databases first shows for review when it finds another update, or a newer version. Applying
/// the plan still asks polkit for the change, unless the service asked for it before a refresh.
pub(crate) fn applies_at_once(
    request: &Request,
    details: Option<&Details>,
    review: bool,
    held: &[String],
) -> bool {
    let (Request::Upgrade { listed, .. }, Some(details)) = (request, details) else {
        return false;
    };
    !review
        && held.is_empty()
        && !details.steps.is_empty()
        && details.steps.len() == listed.len()
        && details.steps.iter().all(|step| {
            step.change == piko_dbus::change::UPGRADE
                && listed.get(&step.name) == Some(&step.version)
        })
}

/// Whether the commit of a plan starts with no page to review it: `as_listed` is the answer of
/// [`applies_at_once`], and `asked` the options of the request.
///
/// A retry with `allow-broken-links` always shows its plan. The commit breaks packages, so one click
/// on the page of the refusal must not start it.
pub(crate) const fn skips_review(as_listed: bool, asked: &Options) -> bool {
    as_listed && !asked.allow_broken_links
}

/// The `overwrite` patterns that release exactly the paths `conflicts` names, when trying
/// `request` again with them can succeed; otherwise none.
///
/// None when the request installs no file, when the service sent fewer paths than there are
/// (`total`), or when a path is unreachable: `overwrite` never releases a directory on the way
/// that is a link. Each pattern names one path, whatever characters it holds, so the retry
/// releases no file the user did not see listed.
pub(crate) fn released(request: &Request, conflicts: &[Conflict], total: u64) -> Vec<String> {
    let complete = u64::try_from(conflicts.len()).is_ok_and(|shown| shown == total);
    let reachable =
        conflicts.iter().all(|conflict| conflict.blocker != piko_dbus::blocker::UNREACHABLE);
    if !client::overwrites(request) || conflicts.is_empty() || !complete || !reachable {
        return Vec::new();
    }
    Overwrite::exact_patterns(conflicts.iter().map(|conflict| conflict.path.as_str()))
}

/// Whether trying `request` again with `cascade` can succeed: the service named the option
/// (`retry`) for a removal that does not cascade yet (`asked`).
///
/// The retry plans again and shows the plan for review, with each package the cascade adds and
/// the package it needs, so nothing is removed that the user did not see listed.
pub(crate) fn cascades(request: &Request, asked: &Options, retry: &[String]) -> bool {
    matches!(request, Request::Remove(_))
        && !asked.cascade
        && retry.iter().any(|option| option == piko_dbus::option::CASCADE)
}

/// Whether trying `request` again with `allow-broken-links` can succeed: the service named the
/// option (`retry`), and the request does not hold it yet (`asked`).
pub(crate) fn breaks_links(request: &Request, asked: &Options, retry: &[String]) -> bool {
    client::checks_links(request)
        && !asked.allow_broken_links
        && retry.iter().any(|option| option == piko_dbus::option::ALLOW_BROKEN_LINKS)
}

/// The state of the review page's switch that removes the dependencies nothing else needs:
/// the `recursive` option of a removal, and no switch for another request.
pub(crate) fn recursive_switch(request: &Request, asked: &Options) -> Option<bool> {
    matches!(request, Request::Remove(_)).then_some(asked.recursive)
}

fn sort(summary: &mut Summary) {
    for group in [
        &mut summary.install,
        &mut summary.upgrade,
        &mut summary.downgrade,
        &mut summary.reinstall,
        &mut summary.remove,
    ] {
        group.sort_by(|left, right| left.name.cmp(&right.name));
    }
}

/// What the row of `detail` says about its cause. Nothing for a package the user asked for,
/// nor for one the upgrade found: the page already says why.
fn reason(detail: &Detail) -> Option<Reason> {
    let package = || printable(&detail.cause_package);
    let named = !detail.cause_package.is_empty();
    match detail.cause.as_str() {
        piko_dbus::cause::REQUIRED if named => Some(Reason::RequiredBy(package())),
        piko_dbus::cause::REPLACES if named => Some(Reason::Replaces(package())),
        piko_dbus::cause::REPLACED if named => Some(Reason::ReplacedBy(package())),
        piko_dbus::cause::CONFLICTS if named => Some(Reason::ConflictsWith(package())),
        piko_dbus::cause::CASCADED if named => Some(Reason::Needs(package())),
        piko_dbus::cause::UNNEEDED => Some(Reason::Unneeded),
        piko_dbus::cause::BLOCKING => Some(Reason::Blocking),
        _ => None,
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;

    fn detail(change: &str, name: &str, from: &str, cause: (&str, &str)) -> Detail {
        Detail {
            change: change.to_owned(),
            name: name.to_owned(),
            version: "2-1".to_owned(),
            from: from.to_owned(),
            download: 10,
            installed: 300,
            replaced: 100,
            cause: cause.0.to_owned(),
            cause_package: cause.1.to_owned(),
        }
    }

    #[test]
    fn a_step_goes_to_the_group_of_what_it_does_to_the_system() {
        let steps = vec![
            detail(piko_dbus::change::INSTALL, "zsh", "", (piko_dbus::cause::REQUESTED, "")),
            detail(piko_dbus::change::UPGRADE, "bash", "1-1", (piko_dbus::cause::REQUIRED, "zsh")),
            detail(piko_dbus::change::DOWNGRADE, "awk", "3-1", (piko_dbus::cause::SYSUPGRADE, "")),
            detail(piko_dbus::change::REMOVE, "nano", "", (piko_dbus::cause::CONFLICTS, "vim")),
            detail(piko_dbus::change::REINSTALL, "less", "", (piko_dbus::cause::REQUESTED, "")),
            detail("transmute", "odd", "", ("", "")),
        ];
        let summary = summarize(&Details { steps, disk_change: -4 });

        let names = |lines: &[Line]| lines.iter().map(|line| line.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&summary.install), ["zsh"]);
        assert_eq!(names(&summary.upgrade), ["bash"]);
        assert_eq!(names(&summary.downgrade), ["awk"]);
        assert_eq!(names(&summary.reinstall), ["less"]);
        assert_eq!(names(&summary.remove), ["nano"]);
        let bash = summary.upgrade.first().unwrap();
        assert_eq!((bash.from.as_deref(), bash.size), (Some("1-1"), Some(10)));
        assert_eq!(bash.reason, Some(Reason::RequiredBy("zsh".to_owned())));
        let nano = summary.remove.first().unwrap();
        assert_eq!(nano.size, Some(300), "a removal shows the space it frees");
        assert_eq!(nano.reason, Some(Reason::ConflictsWith("vim".to_owned())));
        assert_eq!(summary.install.first().unwrap().reason, None);
        assert_eq!(summary.disk, Some(Change::Shrinks(4)));
    }

    #[test]
    fn a_plan_that_downloads_nothing_shows_no_download_size() {
        let step = |change, name| Detail {
            download: 0,
            ..detail(change, name, "", (piko_dbus::cause::REQUESTED, ""))
        };
        let steps = vec![
            step(piko_dbus::change::DOWNGRADE, "bash"),
            step(piko_dbus::change::REMOVE, "nano"),
        ];
        let summary = summarize(&Details { steps, disk_change: 0 });
        assert_eq!(summary.downgrade.first().unwrap().size, None);
        assert_eq!(summary.remove.first().unwrap().size, Some(300));
    }

    /// An update of the system asked for from a list of `bash` and `zsh`, each to 2-1.
    fn update(refresh: bool) -> Request {
        let listed = ["bash", "zsh"].map(|name| (name.to_owned(), "2-1".to_owned()));
        Request::Upgrade { refresh, listed: listed.into() }
    }

    #[test]
    fn an_update_applies_at_once_only_when_its_plan_is_the_list_shown() {
        let upgrade = |name: &str| {
            detail(piko_dbus::change::UPGRADE, name, "1-1", (piko_dbus::cause::SYSUPGRADE, ""))
        };
        let plan = |steps: Vec<Detail>| Details { steps, disk_change: 0 };
        let updates = plan(vec![upgrade("zsh"), upgrade("bash")]);
        let install = Request::Install(vec!["bash".to_owned()]);
        assert!(!applies_at_once(&install, Some(&updates), false, &[]), "only an update");
        for refresh in [false, true] {
            let update = update(refresh);
            let at_once = |steps| applies_at_once(&update, Some(&plan(steps)), false, &[]);
            assert!(at_once(vec![upgrade("zsh"), upgrade("bash")]));
            assert!(!at_once(vec![upgrade("zsh"), upgrade("bash"), upgrade("nano")]), "one more");
            assert!(!at_once(vec![upgrade("bash"), upgrade("nano")]), "another one");
            assert!(!at_once(vec![upgrade("bash")]), "one missing");
            assert!(!at_once(Vec::new()));
            let newer = Detail { version: "3-1".to_owned(), ..upgrade("zsh") };
            assert!(!at_once(vec![upgrade("bash"), newer]), "a newer version");
            for change in [
                piko_dbus::change::INSTALL,
                piko_dbus::change::REINSTALL,
                piko_dbus::change::REMOVE,
                piko_dbus::change::DOWNGRADE,
            ] {
                let other = detail(change, "zsh", "", (piko_dbus::cause::REPLACES, "vim"));
                assert!(!at_once(vec![upgrade("bash"), other]), "{change}");
            }

            assert!(!applies_at_once(&update, None, false, &[]), "a plan not described");
            assert!(!applies_at_once(&update, Some(&updates), true, &[]), "a warning");
            let held = ["glibc".to_owned()];
            assert!(!applies_at_once(&update, Some(&updates), false, &held));
        }
    }

    /// A user with an `IgnorePkg` still updates with one click: the updates screen shows what it
    /// holds back.
    #[test]
    fn a_note_about_the_plan_does_not_call_for_a_review() {
        use piko_dbus::level::{NOTE, WARNING};
        let kept = Message::new("net-note-kept");
        let withheld = piko_db::solve::PlanNote::withheld(1).message;
        assert!(calls_for_review(WARNING, Some(&kept)));
        assert!(calls_for_review(WARNING, None), "a message that cannot be read");
        assert!(!calls_for_review(NOTE, Some(&kept)));
        assert!(!calls_for_review(WARNING, Some(&withheld)));
    }

    fn conflict(path: &str, blocker: &str) -> Conflict {
        Conflict {
            package: "bar".to_owned(),
            path: path.to_owned(),
            blocker: blocker.to_owned(),
            other: String::new(),
        }
    }

    /// Each listed path gets a pattern of its own, and only a complete list of paths that
    /// `overwrite` can release is offered.
    #[test]
    fn overwrite_is_offered_for_a_complete_list_of_releasable_paths() {
        let install = Request::Install(vec!["bar".to_owned()]);
        let conflicts = [
            conflict("usr/bin/b*r", piko_dbus::blocker::FILESYSTEM),
            conflict("usr/bin/foo", piko_dbus::blocker::TARGET),
        ];
        assert_eq!(released(&install, &conflicts, 2), ["usr/bin/b\\*r", "usr/bin/foo"]);
        assert!(released(&install, &conflicts, 3).is_empty(), "the list is incomplete");
        assert!(released(&Request::Remove(vec!["bar".to_owned()]), &conflicts, 2).is_empty());
        assert_eq!(released(&Request::Undo, &conflicts, 2).len(), 2);
        let unreachable = [conflict("usr/sbin/x", piko_dbus::blocker::UNREACHABLE)];
        assert!(released(&install, &unreachable, 1).is_empty());
    }

    /// `cascade` is offered for a removal the service named it for, once.
    #[test]
    fn cascade_is_offered_for_a_removal_the_service_names_it_for() {
        let remove = Request::Remove(vec!["lib".to_owned()]);
        let retry = [piko_dbus::option::CASCADE.to_owned()];
        assert!(cascades(&remove, &Options::default(), &retry));
        assert!(!cascades(&remove, &Options::default(), &[]));
        assert!(!cascades(&remove, &Options { cascade: true, ..Options::default() }, &retry));
        assert!(!cascades(&Request::Install(vec!["lib".to_owned()]), &Options::default(), &retry));
    }

    /// A plan that breaks packages is shown, even when it is the list the user saw.
    #[test]
    fn a_plan_that_breaks_packages_is_always_shown() {
        let breaks = Options { allow_broken_links: true, ..Options::default() };
        let overwrites = Options { overwrite: vec!["etc/foo".to_owned()], ..Options::default() };
        assert!(skips_review(true, &Options::default()));
        assert!(skips_review(true, &overwrites));
        assert!(!skips_review(true, &breaks));
        assert!(!skips_review(false, &Options::default()));
    }

    /// `allow-broken-links` is offered for an install the service named it for, once.
    #[test]
    fn broken_links_are_offered_for_an_install_the_service_names_them_for() {
        let install = Request::Install(vec!["lib".to_owned()]);
        let retry = [piko_dbus::option::ALLOW_BROKEN_LINKS.to_owned()];
        assert!(breaks_links(&install, &Options::default(), &retry));
        assert!(!breaks_links(&install, &Options::default(), &[]));
        let asked = Options { allow_broken_links: true, ..Options::default() };
        assert!(!breaks_links(&install, &asked, &retry));
        assert!(!breaks_links(&Request::Undo, &Options::default(), &retry));
    }

    /// A removal shows the switch in the state it was planned with; another request has none.
    #[test]
    fn only_a_removal_shows_the_recursive_switch() {
        let remove = Request::Remove(vec!["app".to_owned()]);
        assert_eq!(recursive_switch(&remove, &Options::default()), Some(false));
        let recursive = Options { recursive: true, ..Options::default() };
        assert_eq!(recursive_switch(&remove, &recursive), Some(true));
        assert_eq!(recursive_switch(&update(false), &recursive), None);
    }

    #[test]
    fn a_plan_with_no_details_has_no_size() {
        let steps = [Step {
            action: piko_dbus::step::REMOVE.to_owned(),
            name: "tree".to_owned(),
            version: "2.2-1".to_owned(),
        }];
        let summary = summarize_steps(&steps);
        let tree = summary.remove.first().unwrap();
        assert_eq!((tree.size, &tree.reason), (None, &None));
        assert_eq!(summary.disk, None);
    }
}
