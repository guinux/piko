//! The messages of the icon, its menu and the notification, in the language of the session.
//!
//! A panel shows these texts as they are, so the values carry no isolation marks. The log of
//! the program is in English, as the log of every service is.

use std::sync::OnceLock;

use piko_i18n::{Catalog, Language, Message, Placeables};

/// The messages of this crate, in every language.
const SOURCES: &[(Language, &str)] = &[
    (Language::English, include_str!("../locales/en/updates.ftl")),
    (Language::French, include_str!("../locales/fr/updates.ftl")),
];

/// The catalog of this process, built on first use.
static CATALOG: OnceLock<Catalog> = OnceLock::new();

/// A catalog in `language`.
fn build(language: Language) -> Catalog {
    SOURCES.iter().fold(Catalog::new(language, Placeables::Plain), |catalog, (each, source)| {
        catalog.with(*each, source)
    })
}

/// `message`, in the language of this process. A unit test compares text with English, whatever
/// the locale of the machine that runs it.
pub(crate) fn render(message: &Message) -> String {
    let language = || if cfg!(test) { Language::English } else { Language::from_env() };
    CATALOG.get_or_init(|| build(language())).format(message)
}

/// Renders the message `id` of `locales/*/updates.ftl`, with a value for each of its variables.
macro_rules! tr {
    ($id:literal $(, $name:ident = $value:expr)* $(,)?) => {
        $crate::i18n::render(&::piko_i18n::Message::new($id) $(.arg(stringify!($name), $value))*)
    };
}

pub(crate) use tr;

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "a failing assertion in a test should abort it loudly")]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn every_translation_agrees_with_english() {
        let (_, english) = SOURCES.first().unwrap();
        assert_eq!(piko_i18n::audit::check(english), []);
        for (language, source) in SOURCES {
            assert_eq!(piko_i18n::audit::compare(english, source), [], "{language:?}");
        }
    }

    #[test]
    fn every_call_names_a_message_and_its_variables() {
        let (_, english) = SOURCES.first().unwrap();
        let messages = piko_i18n::audit::variables(english);
        let mut used = BTreeSet::new();
        for source in [
            include_str!("icon.rs"),
            include_str!("menu.rs"),
            include_str!("notification.rs"),
            include_str!("popup.rs"),
        ] {
            let code = source.split("#[cfg(test)]").next().unwrap();
            for (id, names) in piko_i18n::audit::calls(code, &["tr"]) {
                assert_eq!(messages.get(&id), Some(&names), "{id}");
                used.insert(id);
            }
        }
        assert_eq!(used.iter().collect::<Vec<_>>(), messages.keys().collect::<Vec<_>>());
    }
}
