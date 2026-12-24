//! The services that still run old versions after a transaction: their list, and the question
//! that restarts them.

use std::{io::Write, path::Path};

use piko_txn::services::{self, Stale};

use crate::{cmd::txn::shell_word, i18n::tr};

/// Whether [`offer`] can ask, or only shows the command.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Mode {
    /// Ask. The default answer is no: a restart cuts the connections of a service.
    Ask,
    /// Show the command that restarts the services. `--noconfirm` answers the question about the
    /// packages, not one about the services that run.
    Show,
}

/// Names the programs of `stale`, and restarts the services when the user says so.
///
/// `restart_advised` tells that the user already read an advice to restart the system. That ends
/// the other programs too, so they are not mentioned.
///
/// The transaction is complete, so nothing here changes the exit code: a service that does not
/// start again is a warning.
pub(crate) fn offer(
    stale: &Stale,
    restart_advised: bool,
    mode: Mode,
    root: &Path,
    out: &mut impl Write,
) {
    if stale.services.is_empty() {
        if stale.others && !restart_advised {
            let _ = writeln!(out, "\n{}", tr!("services-others-only"));
        }
        let _ = out.flush();
        return;
    }
    let _ = writeln!(out, "\n{}", tr!("services-stale"));
    for service in &stale.services {
        let _ = writeln!(out, "  {service}");
    }
    if stale.others && !restart_advised {
        let _ = writeln!(out, "{}", tr!("services-others"));
    }
    match mode {
        Mode::Show => {
            let names: Vec<_> = stale.services.iter().map(|name| shell_word(name)).collect();
            let command = format!("systemctl restart {}", names.join(" "));
            let _ = writeln!(out, "{}", tr!("services-command", command = command));
        }
        Mode::Ask => {
            let prompt = format!("{} ", tr!("services-prompt"));
            if crate::output::confirm(out, &prompt, false) {
                self::restart(root, &stale.services, out);
            }
        }
    }
    let _ = out.flush();
}

/// Restarts `services`, and shows what `systemctl` prints.
fn restart(root: &Path, services: &[String], out: &mut impl Write) {
    let restarted = services::restart(root, services, &mut |line| {
        let _ = writeln!(out, "{}", piko_db::printable(line));
        let _ = out.flush();
    });
    match restarted {
        // They restarted while the question was on the screen.
        Ok(None) => {}
        Ok(Some(outcome)) if outcome.succeeded() => {}
        Ok(Some(outcome)) => {
            crate::i18n::print_warning!("services-restart-failed", outcome = outcome.describe());
            return;
        }
        Err(error) => {
            crate::output::warn(crate::i18n::localized(&error));
            return;
        }
    }
    let _ = writeln!(out, "{}", tr!("services-restarted"));
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;

    fn shown(services: &[&str], others: bool, restart_advised: bool) -> String {
        let mut stale = Stale::default();
        stale.services = services.iter().map(|name| (*name).to_owned()).collect();
        stale.others = others;
        let mut out = Vec::new();
        offer(&stale, restart_advised, Mode::Show, Path::new("/"), &mut out);
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn a_run_that_asks_nothing_lists_the_services_and_the_command() {
        let text = shown(&["nginx.service", r"vpn@a\x2db.service"], false, false);

        assert!(text.contains("\n  nginx.service\n  vpn@a\\x2db.service\n"), "{text}");
        assert!(text.contains(r"systemctl restart nginx.service 'vpn@a\x2db.service'"), "{text}");
        assert!(!text.contains("log out"), "{text}");
    }

    /// The other programs are named once, and not after an advice to restart the system.
    #[test]
    fn the_other_programs_are_mentioned_only_without_an_advice_to_restart() {
        assert_eq!(shown(&[], false, false), "");
        assert_eq!(shown(&[], true, true), "");
        assert!(shown(&[], true, false).contains("log out"));
        assert!(shown(&["nginx.service"], true, false).contains("log out"));
        assert!(!shown(&["nginx.service"], true, true).contains("log out"));
    }
}
