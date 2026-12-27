//! The services that still run old versions after a transaction: their list, and the question
//! about which ones to restart.

use std::{io::Write, path::Path};

use piko_txn::services::{self, Stale};

use crate::{cmd::txn::shell_word, i18n::tr};

/// Whether [`offer`] can ask, or only shows the command.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Mode {
    /// Ask which ones. The default answer is none: a restart cuts the connections of a service.
    Ask,
    /// Show the command that restarts the services. `--noconfirm` answers the question about the
    /// packages, not one about the services that run.
    Show,
}

/// Names the services of `stale`, and restarts the ones that the user chooses.
///
/// The transaction is complete, so nothing here changes the exit code: a service that does not
/// start again is a warning.
pub(crate) fn offer(stale: &Stale, mode: Mode, root: &Path, out: &mut impl Write) {
    if stale.services.is_empty() {
        return;
    }
    let _ = writeln!(out, "\n{}", tr!("services-stale", count = stale.services.len()));
    // A number is the answer to the question about several services.
    let numbered = mode == Mode::Ask && stale.services.len() > 1;
    for (index, service) in stale.services.iter().enumerate() {
        if numbered {
            let _ = writeln!(out, "   {}) {service}", index.saturating_add(1));
        } else {
            let _ = writeln!(out, "  {service}");
        }
    }
    match mode {
        Mode::Show => {
            let names: Vec<_> = stale.services.iter().map(|name| shell_word(name)).collect();
            let command = format!("systemctl restart {}", names.join(" "));
            let _ = writeln!(out, "{}", tr!("services-command", command = command));
        }
        Mode::Ask => {
            let chosen = self::ask(&stale.services, out);
            if !chosen.is_empty() {
                self::restart(root, &chosen, out);
            }
        }
    }
    let _ = out.flush();
}

/// Asks which of `services`, listed above the question, to restart. One service is a yes or no.
fn ask(services: &[String], out: &mut impl Write) -> Vec<String> {
    if let [service] = services {
        let prompt = format!("{} ", tr!("services-prompt-one"));
        let agreed = crate::output::confirm(out, &prompt, false);
        return agreed.then(|| service.clone()).into_iter().collect();
    }
    let prompt = format!("{} ", tr!("services-prompt"));
    let selected = crate::output::multiselect_or_none(out, &prompt, services.len());
    let chosen = services.iter().zip(&selected).filter(|(_, chosen)| **chosen);
    chosen.map(|(service, _)| service.clone()).collect()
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
        Ok(Some(outcome)) => {
            if let Some(problem) = services::problem(&outcome) {
                crate::output::warn(crate::i18n::render(&problem));
                return;
            }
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

    fn shown(services: &[&str]) -> String {
        let mut stale = Stale::default();
        stale.services = services.iter().map(|name| (*name).to_owned()).collect();
        let mut out = Vec::new();
        offer(&stale, Mode::Show, Path::new("/"), &mut out);
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn a_run_that_asks_nothing_lists_the_services_and_the_command() {
        let text = shown(&["nginx.service", r"vpn@a\x2db.service"]);

        assert!(text.contains("\n  nginx.service\n  vpn@a\\x2db.service\n"), "{text}");
        assert!(text.contains(r"systemctl restart nginx.service 'vpn@a\x2db.service'"), "{text}");
        assert_eq!(shown(&[]), "");
    }
}
