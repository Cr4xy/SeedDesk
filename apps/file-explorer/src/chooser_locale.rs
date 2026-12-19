//! Text owned by the file chooser; ticket and provider values stay opaque.
use seeddesk_app_file_browser::regional::{self, Catalog, OwnedMessage};
pub static CATALOG: Catalog = Catalog::new(
    "file-chooser",
    include_str!("chooser_locales/en.json"),
    include_str!("chooser_locales/de.json"),
)
.with_translations(&[
    (
        "fr",
        seeddesk_app_file_browser::regional::shared_translation!(include_str!(
            "chooser_locales/fr.json"
        )),
    ),
    (
        "es",
        seeddesk_app_file_browser::regional::shared_translation!(include_str!(
            "chooser_locales/es.json"
        )),
    ),
    (
        "pt_BR",
        seeddesk_app_file_browser::regional::shared_translation!(include_str!(
            "chooser_locales/pt_BR.json"
        )),
    ),
    (
        "it",
        seeddesk_app_file_browser::regional::shared_translation!(include_str!(
            "chooser_locales/it.json"
        )),
    ),
    (
        "nl",
        seeddesk_app_file_browser::regional::shared_translation!(include_str!(
            "chooser_locales/nl.json"
        )),
    ),
    (
        "pl",
        seeddesk_app_file_browser::regional::shared_translation!(include_str!(
            "chooser_locales/pl.json"
        )),
    ),
    (
        "ru",
        seeddesk_app_file_browser::regional::shared_translation!(include_str!(
            "chooser_locales/ru.json"
        )),
    ),
    (
        "uk",
        seeddesk_app_file_browser::regional::shared_translation!(include_str!(
            "chooser_locales/uk.json"
        )),
    ),
    (
        "tr",
        seeddesk_app_file_browser::regional::shared_translation!(include_str!(
            "chooser_locales/tr.json"
        )),
    ),
    (
        "zh_CN",
        seeddesk_app_file_browser::regional::shared_translation!(include_str!(
            "chooser_locales/zh_CN.json"
        )),
    ),
    (
        "ko",
        seeddesk_app_file_browser::regional::shared_translation!(include_str!(
            "chooser_locales/ko.json"
        )),
    ),
    (
        "ja",
        seeddesk_app_file_browser::regional::shared_translation!(include_str!(
            "chooser_locales/ja.json"
        )),
    ),
]);
pub fn text(key: &str) -> &'static str {
    regional::text(&CATALOG, key)
}
pub fn owned(key: &'static str) -> OwnedMessage {
    OwnedMessage::new(&CATALOG, key, &[], None)
}
pub fn detail(key: &str, detail: &str) -> String {
    let mut shown = text(key).to_owned();
    shown.push('\n');
    shown.push_str(detail);
    shown
}
#[cfg(test)]
mod tests {
    #[test]
    fn chooser_component_catalog_is_complete() {
        super::CATALOG.validate().unwrap();
    }
    #[test]
    fn external_failure_bytes_and_fixed_diagnostic_display_are_preserved() {
        use seeddesk_app_file_browser::regional::{self, Language, Preferences};
        let german = Preferences {
            language: Language::German,
            ..Default::default()
        };
        let raw = "external Save {name} Grüße\n".repeat(1000);
        let failure = crate::portal_chooser::Failure::Refused(raw.clone());
        regional::with_preferences(&german, || {
            assert_eq!(failure.reason().as_bytes(), raw.as_bytes())
        });
        assert_eq!(failure.to_string(), raw);
        let owned = crate::portal_chooser::Failure::refused_message(
            "SeedDesk did not answer in time; confirm again.",
        );
        regional::with_preferences(&german, || {
            assert_eq!(
                owned.reason(),
                "SeedDesk hat nicht rechtzeitig geantwortet. Bestätigen Sie erneut."
            )
        });
        assert_eq!(
            owned.to_string(),
            "SeedDesk did not answer in time; confirm again."
        );
    }
}
