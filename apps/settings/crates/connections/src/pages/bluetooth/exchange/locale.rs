use seeddesk_app_services::regional::{self, shared_translation, Catalog};
pub(super) static CATALOG: Catalog = Catalog::new(
    "settings.bluetooth.exchange",
    include_str!("en.json"),
    include_str!("de.json"),
)
.with_translations(&[
    ("fr", shared_translation!(include_str!("fr.json"))),
    ("es", shared_translation!(include_str!("es.json"))),
    ("pt_BR", shared_translation!(include_str!("pt_BR.json"))),
    ("it", shared_translation!(include_str!("it.json"))),
    ("nl", shared_translation!(include_str!("nl.json"))),
    ("pl", shared_translation!(include_str!("pl.json"))),
    ("ru", shared_translation!(include_str!("ru.json"))),
    ("uk", shared_translation!(include_str!("uk.json"))),
    ("tr", shared_translation!(include_str!("tr.json"))),
    ("zh_CN", shared_translation!(include_str!("zh_CN.json"))),
    ("ko", shared_translation!(include_str!("ko.json"))),
    ("ja", shared_translation!(include_str!("ja.json"))),
]);
pub(super) fn text(key: &'static str) -> &'static str {
    regional::text(&CATALOG, key)
}
pub(super) fn format(key: &'static str, args: &[(&str, &str)]) -> String {
    regional::format_message(&CATALOG, key, args, None)
        .expect("validated Bluetooth transfer message")
}
