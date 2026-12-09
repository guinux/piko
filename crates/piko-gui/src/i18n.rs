//! The messages of the window, and the one catalog every message is rendered with.
//!
//! The catalog holds the library messages (`piko_i18n`) and the messages of
//! `locales/*/gui.ftl`, in the language the environment selects ([`Language::from_env`]). It
//! wraps each value in Unicode isolation marks ([`Placeables::Isolated`]), so a value written
//! right to left cannot reorder the sentence around it.
//!
//! A call site names a message with [`tr!`].

use std::sync::OnceLock;

use piko_i18n::{Catalog, Language, Localize, Message, Placeables};

/// The messages of this crate, in every language.
const SOURCES: &[(Language, &str)] = &[
    (Language::English, include_str!("../locales/en/gui.ftl")),
    (Language::French, include_str!("../locales/fr/gui.ftl")),
];

/// The catalog of this process, built on first use.
static CATALOG: OnceLock<Catalog> = OnceLock::new();

/// A catalog in `language`: the library messages, then this crate's.
fn build(language: Language) -> Catalog {
    SOURCES.iter().fold(Catalog::new(language, Placeables::Isolated), |catalog, (each, source)| {
        catalog.with(*each, source)
    })
}

/// The language of this process.
///
/// A unit test compares text with English, whatever the locale of the machine that runs it.
fn language() -> Language {
    if cfg!(test) { Language::English } else { Language::from_env() }
}

/// The catalog of this process.
fn catalog() -> &'static Catalog {
    CATALOG.get_or_init(|| build(language()))
}

/// `message`, in the language of this process.
pub(crate) fn render(message: &Message) -> String {
    catalog().format(message)
}

/// The message of `value`, in the language of this process.
pub(crate) fn localized(value: &impl Localize) -> String {
    render(&value.message())
}

/// `bytes` in a binary unit, in the language of this process: `5.04 MiB` in English.
pub(crate) fn size(bytes: u64) -> String {
    catalog().size(bytes)
}

/// Renders the message `id` of `locales/*/gui.ftl`, with a value for each of its variables.
///
/// A value is anything `piko_i18n::Arg` converts from: a `&str` or a `String` is quoted as it
/// is, and a `usize` or a `u64` is a count, which selects a plural form.
///
/// The unit tests read every call in this crate and check that the identifier exists and that
/// the call names exactly the variables the English message uses.
macro_rules! tr {
    ($id:literal $(, $name:ident = $value:expr)* $(,)?) => {
        $crate::i18n::render(&::piko_i18n::Message::new($id) $(.arg(stringify!($name), $value))*)
    };
}

pub(crate) use tr;

#[cfg(test)]
#[expect(
    clippy::panic,
    clippy::unwrap_used,
    reason = "a failing assertion in a test should abort it loudly"
)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;

    use super::*;

    fn english() -> &'static str {
        let english = SOURCES.iter().find(|(each, _)| *each == Language::English);
        let Some((_, english)) = english else { panic!("no English source") };
        english
    }

    #[test]
    fn every_translation_agrees_with_english() {
        assert_eq!(piko_i18n::audit::check(english()), []);
        for (language, source) in SOURCES.iter().filter(|(each, _)| *each != Language::English) {
            assert_eq!(piko_i18n::audit::compare(english(), source), [], "{language:?}");
        }
    }

    fn sources(dir: &Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                sources(&path, found);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                // The calls a test module makes are not the messages the window shows.
                let text = std::fs::read_to_string(&path).unwrap();
                found.push(text.split("#[cfg(test)]").next().unwrap_or_default().to_owned());
            }
        }
    }

    /// Every `tr!` call of this crate, by identifier.
    fn every_call() -> BTreeMap<String, Vec<BTreeSet<String>>> {
        let mut files = Vec::new();
        sources(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut files);
        let mut by_id: BTreeMap<String, Vec<BTreeSet<String>>> = BTreeMap::new();
        for file in &files {
            for (id, names) in piko_i18n::audit::calls(file, &["tr"]) {
                by_id.entry(id).or_default().push(names);
            }
        }
        by_id
    }

    #[test]
    fn every_call_names_a_message_and_its_variables() {
        let messages = piko_i18n::audit::variables(english());
        let calls = every_call();
        assert!(calls.len() > 40, "the scan found only {} messages", calls.len());
        for (id, uses) in &calls {
            let Some(expected) = messages.get(id) else { panic!("{id} is not in gui.ftl") };
            for names in uses {
                assert_eq!(names, expected, "a call of {id} names other variables");
            }
        }
        for id in messages.keys() {
            assert!(calls.contains_key(id), "{id} is in gui.ftl, and nothing uses it");
        }
    }

    #[test]
    fn a_count_selects_the_plural_form() {
        // The isolation marks around the count are part of the text.
        let plain = |catalog: &Catalog, count: usize| {
            let message = Message::new("gui-search-count").arg("count", count);
            catalog.format(&message).replace(['\u{2068}', '\u{2069}'], "")
        };
        let french = build(Language::French);
        assert_eq!(plain(&french, 1), "1 résultat");
        assert_eq!(plain(&french, 3), "3 résultats");
        assert_eq!(plain(&build(Language::English), 1), "1 result");
    }
}
