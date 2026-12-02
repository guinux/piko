//! The `HoldPkg` prompt, and how a refused removal is reported: the parts of removal that stay
//! CLI-only.
//!
//! The planning algorithm itself is [`piko_txn::session::prepare_removal`], over
//! [`piko_db::solve`]'s `plan_removal`. Which packages `HoldPkg` covers is
//! [`piko_txn::session::held`]. So any frontend gets the same plan, and the same held names, as
//! `piko plan -R` and `piko remove`. What is left here is genuinely frontend-only.

use piko_db::solve::RemovalFailure;

/// pacman's `HoldPkg` guard: whether a removal that takes away the `held` packages may go
/// ahead.
///
/// `held` is what [`piko_txn::session::held`] found among the packages removed. Which names a
/// pattern covers is that function's rule, pacman's, not this prompt's.
///
/// Transcribed from `pacman_remove` (`remove.c:133-145`). That function warns once per held
/// package, then asks a single `noyes` question, a prompt whose default is no.
///
/// 1. It is a prompt, not a hard error. A held package can be removed; the user just has to
///    say so. Making it an error would put piko on the wrong side of a decision pacman leaves
///    to the person running it.
/// 2. `noconfirm` refuses rather than accepts. pacman's `question` returns the preset when
///    `config->noconfirm` is set (`util.c:1737`), and `noyes`'s preset is 0. The flag that
///    means "assume yes" everywhere else means "assume no" here. So an unattended
///    `piko remove --noconfirm` does not take away a held package. piko prints why, rather
///    than echoing pacman's prompt with no answer after it. Exiting non-zero without
///    explaining is worse than a line of output.
/// 3. It runs before the plan is displayed. The warnings are then not buried under a step
///    list the user is about to be told they cannot have.
///
/// piko keeps the per-package warnings that pacman's `--print` path drops. That is not a
/// behavioral divergence. pacman loses them to `config->logmask &= ~ALPM_LOG_WARNING`
/// (`pacman.c:1300`), a blanket mute of every warning under `--print`. It is not a decision
/// about this one. Naming the held package is what makes the refusal actionable.
///
/// Returns `true` to continue. A refusal is [`ExitCode::FAILURE`] at every call site, unlike an
/// ordinary declined prompt, which piko exits `0` for. The `noconfirm` path reaches this
/// refusal with nobody having declined anything. Reporting success for a removal that did not
/// happen is how a script concludes the package is gone. pacman returns 1 for both.
///
/// [`ExitCode::FAILURE`]: std::process::ExitCode::FAILURE
pub fn hold_allows(held: &[String], noconfirm: bool, out: &mut impl std::io::Write) -> bool {
    if held.is_empty() {
        return true;
    }

    for name in held {
        crate::i18n::print_warning!("removal-held", name = name.as_str());
    }
    if noconfirm {
        // Deliberately does not name a flag. `piko remove` arrives here from `--noconfirm`;
        // `piko plan -R` arrives here always (see the call site for why `--print` forces it).
        crate::i18n::print_error!("removal-held-unattended");
        return false;
    }
    let prompt = format!("{} ", crate::i18n::tr!("removal-held-prompt"));
    crate::output::confirm(out, &prompt, false)
}

/// Prints a [`RemovalFailure`] to stderr, with the hint that fits it.
pub fn report(failure: &RemovalFailure) {
    match failure {
        RemovalFailure::NotInstalled(name) => {
            crate::i18n::print_error!("removal-not-installed", name = name.to_string());
        }
        RemovalFailure::WouldBreakSystem(diagnosis) => {
            crate::cmd::plan::print_diagnosis(diagnosis);
            crate::i18n::print_note!("removal-cascade-hint");
        }
        RemovalFailure::Planner(error) => crate::output::report(error.as_ref()),
        // A failure this frontend does not know yet.
        other => crate::i18n::print_error!("cli-unknown-failure", failure = format!("{other:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::hold_allows;

    fn patterns(entries: &[&str]) -> Vec<String> {
        entries.iter().map(|entry| (*entry).to_owned()).collect()
    }

    /// A removal that touches nothing held must not prompt at all, so `out` stays empty. This
    /// is the case every ordinary `piko remove` takes.
    #[test]
    fn nothing_held_means_no_prompt_and_no_output() {
        let mut out = Vec::new();
        assert!(hold_allows(&[], false, &mut out));
        assert!(out.is_empty(), "a prompt was written when nothing was held");
    }

    /// `noconfirm` is the one flag whose meaning inverts here: pacman's `noyes` returns its
    /// preset of 0. A held package must therefore stop an unattended run, and must do so
    /// without writing a question nobody can answer.
    #[test]
    fn noconfirm_refuses_rather_than_accepting() {
        let mut out = Vec::new();
        assert!(!hold_allows(&patterns(&["pacman"]), true, &mut out));
        assert!(out.is_empty(), "a question was asked despite there being nobody to answer it");
    }
}
