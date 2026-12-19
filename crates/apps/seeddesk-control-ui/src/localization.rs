//! Presentation owned by the generic settings form.
use crate::shared::regional::{self, Catalog};
pub static CATALOG: Catalog = Catalog::new(
    "control-ui",
    include_str!("localization/en.json"),
    include_str!("localization/de.json"),
)
.with_translations(&[
    (
        "fr",
        crate::shared::regional::shared_translation!(include_str!("localization/fr.json")),
    ),
    (
        "es",
        crate::shared::regional::shared_translation!(include_str!("localization/es.json")),
    ),
    (
        "pt_BR",
        crate::shared::regional::shared_translation!(include_str!("localization/pt_BR.json")),
    ),
    (
        "it",
        crate::shared::regional::shared_translation!(include_str!("localization/it.json")),
    ),
    (
        "nl",
        crate::shared::regional::shared_translation!(include_str!("localization/nl.json")),
    ),
    (
        "pl",
        crate::shared::regional::shared_translation!(include_str!("localization/pl.json")),
    ),
    (
        "ru",
        crate::shared::regional::shared_translation!(include_str!("localization/ru.json")),
    ),
    (
        "uk",
        crate::shared::regional::shared_translation!(include_str!("localization/uk.json")),
    ),
    (
        "tr",
        crate::shared::regional::shared_translation!(include_str!("localization/tr.json")),
    ),
    (
        "zh_CN",
        crate::shared::regional::shared_translation!(include_str!("localization/zh_CN.json")),
    ),
    (
        "ko",
        crate::shared::regional::shared_translation!(include_str!("localization/ko.json")),
    ),
    (
        "ja",
        crate::shared::regional::shared_translation!(include_str!("localization/ja.json")),
    ),
]);
pub fn text(key: &str) -> &'static str {
    regional::text(&CATALOG, key)
}
pub fn format(key: &str, arguments: &[(&str, &str)]) -> String {
    regional::format_message(&CATALOG, key, arguments, None).expect("valid form UI message")
}
