//! Only explicitly owned UI uses this catalog; opaque arguments remain literal.
use seeddesk_app_services::regional::{self, shared_translation, Catalog, OwnedMessage};

pub static CATALOG: Catalog = Catalog::new(
    "task-manager",
    include_str!("locale.en.json"),
    include_str!("locale.de.json"),
)
.with_translations(&[
    ("fr", shared_translation!(include_str!("locale.fr.json"))),
    ("es", shared_translation!(include_str!("locale.es.json"))),
    (
        "pt_BR",
        shared_translation!(include_str!("locale.pt_BR.json")),
    ),
    ("it", shared_translation!(include_str!("locale.it.json"))),
    ("nl", shared_translation!(include_str!("locale.nl.json"))),
    ("pl", shared_translation!(include_str!("locale.pl.json"))),
    ("ru", shared_translation!(include_str!("locale.ru.json"))),
    ("uk", shared_translation!(include_str!("locale.uk.json"))),
    ("tr", shared_translation!(include_str!("locale.tr.json"))),
    (
        "zh_CN",
        shared_translation!(include_str!("locale.zh_CN.json")),
    ),
    ("ko", shared_translation!(include_str!("locale.ko.json"))),
    ("ja", shared_translation!(include_str!("locale.ja.json"))),
]);

pub fn text(key: &str) -> &'static str {
    regional::text(&CATALOG, key)
}

/// Call only with arguments whose size is bounded at their producer.
pub fn message(key: &str, args: &[(&str, &str)]) -> String {
    regional::format_message(&CATALOG, key, args, None)
        .unwrap_or_else(|_| panic!("invalid task-manager message: {key}"))
}

pub fn msg1(key: &str, name: &str, value: &str) -> String {
    message(key, &[(name, value)])
}

pub fn bounded_with(
    value: &str,
    inline: impl FnOnce() -> String,
    long_prefix: impl FnOnce() -> String,
) -> String {
    if value.len() > 4096 {
        format!("{}\n{value}", long_prefix())
    } else {
        inline()
    }
}

pub fn bounded(
    value: &str,
    inline_key: &'static str,
    arg: &str,
    long_prefix: &'static str,
) -> String {
    bounded_with(
        value,
        || msg1(inline_key, arg, value),
        || text(long_prefix).to_owned(),
    )
}

pub fn owned_text(key: &'static str) -> OwnedMessage {
    owned(key, &[], None)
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
/// A scheduling or termination error keeps fixed diagnostic wording and deferred UI meaning.
#[derive(Clone, Debug)]
pub struct Error {
    english: String,
    presentation: Option<OwnedMessage>,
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
        }
    }
}
impl From<&str> for Error {
    fn from(english: &str) -> Self {
        english.to_owned().into()
    }
}
pub fn error(key: &'static str, args: &[(&str, &str)]) -> Error {
    Error::from_owned(owned(key, args, None))
}
pub fn owned_error(error: &Error) -> String {
    if let Some(message) = &error.presentation {
        return render(message);
    }
    error.english.clone()
}

impl Error {
    pub fn into_parts(self) -> (Option<OwnedMessage>, String) {
        if self.presentation.is_some() {
            (self.presentation, String::new())
        } else {
            (None, self.english)
        }
    }
    pub fn from_owned(message: OwnedMessage) -> Self {
        Self {
            english: message
                .render(regional::Language::English)
                .unwrap_or_else(|_| {
                    panic!("invalid {} message: {}", message.component(), message.key())
                }),
            presentation: Some(message),
        }
    }
    pub fn context(self, key: &'static str, args: &[(&str, &str)]) -> Self {
        self.context_sources(key, args, &[])
    }
    pub fn context_sources(
        self,
        key: &'static str,
        args: &[(&str, &str)],
        sources: &[(&str, OwnedMessage)],
    ) -> Self {
        let message = if let Some(source) = self.presentation {
            owned(key, args, None).with_message_argument("reason", source)
        } else {
            let mut args = args.to_vec();
            args.push(("reason", &self.english));
            owned(key, &args, None)
        };
        let mut message = message;
        for (name, source) in sources {
            message = message.with_message_argument(name, source.clone());
        }
        Self::from_owned(message)
    }
    pub fn into_message(self) -> OwnedMessage {
        self.presentation.expect("an explicitly owned context")
    }
}

pub fn plural(key: &'static str, count: u64, args: &[(&str, &str)]) -> String {
    render(&owned(key, args, Some(count)))
}
