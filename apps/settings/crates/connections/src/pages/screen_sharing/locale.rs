//! Localized UI strings for the Screen sharing page; program paths, display names, and desktop
//! error details remain opaque.

use seeddesk_app_services::regional;
use seeddesk_locale::messages::Catalog;

pub(super) static WORDS: Catalog = Catalog::new(
    "settings-screen-sharing",
    include_str!("screen-sharing-en.json"),
    include_str!("screen-sharing-de.json"),
)
.with_translations(&[
    (
        "fr",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "screen-sharing-fr.json"
        )),
    ),
    (
        "es",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "screen-sharing-es.json"
        )),
    ),
    (
        "pt_BR",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "screen-sharing-pt_BR.json"
        )),
    ),
    (
        "it",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "screen-sharing-it.json"
        )),
    ),
    (
        "nl",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "screen-sharing-nl.json"
        )),
    ),
    (
        "pl",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "screen-sharing-pl.json"
        )),
    ),
    (
        "ru",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "screen-sharing-ru.json"
        )),
    ),
    (
        "uk",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "screen-sharing-uk.json"
        )),
    ),
    (
        "tr",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "screen-sharing-tr.json"
        )),
    ),
    (
        "zh_CN",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "screen-sharing-zh_CN.json"
        )),
    ),
    (
        "ko",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "screen-sharing-ko.json"
        )),
    ),
    (
        "ja",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "screen-sharing-ja.json"
        )),
    ),
]);

pub(super) fn text(key: &'static str) -> &'static str {
    regional::text(&WORDS, key)
}

pub(super) fn format(key: &str, arguments: &[(&str, &str)]) -> String {
    regional::format_message(&WORDS, key, arguments, None)
        .expect("validated screen sharing page message")
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_english_and_german_words_match() {
        super::WORDS.validate().unwrap();
    }
}
