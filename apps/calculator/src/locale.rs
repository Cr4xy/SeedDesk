//! Only explicitly owned UI uses this catalog; opaque arguments remain literal.
use seeddesk_app_services::regional::{self, Catalog, OwnedMessage};

pub static CATALOG: Catalog = Catalog::new(
    "calculator",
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
        .unwrap_or_else(|_| panic!("invalid calculator message: {key}"))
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
/// A calculator error retains its fixed diagnostic wording and deferred UI meaning.
#[derive(Clone, Debug)]
pub struct Error {
    english: String,
    presentation: Option<Box<OwnedMessage>>,
    detail: String,
}
impl PartialEq for Error {
    fn eq(&self, other: &Self) -> bool {
        self.english == other.english
    }
}
impl Eq for Error {}
impl PartialEq<&str> for Error {
    fn eq(&self, other: &&str) -> bool {
        self.english == *other
    }
}
impl PartialEq<String> for Error {
    fn eq(&self, other: &String) -> bool {
        self.english == *other
    }
}
impl std::ops::Deref for Error {
    type Target = str;
    fn deref(&self) -> &str {
        &self.english
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.english.fmt(f)
    }
}
impl From<String> for Error {
    fn from(english: String) -> Self {
        Self {
            english,
            presentation: None,
            detail: String::new(),
        }
    }
}
impl From<&str> for Error {
    fn from(english: &str) -> Self {
        english.to_owned().into()
    }
}
pub fn error(key: &'static str, args: &[(&str, &str)]) -> Error {
    let presentation = owned(key, args, None);
    let english = presentation
        .render(regional::Language::English)
        .unwrap_or_else(|_| panic!("invalid calculator message: {key}"));
    Error {
        english,
        presentation: Some(Box::new(presentation)),
        detail: String::new(),
    }
}
pub fn error_plural(key: &'static str, count: u64, args: &[(&str, &str)]) -> Error {
    let presentation = owned(key, args, Some(count));
    let english = presentation
        .render(regional::Language::English)
        .unwrap_or_else(|_| panic!("invalid calculator message: {key}"));
    Error {
        english,
        presentation: Some(Box::new(presentation)),
        detail: String::new(),
    }
}
/// An explicit unbounded error origin supplies its instruction, raw diagnostic and detail.
pub fn error_with_detail(presentation: OwnedMessage, english: String, detail: String) -> Error {
    Error {
        english,
        presentation: Some(Box::new(presentation)),
        detail,
    }
}
pub fn owned_error(error: &Error) -> String {
    if let Some(message) = &error.presentation {
        let mut text = render(message);
        if !error.detail.is_empty() {
            text.push('\n');
            text.push_str(&error.detail);
        }
        return text;
    }
    error.english.clone()
}
