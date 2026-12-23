//! Explorer-owned interface text. Opaque names, paths and service details are arguments.
use crate::regional::{self, Catalog, OwnedMessage};
pub use seeddesk_locale::messages::MessagePart;

pub static CATALOG: Catalog = Catalog::new(
    "file-explorer",
    include_str!("explorer_en.json"),
    include_str!("explorer_de.json"),
)
.with_translations(&[
    (
        "fr",
        seeddesk_locale::shared_translation!(include_str!("explorer_fr.json")),
    ),
    (
        "es",
        seeddesk_locale::shared_translation!(include_str!("explorer_es.json")),
    ),
    (
        "pt_BR",
        seeddesk_locale::shared_translation!(include_str!("explorer_pt_BR.json")),
    ),
    (
        "it",
        seeddesk_locale::shared_translation!(include_str!("explorer_it.json")),
    ),
    (
        "nl",
        seeddesk_locale::shared_translation!(include_str!("explorer_nl.json")),
    ),
    (
        "pl",
        seeddesk_locale::shared_translation!(include_str!("explorer_pl.json")),
    ),
    (
        "ru",
        seeddesk_locale::shared_translation!(include_str!("explorer_ru.json")),
    ),
    (
        "uk",
        seeddesk_locale::shared_translation!(include_str!("explorer_uk.json")),
    ),
    (
        "tr",
        seeddesk_locale::shared_translation!(include_str!("explorer_tr.json")),
    ),
    (
        "zh_CN",
        seeddesk_locale::shared_translation!(include_str!("explorer_zh_CN.json")),
    ),
    (
        "ko",
        seeddesk_locale::shared_translation!(include_str!("explorer_ko.json")),
    ),
    (
        "ja",
        seeddesk_locale::shared_translation!(include_str!("explorer_ja.json")),
    ),
]);

pub fn text(key: &str) -> &'static str {
    regional::text(&CATALOG, key)
}
fn checked_texts(key: &str, arguments: &[(&str, &str)], count: Option<u64>) -> [String; 2] {
    [regional::Language::English, regional::Language::German].map(|language| {
        CATALOG
            .format(language, key, arguments, count)
            .unwrap_or_else(|_| panic!("invalid Explorer message {}:{key}", CATALOG.component()))
    })
}
/// The current language's text, after checking the complete English and
/// German messages. An added language's missing message is the English one.
fn current_text(key: &str, arguments: &[(&str, &str)], count: Option<u64>) -> String {
    let [english, german] = checked_texts(key, arguments, count);
    match regional::preferences().language {
        regional::Language::English => english,
        regional::Language::German => german,
        added => CATALOG
            .format(added, key, arguments, count)
            .unwrap_or(english),
    }
}
pub fn format(key: &str, arguments: &[(&str, &str)]) -> String {
    current_text(key, arguments, None)
}
/// Check the explicit template contract independently of the caller's opaque values.
/// These templates use up to three external values once, with short fixed wording.
fn admitted(key: &str, arguments: &[(&str, &str)], count: Option<u64>) -> bool {
    let empty = arguments
        .iter()
        .map(|(name, _)| (*name, ""))
        .collect::<Vec<_>>();
    let _ = checked_texts(key, &empty, count);
    arguments.iter().all(|(_, value)| value.len() <= 4096)
        && arguments
            .iter()
            .map(|(_, value)| value.len())
            .sum::<usize>()
            <= 12288
}
/// A producer supplies the exact opaque details for its complete oversized-data heading.
pub fn format_or_detail(
    key: &str,
    arguments: &[(&str, &str)],
    fallback: &str,
    detail: String,
) -> String {
    if admitted(key, arguments, None) {
        current_text(key, arguments, None)
    } else {
        format!("{}\n{}", current_text(fallback, &[], None), detail)
    }
}
fn presented(
    key: &'static str,
    arguments: &[(&str, &str)],
    count: Option<u64>,
    fallback: &'static str,
    detail: String,
) -> Presented {
    if admitted(key, arguments, count) {
        // Validate both languages before retaining any opaque arguments.
        let text = current_text(key, arguments, count);
        Presented {
            text,
            message: Some(OwnedMessage::new(&CATALOG, key, arguments, count)),
            detail: None,
            parts: Vec::new(),
        }
    } else {
        let _ = checked_texts(fallback, &[], None);
        Presented::with_detail(owned(fallback, &[]), detail)
    }
}
pub fn format_presented(
    key: &'static str,
    arguments: &[(&str, &str)],
    fallback: &'static str,
    detail: String,
) -> Presented {
    presented(key, arguments, None, fallback, detail)
}
pub fn counted_presented(
    key: &'static str,
    count: usize,
    arguments: &[(&str, &str)],
    fallback: &'static str,
    detail: String,
) -> Presented {
    let count_text = regional::integer(count);
    let mut arguments = arguments.to_vec();
    arguments.push(("count", &count_text));
    presented(key, &arguments, Some(count as u64), fallback, detail)
}
pub fn target_presented(
    name_key: &'static str,
    count_key: &'static str,
    names: &[String],
    arguments: &[(&str, &str)],
    fallback: &'static str,
    detail: String,
) -> Presented {
    if let [name] = names {
        let mut arguments = arguments.to_vec();
        arguments.push(("name", name));
        format_presented(name_key, &arguments, fallback, detail)
    } else {
        counted_presented(count_key, names.len(), arguments, fallback, detail)
    }
}
/// Add complete operation guidance, independently rendered from every reason.
pub fn contextual(heading: OwnedMessage, reason: Presented) -> Presented {
    Presented::from_parts(
        std::iter::once(MessagePart::Owned {
            message: heading,
            detail: String::new(),
        })
        .chain(reason.into_parts())
        .collect(),
    )
}
/// Join explicit reports without recursive message arguments or aggregate template limits.
pub fn combine(first: Presented, next: Presented) -> Presented {
    Presented::from_parts(
        first
            .into_parts()
            .into_iter()
            .chain(next.into_parts())
            .collect(),
    )
}
pub fn plural(key: &str, count: usize, arguments: &[(&str, &str)]) -> String {
    regional::plural_message(&CATALOG, key, count as u64, arguments)
        .expect("validated Explorer plural arguments")
}

/// Put arbitrary display data beside an explicit owned heading, outside template limits.
pub fn detail(key: &str, detail: impl std::fmt::Display) -> String {
    format!("{}\n{}", text(key), detail)
}

pub fn items(count: usize) -> String {
    plural("items", count, &[("count", &regional::integer(count))])
}
pub fn owned(key: &'static str, arguments: &[(&str, &str)]) -> OwnedMessage {
    OwnedMessage::new(&CATALOG, key, arguments, None)
}
pub fn render(message: &OwnedMessage) -> String {
    regional::render_message(message).expect("validated Explorer retained message")
}

pub use seeddesk_app_services::presented::Presented;

pub fn counted(key: &'static str, count: usize, arguments: &[(&str, &str)]) -> OwnedMessage {
    let count_text = regional::integer(count);
    let mut arguments = arguments.to_vec();
    arguments.push(("count", &count_text));
    OwnedMessage::new(&CATALOG, key, &arguments, Some(count as u64))
}
pub fn target_message(
    name_key: &'static str,
    count_key: &'static str,
    names: &[String],
    arguments: &[(&str, &str)],
) -> OwnedMessage {
    if let [name] = names {
        let mut arguments = arguments.to_vec();
        arguments.push(("name", name));
        owned(name_key, &arguments)
    } else {
        counted(count_key, names.len(), arguments)
    }
}

#[cfg(test)]
mod tests {
    /// File Explorer is complete in every language SeedDesk offers: a message one of them lacks
    /// would be shown in English.
    #[test]
    fn every_message_is_translated_into_every_language() {
        let english = include_str!("explorer_en.json");
        for (language, translation) in [
            ("de", include_str!("explorer_de.json")),
            ("fr", include_str!("explorer_fr.json")),
            ("es", include_str!("explorer_es.json")),
            ("pt_BR", include_str!("explorer_pt_BR.json")),
            ("it", include_str!("explorer_it.json")),
            ("nl", include_str!("explorer_nl.json")),
            ("pl", include_str!("explorer_pl.json")),
            ("ru", include_str!("explorer_ru.json")),
            ("uk", include_str!("explorer_uk.json")),
            ("tr", include_str!("explorer_tr.json")),
            ("zh_CN", include_str!("explorer_zh_CN.json")),
            ("ko", include_str!("explorer_ko.json")),
            ("ja", include_str!("explorer_ja.json")),
        ] {
            assert_eq!(
                seeddesk_locale::messages::untranslated(english, translation).unwrap(),
                Vec::<String>::new(),
                "missing in {language}; see scripts/localization_catalogs.py --pending {language}"
            );
        }
        assert_eq!(super::regional::Language::ALL.len(), 14);
    }
}
