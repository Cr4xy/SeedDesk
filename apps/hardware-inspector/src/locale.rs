//! Only explicitly owned UI uses this catalog; opaque arguments remain literal.
use seeddesk_app_services::regional::{self, Catalog, OwnedMessage};

pub static CATALOG: Catalog = Catalog::new(
    "hardware-inspector",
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
        .unwrap_or_else(|_| panic!("invalid hardware-inspector message: {key}"))
}

/// Every argument is made [`crate::format::inert`] first: report wording carries
/// names devices chose for themselves, and those must not act on the screen or
/// on a terminal a copy is pasted into.
pub fn owned(key: &'static str, args: &[(&str, &str)], count: Option<u64>) -> OwnedMessage {
    let count_text = count.map(|value| value.to_string());
    let values: Vec<String> = args
        .iter()
        .map(|(_, value)| crate::format::inert(value))
        .collect();
    let mut arguments: Vec<(&str, &str)> = args
        .iter()
        .zip(&values)
        .map(|((name, _), value)| (*name, value.as_str()))
        .collect();
    if let Some(value) = count_text.as_deref() {
        if !arguments.iter().any(|(name, _)| *name == "count") {
            arguments.push(("count", value));
        }
    }
    OwnedMessage::new(&CATALOG, key, &arguments, count)
}

#[derive(Clone, Debug)]
pub struct Presentation {
    pub message: OwnedMessage,
    pub detail: String,
}
#[derive(Clone, Debug)]
pub struct Label {
    pub raw: String,
    pub message: Option<Presentation>,
}
impl From<String> for Label {
    fn from(raw: String) -> Self {
        Self { raw, message: None }
    }
}
impl From<&str> for Label {
    fn from(raw: &str) -> Self {
        raw.to_owned().into()
    }
}
pub fn label(key: &'static str) -> Label {
    label_message(key, &[])
}
pub fn label_message(key: &'static str, args: &[(&str, &str)]) -> Label {
    let message = owned(key, args, None);
    Label {
        raw: message
            .render(regional::Language::English)
            .unwrap_or_else(|_| panic!("invalid hardware-inspector message: {key}")),
        message: Some(Presentation {
            message,
            detail: String::new(),
        }),
    }
}
/// Raw report wording stays outside formatter limits; only its explicit UI meaning is deferred.
pub fn label_message_raw(key: &'static str, args: &[(&str, &str)], raw: String) -> Label {
    let message = owned(key, args, None);
    message
        .render(regional::Language::English)
        .unwrap_or_else(|_| panic!("invalid hardware-inspector message: {key}"));
    Label {
        raw,
        message: Some(Presentation {
            message,
            detail: String::new(),
        }),
    }
}
/// At unbounded probe origins, retain the heading and exact detail independently.
pub fn label_with_detail(
    key: &'static str,
    args: &[(&str, &str)],
    raw: String,
    detail: String,
) -> Label {
    Label {
        raw,
        message: Some(Presentation {
            message: owned(key, args, None),
            detail: crate::format::inert(&detail),
        }),
    }
}
pub fn display<'a>(raw: &'a str, source: &Option<Presentation>) -> std::borrow::Cow<'a, str> {
    source
        .as_ref()
        .map_or(std::borrow::Cow::Borrowed(raw), |source| {
            let mut text = regional::render_message(&source.message).unwrap_or_else(|_| {
                panic!(
                    "invalid {} message: {}",
                    source.message.component(),
                    source.message.key()
                )
            });
            if !source.detail.is_empty() {
                text.push('\n');
                text.push_str(&source.detail);
            }
            std::borrow::Cow::Owned(text)
        })
}

pub fn label_plural(key: &'static str, count: u64, args: &[(&str, &str)]) -> Label {
    let message = owned(key, args, Some(count));
    Label {
        raw: message
            .render(regional::Language::English)
            .unwrap_or_else(|_| panic!("invalid hardware-inspector message: {key}")),
        message: Some(Presentation {
            message,
            detail: String::new(),
        }),
    }
}
