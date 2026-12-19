//! Settings-owned presentation. Canonical page, setting and section identities
//! are kept in page::CATALOG; only explicitly owned display text reaches here.
use seeddesk_app_services::regional;
use seeddesk_locale::messages::Catalog;

pub static CATALOG: Catalog = Catalog::new(
    "settings-navigation-personal",
    include_str!("catalogs/navigation-personal-en.json"),
    include_str!("catalogs/navigation-personal-de.json"),
)
.with_translations(&[
    (
        "fr",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "catalogs/navigation-personal-fr.json"
        )),
    ),
    (
        "es",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "catalogs/navigation-personal-es.json"
        )),
    ),
    (
        "pt_BR",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "catalogs/navigation-personal-pt_BR.json"
        )),
    ),
    (
        "it",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "catalogs/navigation-personal-it.json"
        )),
    ),
    (
        "nl",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "catalogs/navigation-personal-nl.json"
        )),
    ),
    (
        "pl",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "catalogs/navigation-personal-pl.json"
        )),
    ),
    (
        "ru",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "catalogs/navigation-personal-ru.json"
        )),
    ),
    (
        "uk",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "catalogs/navigation-personal-uk.json"
        )),
    ),
    (
        "tr",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "catalogs/navigation-personal-tr.json"
        )),
    ),
    (
        "zh_CN",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "catalogs/navigation-personal-zh_CN.json"
        )),
    ),
    (
        "ko",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "catalogs/navigation-personal-ko.json"
        )),
    ),
    (
        "ja",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "catalogs/navigation-personal-ja.json"
        )),
    ),
]);

pub fn text(key: &'static str) -> &'static str {
    regional::text(&CATALOG, key)
}

pub fn message(key: &str, arguments: &[(&str, &str)]) -> String {
    CATALOG
        .format(regional::preferences().language, key, arguments, None)
        .expect("validated Settings message arguments")
}

pub fn plural(key: &str, count: u64, arguments: &[(&str, &str)]) -> String {
    CATALOG
        .plural(regional::preferences().language, key, count, arguments)
        .expect("validated Settings plural arguments")
}

pub fn owned(
    key: &'static str,
    arguments: &[(&str, &str)],
) -> seeddesk_app_services::regional::OwnedMessage {
    seeddesk_app_services::regional::OwnedMessage::new(&CATALOG, key, arguments, None)
}

/// Use a complete inline template when its opaque values fit in either
/// language. Oversized provider text is retained separately under an owned
/// heading, so formatting bounds never truncate it or panic on it.
pub fn owned_with_detail(
    key: &'static str,
    arguments: &[(&str, &str)],
    heading: &'static str,
    detail: &str,
) -> (regional::OwnedMessage, String) {
    let languages = [regional::Language::English, regional::Language::German];
    let empty: Vec<_> = arguments.iter().map(|(name, _)| (*name, "")).collect();
    for language in languages {
        CATALOG
            .format(language, key, &empty, None)
            .unwrap_or_else(|_| panic!("invalid Settings message {}:{key}", CATALOG.component()));
    }
    let oversized = arguments.iter().any(|(_, value)| value.len() > 4096)
        || arguments.iter().fold(0usize, |bytes, (_, value)| {
            bytes.saturating_add(value.len())
        }) > 12_288;
    let message = if oversized {
        owned(heading, &[])
    } else {
        owned(key, arguments)
    };
    for language in languages {
        message.render(language).unwrap_or_else(|_| {
            panic!(
                "invalid Settings message {}:{}",
                message.component(),
                message.key()
            )
        });
    }
    (
        message,
        if oversized {
            detail.to_owned()
        } else {
            String::new()
        },
    )
}

pub fn message_with_detail(
    key: &'static str,
    arguments: &[(&str, &str)],
    heading: &'static str,
    detail: &str,
) -> String {
    let (message, detail) = owned_with_detail(key, arguments, heading, detail);
    let mut shown = regional::render_message(&message).expect("validated Settings heading");
    if !detail.is_empty() {
        shown.push('\n');
        shown.push_str(&detail);
    }
    shown
}

/// A Settings-owned failure retains its message identity. Replies from outside
/// Settings remain opaque even when they happen to contain an English UI word.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    Owned(seeddesk_app_services::regional::OwnedMessage),
    External(String),
    Context(seeddesk_app_services::regional::OwnedMessage, Box<Failure>),
}
impl Failure {
    pub fn owned(key: &'static str, arguments: &[(&str, &str)]) -> Self {
        Self::Owned(owned(key, arguments))
    }
    pub fn context(key: &'static str, detail: Failure) -> Self {
        Self::Context(owned(key, &[]), Box::new(detail))
    }
    /// Project owned context as nested descriptors, with the opaque leaf kept
    /// outside the bounded formatter. No rendered translation becomes detail.
    fn parts(&self) -> (Option<regional::OwnedMessage>, String) {
        match self {
            Self::Owned(message) => (Some(message.clone()), String::new()),
            Self::External(reason) => (None, reason.clone()),
            Self::Context(context, detail) => {
                let (message, opaque) = detail.parts();
                let message = message.map_or_else(
                    || context.clone(),
                    |message| {
                        owned("failure-context", &[])
                            .with_message_argument("context", context.clone())
                            .with_message_argument("detail", message)
                    },
                );
                (Some(message), opaque)
            }
        }
    }
    pub fn render(&self) -> String {
        let (message, detail) = self.parts();
        let Some(message) = message else {
            return detail;
        };
        let mut shown = regional::render_message(&message).expect("validated Settings failure");
        if !detail.is_empty() {
            shown.push('\n');
            shown.push_str(&detail);
        }
        shown
    }
}
pub const APPEARANCE_RELOADED: &str = "The desktop was reloaded before it finished. Close and reopen Settings to see where things stand.";
/// What Settings says when the desktop no longer has the answer of the
/// appearance change it was saving: the change finished, and a newer one
/// took its place before Settings heard how it ended.
pub const APPEARANCE_UNCONFIRMED: &str =
    "Settings could not confirm whether the appearance change was saved. Close and reopen Settings to check it.";
/// What Settings says when the desktop no longer has the answer of a request
/// that saves nothing: reading the choices, or importing a picture.
pub const APPEARANCE_ANSWER_GONE: &str =
    "The desktop no longer has the answer to this request. Close and reopen Settings to see where things stand.";

impl Failure {
    /// Maps appearance `Unavailable` replies for non-saving requests: passes through the desktop
    /// reason, replacing generic multi-caller messages with Settings' own guidance.
    pub fn appearance(reason: String) -> Self {
        Self::appearance_or(reason, APPEARANCE_ANSWER_GONE)
    }
    pub fn appearance_save(reason: String) -> Self {
        Self::appearance_or(reason, APPEARANCE_UNCONFIRMED)
    }
    fn appearance_or(reason: String, answer_gone: &'static str) -> Self {
        use seeddesk_ui::appearance::service;
        if service::reloaded(&reason) {
            Self::owned(APPEARANCE_RELOADED, &[])
        } else if service::replaced(&reason) {
            Self::owned(answer_gone, &[])
        } else {
            Self::External(reason)
        }
    }
}
impl From<String> for Failure {
    fn from(reason: String) -> Self {
        Self::External(reason)
    }
}
impl From<&str> for Failure {
    fn from(reason: &str) -> Self {
        Self::External(reason.into())
    }
}

impl Failure {
    pub fn publish<M>(&self, status: &mut seeddesk_app_widgets::status_line::Status<M>) {
        use seeddesk_app_widgets::status_line::{Tone, Words};
        let (message, detail) = self.parts();
        match message {
            Some(message) => status
                .say_owned_with_detail(message, Tone::Trouble, detail)
                .expect("validated Settings failure message"),
            None => status.say(Words::trouble(detail)),
        }
    }
}
