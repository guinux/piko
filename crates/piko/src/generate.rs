//! The shell completions and the manual pages, printed for a package to install.
//!
//! Both come from the clap definition of `cli`, so they name each command and each option that
//! exists, with the text of `--help`. `piko __generate` prints one file on the standard output,
//! and writes nothing itself. `just piko-assets` puts each file where a package installs it.
//!
//! ```text
//! piko __generate bash          the completions of a shell: bash, fish or zsh
//! piko __generate pages         the name of each manual page, one per line
//! piko __generate page piko-key the page of `piko key`
//! ```
//!
//! The language is the one the environment selects. The fish and zsh scripts describe each command
//! and each option, so a package installs the loaders of `crates/piko/data`, which run
//! `piko __generate` in the shell of the user. The bash script has no description and is the same
//! in every language, so a package installs it as it is. The manual pages are in English: a
//! package sets `LC_ALL=C`, and its files do not depend on the machine that builds them.
//!
//! # Names of packages
//!
//! `clap_complete` completes commands and options only. [`names`] says which arguments take the
//! name of a package or of a repository, and each script gets functions that ask `piko` for them:
//!
//! - bash: a function wraps the one clap writes;
//! - fish: more `complete` lines follow those clap writes;
//! - zsh: [`NAMED`] marks each argument with a value hint piko does not use, and the function that
//!   clap writes for the hint is replaced by piko's.

use std::ffi::{OsStr, OsString};
use std::io::Write as _;
use std::process::ExitCode;

use clap::{Command, CommandFactory as _, ValueHint};
use clap_complete::{Shell, generate};
use clap_mangen::{
    Man,
    roff::{Roff, roman},
};
use piko_i18n::Language;

use crate::cli::Cli;

/// The hidden argument that prints a file for a package. It is not a subcommand, so neither the
/// help, the completions nor the manual name it.
const ARGUMENT: &str = "__generate";

/// The section of the manual, the one `pacman(8)` is in.
const SECTION: &str = "8";

/// What an argument names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Names {
    /// An installed package.
    Installed,
    /// A package of a repository.
    Available,
    /// An installed package, or one of a repository.
    Any,
    /// A repository of `pacman.conf`.
    Repository,
}

/// Each kind of name: the hint that marks it for zsh, what `clap_complete` writes for that hint,
/// and the suffix of the function that lists the names.
const NAMED: [(Names, ValueHint, &str, &str); 4] = [
    (Names::Installed, ValueHint::Username, "_users", "installed"),
    (Names::Available, ValueHint::Hostname, "_hosts", "available"),
    (Names::Any, ValueHint::EmailAddress, "_email_addresses", "packages"),
    (Names::Repository, ValueHint::Url, "_urls", "repositories"),
];

/// What the positional argument of `command` names, for a command that takes a name.
fn names(command: &str) -> Option<Names> {
    match command {
        "check" | "mark" | "remove" | "why" => Some(Names::Installed),
        "install" | "plan" | "resolve" | "update" => Some(Names::Available),
        "files" | "info" => Some(Names::Any),
        "refresh" => Some(Names::Repository),
        _ => None,
    }
}

/// The suffix of the function that lists `names`.
fn function(names: Names) -> &'static str {
    NAMED.iter().find(|(each, ..)| *each == names).map_or("", |(.., function)| *function)
}

/// The bash functions that add names to `_piko`, the function clap writes.
///
/// `@OPTIONS@` is each option that takes a value, and `@COMMANDS@` the kind of each command.
const BASH: &str = r#"
_piko_with_names() {
    local cur="${COMP_WORDS[COMP_CWORD]}" prev="$3" command="" kind="" index=1
    _piko "$@"
    if [[ "$prev" == --repo ]]; then
        kind=repositories
    else
        case "$prev" in
            @OPTIONS@) return 0 ;;
        esac
        while (( index < COMP_CWORD )); do
            case "${COMP_WORDS[index]}" in
                @OPTIONS@) (( index++ )) ;;
                -*) ;;
                *) command="${COMP_WORDS[index]}"; break ;;
            esac
            (( index++ ))
        done
        case "$command" in
@COMMANDS@
        esac
    fi
    [[ -z "$kind" || "$cur" == -* ]] && return 0
    # `compgen -W` would expand a `$(...)` in a name, so each name is compared here.
    # With no match, `-o default` completes the name of a file.
    local name
    COMPREPLY=()
    while IFS= read -r name; do
        [[ "$name" == "$cur"* ]] && COMPREPLY+=("$name")
    done < <(
        case "$kind" in
            installed) piko list -q ;;
            available) piko search -rq -- "$cur*" ;;
            packages) piko search -q -- "$cur*" ;;
            repositories) piko list -rq ;;
        esac 2>/dev/null
    )
    return 0
}

complete -F _piko_with_names -o bashdefault -o default piko
"#;

/// The fish functions that list names. The `complete` lines that call them follow.
const FISH: &str = r"
function __fish_piko_installed
    piko list -q 2>/dev/null
end

function __fish_piko_available
    piko search -rq -- (commandline -ct)'*' 2>/dev/null
end

function __fish_piko_packages
    piko search -q -- (commandline -ct)'*' 2>/dev/null
end

function __fish_piko_repositories
    piko list -rq 2>/dev/null
end

";

/// The zsh functions that list names. They come before the function clap writes, which the
/// script calls at its end.
const ZSH: &str = r#"
_piko_add_names() {
    local -a names
    names=(${(f)"$(piko "$@" 2>/dev/null)"})
    compadd -a names
}

_piko_installed() { _piko_add_names list -q }

# A package to install can be a file too.
_piko_available() { _piko_add_names search -rq -- "$PREFIX*" || _files }

_piko_packages() { _piko_add_names search -q -- "$PREFIX*" }

_piko_repositories() { _piko_add_names list -rq }

"#;

/// Prints the file the command line asks for, if its first argument is [`ARGUMENT`].
pub fn run_if_requested() -> Option<ExitCode> {
    let mut arguments = std::env::args_os().skip(1);
    if arguments.next()? != OsStr::new(ARGUMENT) {
        return None;
    }
    let arguments: Vec<OsString> = arguments.collect();
    let arguments: Vec<&str> = arguments.iter().filter_map(|each| each.to_str()).collect();
    let language = crate::i18n::language();
    let contents = match arguments.as_slice() {
        ["bash"] => Some(completions(Shell::Bash, language)),
        ["fish"] => Some(completions(Shell::Fish, language)),
        ["zsh"] => Some(completions(Shell::Zsh, language)),
        ["pages"] => {
            Some(pages().iter().map(|page| format!("{}\n", name(page))).collect::<String>())
        }
        ["page", wanted] => pages()
            .into_iter()
            .find(|page| name(page) == *wanted)
            .and_then(|page| manual(page).ok()),
        _ => None,
    };
    let Some(contents) = contents else { return Some(ExitCode::FAILURE) };
    let written = std::io::stdout().lock().write_all(contents.as_bytes());
    Some(if written.is_ok() { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

/// The completions of `shell`, with the descriptions in `language`.
fn completions(shell: Shell, language: Language) -> String {
    let command =
        with_visible_aliases(crate::help::localize(Cli::command(), language), &Cli::command());
    let mut marked = marked(command.clone());
    let mut script = Vec::new();
    generate(shell, &mut marked, "piko", &mut script);
    let script = String::from_utf8_lossy(&script).into_owned();
    match shell {
        Shell::Bash => script + &bash(&command),
        Shell::Fish => script + &fish(&command),
        _ => zsh(&script),
    }
}

/// `command` with the visible aliases of `original` on each of its subcommands.
///
/// `crate::help` writes the aliases in the text of a command and hides them from clap, and
/// `clap_complete` completes no hidden alias.
fn with_visible_aliases(mut command: Command, original: &Command) -> Command {
    let names: Vec<String> =
        command.get_subcommands().map(|each| each.get_name().to_owned()).collect();
    for name in names {
        // `mut_subcommand` moves the subcommand to the end, so each one goes through it, the
        // `help` that only a built command has included. The order then stays the same.
        command = command.mut_subcommand(&name, |subcommand| {
            let Some(each) = original.find_subcommand(&name) else { return subcommand };
            let subcommand = subcommand
                .visible_alias(None)
                .aliases(each.get_aliases().map(str::to_owned))
                .visible_aliases(each.get_visible_aliases().map(str::to_owned));
            with_visible_aliases(subcommand, each)
        });
    }
    command
}

/// `command` with the hint of [`NAMED`] on each argument that takes a name.
fn marked(mut command: Command) -> Command {
    let hint = |names: Names| {
        NAMED
            .iter()
            .find(|(each, ..)| *each == names)
            .map_or(ValueHint::Unknown, |(_, hint, ..)| *hint)
    };
    let commands: Vec<String> =
        command.get_subcommands().map(|each| each.get_name().to_owned()).collect();
    for name in commands {
        let positional = names(&name);
        command = command.mut_subcommand(&name, |subcommand| {
            subcommand.mut_args(|arg| {
                if arg.get_long() == Some("repo") {
                    arg.value_hint(hint(Names::Repository))
                } else if arg.is_positional()
                    && let Some(names) = positional
                {
                    arg.value_hint(hint(names))
                } else {
                    arg
                }
            })
        });
    }
    command
}

/// Each spelling of each option of `command` and its subcommands that takes a value.
fn options_with_a_value(command: &Command, found: &mut Vec<String>) {
    for arg in command.get_opts().filter(|arg| arg.get_action().takes_values()) {
        found.extend(arg.get_short().map(|short| format!("-{short}")));
        found.extend(arg.get_long().map(|long| format!("--{long}")));
    }
    for subcommand in command.get_subcommands() {
        options_with_a_value(subcommand, found);
    }
}

fn bash(command: &Command) -> String {
    let mut options = Vec::new();
    options_with_a_value(command, &mut options);
    options.sort();
    options.dedup();
    let mut commands = Vec::new();
    for subcommand in command.get_subcommands() {
        let Some(names) = names(subcommand.get_name()) else { continue };
        let spellings: Vec<&str> =
            std::iter::once(subcommand.get_name()).chain(subcommand.get_all_aliases()).collect();
        commands.push(format!("            {}) kind={} ;;", spellings.join("|"), function(names)));
    }
    BASH.replace("@OPTIONS@", &options.join("|")).replace("@COMMANDS@", &commands.join("\n"))
}

fn fish(command: &Command) -> String {
    let mut script = FISH.to_owned();
    for subcommand in command.get_subcommands() {
        let spellings: Vec<&str> =
            std::iter::once(subcommand.get_name()).chain(subcommand.get_all_aliases()).collect();
        let condition = format!("__fish_piko_using_subcommand {}", spellings.join(" "));
        if let Some(names) = names(subcommand.get_name()) {
            // A package to install can be a file too, so fish completes both.
            let files = if names == Names::Available { "" } else { " -f" };
            script.push_str(&format!(
                "complete -c piko -n \"{condition}\"{files} -a \"(__fish_piko_{})\"\n",
                function(names)
            ));
        }
        if subcommand.get_opts().any(|arg| arg.get_long() == Some("repo")) {
            script.push_str(&format!(
                "complete -c piko -n \"{condition}\" -l repo -r -f -a \"(__fish_piko_{})\"\n",
                function(Names::Repository)
            ));
        }
    }
    script
}

fn zsh(script: &str) -> String {
    let mut script = script.to_owned();
    for (_, _, written, function) in NAMED {
        script = script.replace(&format!(":{written}'"), &format!(":_piko_{function}'"));
    }
    // The first line is `#compdef piko`, which must stay the first.
    let (head, body) = script.split_once('\n').unwrap_or((&script, ""));
    format!("{head}\n{ZSH}{body}")
}

/// The command of each manual page: `piko`, then every command below it.
fn pages() -> Vec<Command> {
    fn collect(command: &Command, found: &mut Vec<Command>) {
        found.push(command.clone());
        for subcommand in command.get_subcommands() {
            collect(subcommand, found);
        }
    }
    let command = Cli::command().disable_help_subcommand(true);
    let mut found = Vec::new();
    collect(&crate::help::rewrite(command, crate::i18n::language()), &mut found);
    found
}

/// The name of the page of `command`: `piko-key-init` for `piko key init`.
fn name(command: &Command) -> &str {
    command.get_display_name().unwrap_or_else(|| command.get_name())
}

/// The manual page of `command`, in roff.
fn manual(command: Command) -> std::io::Result<String> {
    let page = name(&command).to_owned();
    let command = command
        .subcommand_value_name("COMMAND")
        .subcommand_help_heading("COMMANDS")
        .mut_args(|arg| {
            let heading = if arg.is_positional() { "ARGUMENTS" } else { "OPTIONS" };
            arg.help_heading(heading)
        });
    let has_subcommands = command.has_subcommands();
    let man = Man::new(command)
        .section(SECTION)
        .source(format!("piko {}", env!("CARGO_PKG_VERSION")))
        .manual("piko manual");

    let mut contents = Vec::new();
    man.render_title(&mut contents)?;
    man.render_name_section(&mut contents)?;
    man.render_synopsis_section(&mut contents)?;
    man.render_description_section(&mut contents)?;
    if has_subcommands {
        man.render_subcommands_section(&mut contents)?;
    }
    man.render_options_section(&mut contents)?;

    let mut related = Vec::new();
    if let Some((parent, _)) = page.rsplit_once('-').filter(|_| page != "piko") {
        // `piko-check-updates` is a command of `piko`, not of a `check` with subcommands.
        let parent = if parent.starts_with("piko-key") { "piko-key" } else { "piko" };
        related.push(format!("{parent}({SECTION})"));
    }
    related.extend(["pacman(8)", "pacman.conf(5)"].map(str::to_owned));
    let mut roff = Roff::new();
    roff.control("SH", ["SEE ALSO"]);
    roff.text([roman(related.join(", "))]);
    roff.to_writer(&mut contents)?;
    Ok(String::from_utf8_lossy(&contents).lines().map(|line| bold_code(line) + "\n").collect())
}

/// `line` with each text between backquotes in bold, as a manual page shows a name. groff shows
/// a backquote as an opening quotation mark.
fn bold_code(line: &str) -> String {
    let parts: Vec<&str> = line.split('`').collect();
    // An even number of parts is a backquote with no pair.
    if parts.len().is_multiple_of(2) {
        return line.replace('`', "\\(ga");
    }
    let mut bold = String::with_capacity(line.len());
    for (index, part) in parts.into_iter().enumerate() {
        match index {
            0 => {}
            _ if !index.is_multiple_of(2) => bold.push_str("\\fB"),
            _ => bold.push_str("\\fR"),
        }
        bold.push_str(part);
    }
    bold
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use super::*;

    /// Each command [`names`] gives a kind to exists and has a positional argument, and each
    /// script calls the function that lists the names, for an alias too.
    #[test]
    fn each_command_that_takes_a_name_completes_it() {
        let command = Cli::command();
        let bash = completions(Shell::Bash, Language::English);
        let fish = completions(Shell::Fish, Language::English);
        let zsh = completions(Shell::Zsh, Language::English);
        let mut found = 0_usize;
        for subcommand in command.get_subcommands() {
            let Some(names) = names(subcommand.get_name()) else { continue };
            found = found.saturating_add(1);
            assert!(subcommand.get_positionals().next().is_some(), "{}", subcommand.get_name());
            let function = function(names);
            for spelling in subcommand.get_name_and_visible_aliases() {
                let arm = bash.lines().find(|line| {
                    line.trim().split_once(')').is_some_and(|(spellings, kind)| {
                        kind.trim() == format!("kind={function} ;;")
                            && spellings.split('|').any(|each| each == spelling)
                    })
                });
                assert!(arm.is_some(), "bash: {spelling}");
                let called = fish.lines().any(|line| {
                    line.contains(&format!("(__fish_piko_{function})"))
                        && line.split([' ', '"']).any(|word| word == spelling)
                });
                assert!(called, "fish: {spelling}");
                let (_, arguments) = zsh.split_once(&format!("\n({spelling})\n")).unwrap();
                let (arguments, _) = arguments.split_once("&& ret=0").unwrap();
                assert!(arguments.contains(&format!(":_piko_{function}'")), "zsh: {spelling}");
            }
        }
        assert_eq!(found, 11, "a command of `names` does not exist");
        for (_, _, written, _) in NAMED {
            assert!(!zsh.contains(&format!(":{written}")), "{written} is left in the zsh script");
        }
    }

    /// A package installs one bash script for every language. A localized command that loses an
    /// alias fails here too, and the aliases are the same for each shell.
    #[test]
    fn the_bash_script_is_the_same_in_every_language() {
        let english = completions(Shell::Bash, Language::English);
        assert!(english.contains("piko,cu)"), "the script has no alias");
        assert!(english == completions(Shell::Bash, Language::French));
    }

    /// The zsh completion system reads the first line of the file to know the command.
    #[test]
    fn the_zsh_script_starts_with_its_tag() {
        assert!(completions(Shell::Zsh, Language::English).starts_with("#compdef piko\n"));
    }

    /// Each command has a page, and a page names the pages it is related to.
    #[test]
    fn each_command_has_a_page() {
        let pages = pages();
        let names: Vec<&str> = pages.iter().map(name).collect();
        for expected in ["piko", "piko-check-updates", "piko-key", "piko-key-list-keys"] {
            assert!(names.contains(&expected), "{expected}: {names:?}");
        }
        assert!(!names.iter().any(|name| name.ends_with("-help")), "{names:?}");
        let page = |wanted: &str| {
            manual(pages.iter().find(|page| name(page) == wanted).unwrap().clone()).unwrap()
        };
        for (wanted, parent) in
            [("piko-check-updates", "piko(8)"), ("piko-key-init", "piko\\-key(8)")]
        {
            let related = page(wanted);
            let (_, related) = related.split_once(".SH \"SEE ALSO\"\n").unwrap();
            assert!(related.starts_with(parent), "{wanted}: {related}");
        }
        for heading in ["NAME", "SYNOPSIS", "DESCRIPTION", "ARGUMENTS", "OPTIONS"] {
            let install = page("piko-install");
            let count = install.lines().filter(|line| {
                line.strip_prefix(".SH ").is_some_and(|title| title.trim_matches('"') == heading)
            });
            assert_eq!(count.count(), 1, "{heading}: {install}");
        }
    }

    #[test]
    fn a_text_between_backquotes_is_bold() {
        assert_eq!(bold_code("a `b` and `c`"), "a \\fBb\\fR and \\fBc\\fR");
        assert_eq!(bold_code("a ` b"), "a \\(ga b");
        assert_eq!(bold_code("a"), "a");
    }
}
