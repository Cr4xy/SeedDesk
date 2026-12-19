//! Only explicitly owned UI uses this catalog; opaque arguments remain literal.
use seeddesk_app_services::regional::{self, Catalog, OwnedMessage};

pub static CATALOG: Catalog = Catalog::new(
    "stopwatch",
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
        .unwrap_or_else(|_| panic!("invalid stopwatch message: {key}"))
}

pub fn owned(key: &'static str, args: &[(&str, &str)], count: Option<u64>) -> OwnedMessage {
    let count_text = count.map(|value| value.to_string());
    let mut arguments = args.to_vec();
    if let Some(value) = count_text.as_deref() {
        if !arguments.iter().any(|(name, _)| *name == "count") {
            arguments.push(("count", value));
        }
    }
    OwnedMessage::new(&CATALOG, key, &arguments, count)
}

pub fn render(message: &OwnedMessage) -> String {
    regional::render_message(message)
        .unwrap_or_else(|_| panic!("invalid {} message: {}", message.component(), message.key()))
}

/// Transient producer-selected wording, retained by shared Status together with raw detail.
pub struct Notice {
    pub message: OwnedMessage,
    pub detail: String,
}
impl Notice {
    pub fn bounded(message: OwnedMessage) -> Self {
        Self {
            message,
            detail: String::new(),
        }
    }
    pub fn with_detail(message: OwnedMessage, detail: String) -> Self {
        Self { message, detail }
    }
    #[cfg(test)]
    pub fn render(&self) -> String {
        let mut text = render(&self.message);
        if !self.detail.is_empty() {
            text.push('\n');
            text.push_str(&self.detail);
        }
        text
    }
}

pub fn say(
    status: &mut seeddesk_app_widgets::status_line::Status,
    message: OwnedMessage,
    tone: seeddesk_app_widgets::status_line::Tone,
    detail: String,
) {
    let (component, key) = (message.component(), message.key());
    status
        .say_owned_with_detail(message, tone, detail)
        .unwrap_or_else(|_| panic!("invalid {component} message: {key}"));
}
