//! The directory of the translations, and the system files that hold a copy of some.
//!
//! `locales/<tag>/` holds every text of piko in one language. Each crate compiles in the files it
//! needs, and checks them against its code. These tests hold what no crate owns:
//!
//! - a directory for each language, with the same files as English;
//! - `system.ftl`, whose text is copied into the polkit policy and the desktop file, because the
//!   programs that show it read no catalog of piko.
//!
//! `just translations` writes the copies: it runs these tests with [`WRITE`] set.

#![expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a failing assertion in a test should abort it loudly"
)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use piko_i18n::{Catalog, Language, Message, Placeables, audit};

/// The variable that makes the test write the system files, rather than compare them.
const WRITE: &str = "PIKO_WRITE_TRANSLATIONS";

/// The polkit policy of the service.
const POLICY: &str = "crates/piko-daemon/data/org.manjaro.Piko1.policy";

/// The desktop file of the graphical frontend.
const DESKTOP: &str = "crates/piko-gui/data/org.manjaro.Piko.desktop";

/// The keys of [`DESKTOP`] that are translated, each with its message.
const DESKTOP_KEYS: [(&str, &str); 3] = [
    ("GenericName", "desktop-generic-name"),
    ("Comment", "desktop-comment"),
    ("Keywords", "desktop-keywords"),
];

/// The repository root.
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

fn read(relative: &str) -> String {
    std::fs::read_to_string(root().join(relative)).unwrap()
}

/// The names in the directory `relative`.
fn names(relative: &str) -> BTreeSet<String> {
    std::fs::read_dir(root().join(relative))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect()
}

/// The messages of `system.ftl`, and which of them the system files used.
struct System {
    catalogs: Vec<(Language, Catalog)>,
    messages: BTreeSet<String>,
    used: BTreeSet<String>,
}

impl System {
    fn open() -> Self {
        let source = |language: Language| read(&format!("locales/{}/system.ftl", language.tag()));
        let english = source(Language::English);
        assert_eq!(audit::check(&english), []);
        let catalogs = Language::ALL
            .iter()
            .map(|language| {
                let text = source(*language);
                assert_eq!(audit::compare(&english, &text), [], "{language:?}");
                (*language, Catalog::new(*language, Placeables::Plain).with(*language, &text))
            })
            .collect();
        let messages = audit::variables(&english).into_keys().collect();
        Self { catalogs, messages, used: BTreeSet::new() }
    }

    /// The text of `id` in each language, English first with no tag.
    fn texts(&mut self, id: &str) -> Vec<(Option<&'static str>, String)> {
        assert!(self.messages.contains(id), "locales/en/system.ftl has no message {id}");
        self.used.insert(id.to_owned());
        self.catalogs
            .iter()
            .map(|(language, catalog)| {
                let tag = (*language != Language::English).then(|| language.tag());
                let text = catalog.format(&Message::new(id.to_owned()));
                assert!(!text.contains('\n'), "{id} holds a line break in {language:?}");
                (tag, text)
            })
            .collect()
    }
}

/// `policy`, with the descriptions and the messages of each action from `system`.
fn policy(policy: &str, system: &mut System) -> String {
    let mut written = String::new();
    let mut action = None;
    for line in policy.lines() {
        let text = line.trim_start();
        if let Some(rest) = text.strip_prefix("<action id=\"org.manjaro.Piko1.") {
            action = Some(rest.split('"').next().unwrap().to_owned());
        }
        let element =
            ["description", "message"].into_iter().find(|e| text.starts_with(&format!("<{e}")));
        match element {
            // The other languages are written after the English line.
            Some(element) if text.starts_with(&format!("<{element} xml:lang=")) => {}
            Some(element) => {
                let id = format!("polkit-{}-{element}", action.as_deref().unwrap());
                for (tag, text) in system.texts(&id) {
                    let text = text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
                    let lang = tag.map(|tag| format!(" xml:lang=\"{tag}\"")).unwrap_or_default();
                    written.push_str(&format!("    <{element}{lang}>{text}</{element}>\n"));
                }
            }
            None => {
                written.push_str(line);
                written.push('\n');
            }
        }
    }
    written
}

/// `desktop`, with its translated keys from `system`.
fn desktop(desktop: &str, system: &mut System) -> String {
    let mut written = String::new();
    for line in desktop.lines() {
        let key = line.split('=').next().unwrap();
        let name = key.split('[').next().unwrap();
        match DESKTOP_KEYS.iter().find(|(each, _)| *each == name) {
            // The other languages are written after the English line.
            Some(_) if key != name => {}
            Some((_, id)) => {
                for (tag, text) in system.texts(id) {
                    let lang = tag.map(|tag| format!("[{tag}]")).unwrap_or_default();
                    written.push_str(&format!("{name}{lang}={text}\n"));
                }
            }
            None => {
                written.push_str(line);
                written.push('\n');
            }
        }
    }
    written
}

/// Each language has a directory, and each directory has the files of the English one. A language
/// with a directory that the code does not name would be translated for nobody.
#[test]
fn every_language_has_the_same_files() {
    let mut directories = names("locales");
    assert!(directories.remove("README.md"), "the guide for translators is gone");
    let tags: BTreeSet<String> =
        Language::ALL.iter().map(|language| language.tag().to_owned()).collect();
    assert_eq!(directories, tags, "the directories of locales/, and the languages of the code");
    let english = names("locales/en");
    for tag in &tags {
        assert_eq!(names(&format!("locales/{tag}")), english, "locales/{tag}");
    }
}

/// The system files hold the text of `system.ftl` in each language, and use each message of it.
#[test]
fn the_system_files_hold_their_translations() {
    let mut system = System::open();
    let expected = [
        (POLICY, policy(&read(POLICY), &mut system)),
        (DESKTOP, desktop(&read(DESKTOP), &mut system)),
    ];
    assert_eq!(system.used, system.messages, "the messages used, and those of system.ftl");
    for (file, expected) in expected {
        if std::env::var_os(WRITE).is_some() {
            std::fs::write(root().join(file), expected).unwrap();
        } else if read(file) != expected {
            panic!("{file} does not hold the text of system.ftl: run `just translations`");
        }
    }
}

/// A text that changed and a language that was added reach the files, and a language that was
/// removed leaves them. The rest of each file stays.
#[test]
fn a_system_file_takes_the_text_of_each_language() {
    let mut system = System::open();
    let action = "  <action id=\"org.manjaro.Piko1.remove\">\n";
    let old = format!(
        "{action}    <description>Old</description>\n    <message>Old</message>\n    \
         <message xml:lang=\"xx\">Old</message>\n  </action>\n"
    );
    let written = policy(&old, &mut system);
    assert!(written.starts_with(action) && written.ends_with("  </action>\n"), "{written}");
    assert!(!written.contains("Old") && !written.contains("xx"), "{written}");
    for (tag, text) in system.texts("polkit-remove-message") {
        let lang = tag.map(|tag| format!(" xml:lang=\"{tag}\"")).unwrap_or_default();
        assert!(written.contains(&format!("    <message{lang}>{text}</message>\n")), "{written}");
    }

    let written = desktop("Name=piko\nComment=Old\nComment[xx]=Old\n", &mut system);
    assert!(written.starts_with("Name=piko\nComment="), "{written}");
    assert!(!written.contains("Old") && !written.contains("xx"), "{written}");
    for (tag, text) in system.texts("desktop-comment") {
        let lang = tag.map(|tag| format!("[{tag}]")).unwrap_or_default();
        assert!(written.contains(&format!("\nComment{lang}={text}\n")), "{written}");
    }
}
