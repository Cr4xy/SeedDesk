//! Complete leaf catalogs; identifiers and serialized settings stay neutral.
use seeddesk_locale::{messages::Catalog, Language};
static CATALOG: Catalog = Catalog::new(
    "settings-tablet",
    include_str!("en.json"),
    include_str!("de.json"),
)
.with_translations(&[
    (
        "fr",
        seeddesk_app_services::regional::shared_translation!(include_str!("fr.json")),
    ),
    (
        "es",
        seeddesk_app_services::regional::shared_translation!(include_str!("es.json")),
    ),
    (
        "pt_BR",
        seeddesk_app_services::regional::shared_translation!(include_str!("pt_BR.json")),
    ),
    (
        "it",
        seeddesk_app_services::regional::shared_translation!(include_str!("it.json")),
    ),
    (
        "nl",
        seeddesk_app_services::regional::shared_translation!(include_str!("nl.json")),
    ),
    (
        "pl",
        seeddesk_app_services::regional::shared_translation!(include_str!("pl.json")),
    ),
    (
        "ru",
        seeddesk_app_services::regional::shared_translation!(include_str!("ru.json")),
    ),
    (
        "uk",
        seeddesk_app_services::regional::shared_translation!(include_str!("uk.json")),
    ),
    (
        "tr",
        seeddesk_app_services::regional::shared_translation!(include_str!("tr.json")),
    ),
    (
        "zh_CN",
        seeddesk_app_services::regional::shared_translation!(include_str!("zh_CN.json")),
    ),
    (
        "ko",
        seeddesk_app_services::regional::shared_translation!(include_str!("ko.json")),
    ),
    (
        "ja",
        seeddesk_app_services::regional::shared_translation!(include_str!("ja.json")),
    ),
]);
pub fn text(language: Language, key: &str) -> &'static str {
    CATALOG.static_text(language, key)
}
pub fn format(language: Language, key: &str, arguments: &[(&str, &str)]) -> String {
    CATALOG
        .format(language, key, arguments, None)
        .expect("validated tablet message")
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn both_tablet_catalogs_are_complete_and_language_does_not_change_ids() {
        CATALOG.validate().unwrap();
        assert_eq!(text(Language::German, "title"), "Stift & Grafiktablett");
    }
}
