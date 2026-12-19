//! Only explicitly owned UI uses this catalog; opaque arguments remain literal.
use seeddesk_app_services::regional::{self, Catalog, OwnedMessage};

pub static CATALOG: Catalog = Catalog::new(
    "seedterm",
    include_str!("locale.en.json"),
    include_str!("locale.de.json"),
)
.with_translations(&[
    (
        "fr",
        seeddesk_app_services::regional::shared_translation!(include_str!("locale.fr.json")),
    ),
    (
        "es",
        seeddesk_app_services::regional::shared_translation!(include_str!("locale.es.json")),
    ),
    (
        "pt_BR",
        seeddesk_app_services::regional::shared_translation!(include_str!("locale.pt_BR.json")),
    ),
    (
        "it",
        seeddesk_app_services::regional::shared_translation!(include_str!("locale.it.json")),
    ),
    (
        "nl",
        seeddesk_app_services::regional::shared_translation!(include_str!("locale.nl.json")),
    ),
    (
        "pl",
        seeddesk_app_services::regional::shared_translation!(include_str!("locale.pl.json")),
    ),
    (
        "ru",
        seeddesk_app_services::regional::shared_translation!(include_str!("locale.ru.json")),
    ),
    (
        "uk",
        seeddesk_app_services::regional::shared_translation!(include_str!("locale.uk.json")),
    ),
    (
        "tr",
        seeddesk_app_services::regional::shared_translation!(include_str!("locale.tr.json")),
    ),
    (
        "zh_CN",
        seeddesk_app_services::regional::shared_translation!(include_str!("locale.zh_CN.json")),
    ),
    (
        "ko",
        seeddesk_app_services::regional::shared_translation!(include_str!("locale.ko.json")),
    ),
    (
        "ja",
        seeddesk_app_services::regional::shared_translation!(include_str!("locale.ja.json")),
    ),
]);

pub fn text(key: &str) -> &'static str {
    regional::text(&CATALOG, key)
}

/// Call only with arguments whose size is bounded at their producer.
pub fn message(key: &str, args: &[(&str, &str)]) -> String {
    regional::format_message(&CATALOG, key, args, None)
        .unwrap_or_else(|_| panic!("invalid seedterm message: {key}"))
}

pub fn owned(key: &'static str, args: &[(&str, &str)], count: Option<u64>) -> OwnedMessage {
    let number = count.map(|value| value.to_string());
    let mut args = args.to_vec();
    if let Some(value) = number.as_deref() {
        if !args.iter().any(|(name, _)| *name == "count") {
            args.push(("count", value));
        }
    }
    OwnedMessage::new(&CATALOG, key, &args, count)
}
pub fn render(message: &OwnedMessage) -> String {
    regional::render_message(message)
        .unwrap_or_else(|_| panic!("invalid {} message: {}", message.component(), message.key()))
}

/// A terminal-owned instruction and an independently captured opaque title/program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Description {
    pub message: OwnedMessage,
    pub detail: String,
}
impl Description {
    pub fn bounded(message: OwnedMessage) -> Self {
        Self {
            message,
            detail: String::new(),
        }
    }
    pub fn with_detail(message: OwnedMessage, detail: String) -> Self {
        Self { message, detail }
    }
    pub fn render(&self) -> String {
        let mut text = render(&self.message);
        if !self.detail.is_empty() {
            text.push('\n');
            text.push_str(&self.detail);
        }
        text
    }
}
