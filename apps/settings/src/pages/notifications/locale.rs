//! The Notifications page's own words. App labels and the desktop's error
//! detail stay opaque: they are shown beside these, never looked up here.

use seeddesk_app_services::regional;
use seeddesk_locale::messages::Catalog;

pub(super) static WORDS: Catalog = Catalog::new(
    "settings-notifications",
    include_str!("notifications-en.json"),
    include_str!("notifications-de.json"),
)
.with_translations(&[
    (
        "fr",
        seeddesk_app_services::regional::shared_translation!(include_str!("notifications-fr.json")),
    ),
    (
        "es",
        seeddesk_app_services::regional::shared_translation!(include_str!("notifications-es.json")),
    ),
    (
        "pt_BR",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "notifications-pt_BR.json"
        )),
    ),
    (
        "it",
        seeddesk_app_services::regional::shared_translation!(include_str!("notifications-it.json")),
    ),
    (
        "nl",
        seeddesk_app_services::regional::shared_translation!(include_str!("notifications-nl.json")),
    ),
    (
        "pl",
        seeddesk_app_services::regional::shared_translation!(include_str!("notifications-pl.json")),
    ),
    (
        "ru",
        seeddesk_app_services::regional::shared_translation!(include_str!("notifications-ru.json")),
    ),
    (
        "uk",
        seeddesk_app_services::regional::shared_translation!(include_str!("notifications-uk.json")),
    ),
    (
        "tr",
        seeddesk_app_services::regional::shared_translation!(include_str!("notifications-tr.json")),
    ),
    (
        "zh_CN",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "notifications-zh_CN.json"
        )),
    ),
    (
        "ko",
        seeddesk_app_services::regional::shared_translation!(include_str!("notifications-ko.json")),
    ),
    (
        "ja",
        seeddesk_app_services::regional::shared_translation!(include_str!("notifications-ja.json")),
    ),
]);

pub(super) fn text(key: &'static str) -> &'static str {
    regional::text(&WORDS, key)
}

pub(super) fn format(key: &str, arguments: &[(&str, &str)]) -> String {
    regional::format_message(&WORDS, key, arguments, None)
        .expect("validated notification page message")
}

pub(super) fn plural(key: &str, count: u64, arguments: &[(&str, &str)]) -> String {
    regional::plural_message(&WORDS, key, count, arguments)
        .expect("validated notification page plural")
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_english_and_german_words_match() {
        super::WORDS.validate().unwrap();
    }
}
