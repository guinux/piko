//! A terminal client of the piko service, to try a transaction by hand.
//!
//! ```text
//! cargo run -p piko-dbus --example client -- remove nano
//! cargo run -p piko-dbus --example client -- install tree --yes
//! cargo run -p piko-dbus --example client -- remove nano --cancel
//! cargo run -p piko-dbus --example client -- install-files ./tree-2.2.1-1-x86_64.pkg.tar.zst
//! cargo run -p piko-dbus --example client -- upgrade --option refresh
//! cargo run -p piko-dbus --example client -- refresh
//! ```
//!
//! It calls the method, subscribes to the transaction's signals, calls `Start`, and prints each
//! signal. It asks each `Question` on the terminal, and asks before `Commit`. `--yes` commits
//! without asking, and `--cancel` calls `Cancel` instead of `Commit`. `--option <key>` sets one
//! of `piko_dbus::option` to true. Messages are rendered in the language of the locale.
//!
//! It is an example of the interface, not a frontend: it holds no logic of its own.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::pin::Pin;
use std::process::ExitCode;

use piko_dbus::{ManagerProxy, TransactionProxy, WireMessage, decode_message};
use piko_i18n::{Catalog, Language, Placeables};
use zbus::export::futures_core::Stream;
use zbus::message::Type;
use zbus::{MatchRule, MessageStream, OwnedObjectPath, Variant};

type Failure = Box<dyn std::error::Error>;

/// What the command line asks for.
struct Request {
    method: String,
    targets: Vec<String>,
    options: Vec<String>,
    yes: bool,
    cancel: bool,
}

fn main() -> ExitCode {
    let Some(request) = parse(std::env::args().skip(1)) else {
        eprintln!(
            "usage: client install|remove|install-files|upgrade|refresh [<target>...] \
             [--option <key>]... [--yes|--cancel]"
        );
        return ExitCode::FAILURE;
    };
    match zbus::block_on(run(&request)) {
        Ok(outcome) if outcome == piko_dbus::outcome::COMMITTED => ExitCode::SUCCESS,
        Ok(outcome) if outcome == piko_dbus::outcome::NOTHING_TO_DO => ExitCode::SUCCESS,
        Ok(_) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("client: {error}");
            ExitCode::FAILURE
        }
    }
}

fn parse(mut arguments: impl Iterator<Item = String>) -> Option<Request> {
    let method = arguments.next()?;
    let mut request =
        Request { method, targets: Vec::new(), options: Vec::new(), yes: false, cancel: false };
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--yes" => request.yes = true,
            "--cancel" => request.cancel = true,
            "--option" => request.options.push(arguments.next()?),
            _ => request.targets.push(argument),
        }
    }
    Some(request)
}

/// Calls the method `request` names, and returns the transaction's path.
async fn call(manager: &ManagerProxy<'_>, request: &Request) -> Result<OwnedObjectPath, Failure> {
    let targets: Vec<&str> = request.targets.iter().map(String::as_str).collect();
    let options: HashMap<&str, Variant<'_>> =
        request.options.iter().map(|key| (key.as_str(), Variant::from(true))).collect();
    let path = match request.method.as_str() {
        "install" => manager.install(&targets, options).await?,
        "remove" => manager.remove(&targets, options).await?,
        "upgrade" => manager.upgrade(options).await?,
        "refresh" => manager.refresh(options).await?,
        "install-files" => {
            // The client opens each file, with its own rights, and passes the descriptor.
            let mut files = Vec::new();
            for target in &targets {
                let file = std::fs::File::open(target)?;
                files.push(zbus::Fd::from(std::os::fd::OwnedFd::from(file)));
            }
            manager.install_files(&files, options).await?
        }
        other => return Err(format!("unknown method {other}").into()),
    };
    Ok(path)
}

/// Runs one transaction, and returns its outcome.
async fn run(request: &Request) -> Result<String, Failure> {
    let catalog = Catalog::new(Language::from_env(), Placeables::Plain);
    let connection = zbus::Connection::system().await?;
    let manager = ManagerProxy::new(&connection).await?;
    let path = call(&manager, request).await?;
    println!("transaction {}", path.as_str());

    // Subscribed before `Start`, so no signal is missed.
    let rule = MatchRule::builder()
        .msg_type(Type::Signal)
        .interface(piko_dbus::TRANSACTION_INTERFACE)
        .path(path.as_str())
        .build()?;
    let mut signals = MessageStream::for_match_rule(rule, &connection, None).await?;
    let transaction = TransactionProxy::builder(&connection).path(path.clone()).build().await?;
    transaction.start().await?;

    loop {
        let Some(message) =
            std::future::poll_fn(|context| Pin::new(&mut signals).poll_next(context)).await
        else {
            return Err("the connection closed".into());
        };
        let message = message?;
        let header = message.header();
        let Some(member) = header.member() else { continue };
        let body = message.body();
        match member.as_str() {
            "Question" => {
                let (id, kind, subject, choices, defaults): (
                    u32,
                    String,
                    String,
                    Vec<String>,
                    Vec<u32>,
                ) = body.deserialize()?;
                println!("question {id} ({kind}): {subject}");
                for (index, choice) in choices.iter().enumerate() {
                    println!("  {index}) {choice}");
                }
                let line = ask(&format!("indices, blank for {defaults:?}: "))?;
                let answer: Vec<u32> = if line.trim().is_empty() {
                    defaults
                } else {
                    line.split(|c: char| c == ',' || c.is_whitespace())
                        .filter_map(|part| part.parse().ok())
                        .collect()
                };
                transaction.answer(id, &answer).await?;
            }
            "Notice" => {
                let (level, wire): (String, WireMessage) = body.deserialize()?;
                println!("{level}: {}", catalog.format(&decode_message(&wire)?));
            }
            "Planned" => {
                let (steps, held, size): (Vec<(String, String, String)>, Vec<String>, u64) =
                    body.deserialize()?;
                for (action, name, version) in &steps {
                    println!("  {action} {name} {version}");
                }
                println!("download: {}", catalog.size(size));
                if !held.is_empty() {
                    println!("HoldPkg covers: {}", held.join(", "));
                }
                if request.cancel {
                    transaction.cancel().await?;
                } else if request.yes || ask("proceed? [y/N] ")?.trim() == "y" {
                    transaction.commit().await?;
                } else {
                    transaction.cancel().await?;
                }
            }
            "Progress" => {
                let (phase, subject, done, total): (String, String, u64, u64) =
                    body.deserialize()?;
                println!("{phase} {subject} {done}/{total}");
            }
            "ScriptletOutput" => {
                let (package, kind, succeeded, lines): (String, String, bool, Vec<String>) =
                    body.deserialize()?;
                println!("{package} {kind} (succeeded: {succeeded})");
                for line in lines {
                    println!("  | {line}");
                }
            }
            "DatabaseRefreshed" => {
                let (file, result): (String, String) = body.deserialize()?;
                println!("{file}: {result}");
            }
            "Finished" => {
                let outcome: String = body.deserialize()?;
                println!("finished: {outcome}");
                return Ok(outcome);
            }
            _ => {}
        }
    }
}

/// Prints `prompt` and reads one line from the terminal.
fn ask(prompt: &str) -> Result<String, Failure> {
    print!("{prompt}");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(line)
}
