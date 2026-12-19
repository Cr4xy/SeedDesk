//! Text owned by common application controls. Caller content never enters key lookup.
pub use seeddesk_locale::messages::{Catalog, OwnedMessage};
pub static CATALOG: Catalog = Catalog::new(
    "app-commons",
    include_str!("localization/en.json"),
    include_str!("localization/de.json"),
)
.with_translations(&[
    (
        "fr",
        seeddesk_locale::shared_translation!(include_str!("localization/fr.json")),
    ),
    (
        "es",
        seeddesk_locale::shared_translation!(include_str!("localization/es.json")),
    ),
    (
        "pt_BR",
        seeddesk_locale::shared_translation!(include_str!("localization/pt_BR.json")),
    ),
    (
        "it",
        seeddesk_locale::shared_translation!(include_str!("localization/it.json")),
    ),
    (
        "nl",
        seeddesk_locale::shared_translation!(include_str!("localization/nl.json")),
    ),
    (
        "pl",
        seeddesk_locale::shared_translation!(include_str!("localization/pl.json")),
    ),
    (
        "ru",
        seeddesk_locale::shared_translation!(include_str!("localization/ru.json")),
    ),
    (
        "uk",
        seeddesk_locale::shared_translation!(include_str!("localization/uk.json")),
    ),
    (
        "tr",
        seeddesk_locale::shared_translation!(include_str!("localization/tr.json")),
    ),
    (
        "zh_CN",
        seeddesk_locale::shared_translation!(include_str!("localization/zh_CN.json")),
    ),
    (
        "ko",
        seeddesk_locale::shared_translation!(include_str!("localization/ko.json")),
    ),
    (
        "ja",
        seeddesk_locale::shared_translation!(include_str!("localization/ja.json")),
    ),
]);
pub fn text(key: &str) -> &'static str {
    crate::regional::text(&CATALOG, key)
}
pub fn format(key: &str, args: &[(&str, &str)]) -> String {
    crate::regional::format_message(&CATALOG, key, args, None).expect("valid common UI message")
}
/// Keep a complete translated heading beside arbitrary-length opaque detail.
pub fn with_detail(heading: &str, detail: &str) -> String {
    let mut shown = text(heading).to_owned();
    if !detail.is_empty() {
        shown.push('\n');
        shown.push_str(detail);
    }
    shown
}
/// A source explicitly chooses the presentation for external detail that exceeds
/// template bounds. Opaque bytes are kept outside the formatter, never dumped by name.
pub fn format_with_detail(key: &str, args: &[(&str, &str)], heading: &str, detail: &str) -> String {
    crate::regional::format_message(&CATALOG, key, args, None)
        .unwrap_or_else(|_| with_detail(heading, detail))
}

pub fn plural(key: &str, count: u64, args: &[(&str, &str)]) -> String {
    {
        let number = crate::regional::integer(count);
        let mut arguments = args.to_vec();
        arguments.push(("count", &number));
        crate::regional::plural_message(&CATALOG, key, count, &arguments)
            .expect("valid common UI plural")
    }
}

pub fn owned(key: &'static str, arguments: &[(&str, &str)], count: Option<u64>) -> OwnedMessage {
    OwnedMessage::new(&CATALOG, key, arguments, count)
}

/// The shared print action label; presentation remains in the component catalog.
pub const PRINT_LABEL: &str = "Print…";
