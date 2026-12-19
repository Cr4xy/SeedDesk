//! Explicitly owned interface messages. External data stays opaque.
use seeddesk_app_services::regional::{self, shared_translation, Catalog, Language};
pub static CATALOG: Catalog = Catalog::new(
    "paint",
    include_str!("../locales/en.json"),
    include_str!("../locales/de.json"),
)
.with_translations(&[
    (
        "fr",
        shared_translation!(include_str!("../locales/fr.json")),
    ),
    (
        "es",
        shared_translation!(include_str!("../locales/es.json")),
    ),
    (
        "pt_BR",
        shared_translation!(include_str!("../locales/pt_BR.json")),
    ),
    (
        "it",
        shared_translation!(include_str!("../locales/it.json")),
    ),
    (
        "nl",
        shared_translation!(include_str!("../locales/nl.json")),
    ),
    (
        "pl",
        shared_translation!(include_str!("../locales/pl.json")),
    ),
    (
        "ru",
        shared_translation!(include_str!("../locales/ru.json")),
    ),
    (
        "uk",
        shared_translation!(include_str!("../locales/uk.json")),
    ),
    (
        "tr",
        shared_translation!(include_str!("../locales/tr.json")),
    ),
    (
        "zh_CN",
        shared_translation!(include_str!("../locales/zh_CN.json")),
    ),
    (
        "ko",
        shared_translation!(include_str!("../locales/ko.json")),
    ),
    (
        "ja",
        shared_translation!(include_str!("../locales/ja.json")),
    ),
]);
pub fn text(key: &'static str) -> &'static str {
    regional::text(&CATALOG, key)
}

// These factories accept bounded app values only. Their callers route arbitrary
// paths, names and external details through an explicit complete heading first.
fn checked<T>(result: Result<T, String>, key: &str) -> T {
    result.unwrap_or_else(|_| panic!("paint catalog message is invalid: {key}"))
}
pub fn format(key: &'static str, args: &[(&str, &str)]) -> String {
    checked(regional::format_message(&CATALOG, key, args, None), key)
}
pub fn plural(key: &'static str, count: u64, args: &[(&str, &str)]) -> String {
    checked(regional::plural_message(&CATALOG, key, count, args), key)
}
fn owned(key: &'static str, args: &[(&str, &str)], count: Option<u64>) -> regional::OwnedMessage {
    let message = regional::OwnedMessage::new(&CATALOG, key, args, count);
    for language in [Language::English, Language::German] {
        checked(message.render(language), key);
    }
    message
}
fn fits(args: &[(&str, &str)]) -> bool {
    // Leave room for the catalog sentence and its explicit nested contexts.
    args.iter().map(|(_, value)| value.len()).sum::<usize>() <= 2048
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    Owned(regional::OwnedMessage),
    External(String),
    Detail(regional::OwnedMessage, String),
}
impl From<String> for Notice {
    fn from(value: String) -> Self {
        Self::External(value)
    }
}
impl From<&str> for Notice {
    fn from(value: &str) -> Self {
        Self::External(value.to_owned())
    }
}
impl From<std::io::Error> for Notice {
    fn from(value: std::io::Error) -> Self {
        Self::External(value.to_string())
    }
}
impl Notice {
    pub fn render(&self) -> String {
        match self {
            Self::Owned(message) => checked(regional::render_message(message), "retained message"),
            Self::External(value) => value.clone(),
            Self::Detail(message, detail) => format!(
                "{}\n{detail}",
                checked(regional::render_message(message), "retained heading")
            ),
        }
    }
}
impl std::fmt::Display for Notice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.render())
    }
}
impl std::error::Error for Notice {}
#[cfg(test)]
impl Notice {
    pub fn contains(&self, pattern: &str) -> bool {
        self.render().contains(pattern)
    }
}
pub fn plain(key: &'static str) -> Notice {
    notice(key, &[])
}
pub fn size_notice(key: &'static str, width: i32, height: i32) -> Notice {
    notice(
        key,
        &[
            ("width", &regional::integer(width)),
            ("height", &regional::integer(height)),
        ],
    )
}
pub fn notice(key: &'static str, args: &[(&str, &str)]) -> Notice {
    Notice::Owned(owned(key, args, None))
}
pub fn plural_notice(key: &'static str, count: u64, args: &[(&str, &str)]) -> Notice {
    Notice::Owned(owned(key, args, Some(count)))
}
pub fn detail(key: &'static str, args: &[(&str, &str)], detail: String) -> Notice {
    Notice::Detail(owned(key, args, None), detail)
}
/// The origin supplies its complete alternate heading and the exact opaque data.
/// Bounds are checked before constructing a descriptor; no formatter error is hidden.
pub fn notice_or_detail(
    key: &'static str,
    args: &[(&str, &str)],
    heading: &'static str,
    raw: String,
) -> Notice {
    if fits(args) {
        notice(key, args)
    } else {
        detail(heading, &[], raw)
    }
}
/// Compose typed owned origins. The caller supplies a complete heading for a
/// potentially unbounded external source; opaque strings are never interpreted.
pub fn context(
    key: &'static str,
    args: &[(&str, &str)],
    name: &str,
    source: Notice,
    heading: &'static str,
) -> Notice {
    let message = regional::OwnedMessage::new(&CATALOG, key, args, None);
    let answer = match source {
        Notice::Owned(source) => Notice::Owned(message.with_message_argument(name, source)),
        Notice::External(raw)
            if raw.len() + args.iter().map(|(_, value)| value.len()).sum::<usize>() <= 2048 =>
        {
            let mut arguments = args.to_vec();
            arguments.push((name, &raw));
            notice(key, &arguments)
        }
        Notice::Detail(source, raw) => {
            Notice::Detail(message.with_message_argument(name, source), raw)
        }
        Notice::External(raw) => detail(heading, args, raw),
    };
    // Checking both catalogs catches ownership/key/placeholder defects at their
    // bounded factory rather than replacing the person's data with another message.
    match &answer {
        Notice::Owned(source) | Notice::Detail(source, _) => {
            for language in [Language::English, Language::German] {
                checked(source.render(language), key);
            }
        }
        Notice::External(_) => {}
    }
    answer
}

impl Notice {
    pub fn into_save_error(self) -> seeddesk_app_documents::document::SaveError {
        use seeddesk_app_documents::document::SaveError;
        match self {
            Self::Owned(message) => SaveError::Owned(message),
            Self::External(detail) => SaveError::External(detail),
            Self::Detail(message, detail) => SaveError::Detail(message, detail),
        }
    }
}
impl From<seeddesk_app_documents::document::SaveError> for Notice {
    fn from(value: seeddesk_app_documents::document::SaveError) -> Self {
        use seeddesk_app_documents::document::SaveError;
        match value {
            SaveError::Owned(message) => Self::Owned(message),
            SaveError::External(detail) => Self::External(detail),
            SaveError::Detail(message, detail) => Self::Detail(message, detail),
        }
    }
}
