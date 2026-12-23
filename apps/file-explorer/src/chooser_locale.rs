//! Text owned by the file chooser and the window that asks which program to open something with;
//! ticket and provider values stay opaque.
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
/// A sentence with `arguments` in it. Values too long for a sentence stand below it instead.
pub fn format(key: &str, arguments: &[(&str, &str)]) -> String {
    regional::format_message(&CATALOG, key, arguments, None).unwrap_or_else(|_| {
        let values: Vec<&str> = arguments.iter().map(|(_, value)| *value).collect();
        detail(key, &values.join("\n"))
    })
}
pub fn plural(key: &str, count: usize) -> String {
    let shown = regional::integer(count);
    regional::plural_message(&CATALOG, key, count as u64, &[("count", &shown)])
        .unwrap_or_else(|_| detail(key, &shown))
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
    fn every_message_is_translated_into_every_language() {
        let english = include_str!("chooser_locales/en.json");
        for (language, translation) in [
            ("de", include_str!("chooser_locales/de.json")),
            ("fr", include_str!("chooser_locales/fr.json")),
            ("es", include_str!("chooser_locales/es.json")),
            ("pt_BR", include_str!("chooser_locales/pt_BR.json")),
            ("it", include_str!("chooser_locales/it.json")),
            ("nl", include_str!("chooser_locales/nl.json")),
            ("pl", include_str!("chooser_locales/pl.json")),
            ("ru", include_str!("chooser_locales/ru.json")),
            ("uk", include_str!("chooser_locales/uk.json")),
            ("tr", include_str!("chooser_locales/tr.json")),
            ("zh_CN", include_str!("chooser_locales/zh_CN.json")),
            ("ko", include_str!("chooser_locales/ko.json")),
            ("ja", include_str!("chooser_locales/ja.json")),
        ] {
            assert_eq!(
                seeddesk_app_file_browser::regional::untranslated(english, translation).unwrap(),
                Vec::<String>::new(),
                "missing in {language}; see scripts/localization_catalogs.py --pending {language}"
            );
        }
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
