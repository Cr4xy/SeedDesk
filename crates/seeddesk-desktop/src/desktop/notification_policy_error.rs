//! Retained SeedDesk outcomes keep their meaning separate from system detail.
use super::*;

static WORDS: seeddesk_locale::messages::Catalog = seeddesk_locale::messages::Catalog::new(
    "desktop-notification-policy",
    include_str!("notification-policy-en.json"),
    include_str!("notification-policy-de.json"),
)
.with_translations(&[
    ("fr", include_str!("notification-policy-fr.json")),
    ("es", include_str!("notification-policy-es.json")),
    ("pt_BR", include_str!("notification-policy-pt_BR.json")),
    ("it", include_str!("notification-policy-it.json")),
    ("nl", include_str!("notification-policy-nl.json")),
    ("pl", include_str!("notification-policy-pl.json")),
    ("ru", include_str!("notification-policy-ru.json")),
    ("uk", include_str!("notification-policy-uk.json")),
    ("tr", include_str!("notification-policy-tr.json")),
    ("zh_CN", include_str!("notification-policy-zh_CN.json")),
    ("ko", include_str!("notification-policy-ko.json")),
    ("ja", include_str!("notification-policy-ja.json")),
]);

const MAX_DETAIL_BYTES: usize = 4096;
const MAX_ERROR_BYTES: usize = 8192;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum NotificationFailure {
    Read { detail: String },
    Save { detail: String },
    Capacity,
    InvalidRequest,
    EditsBlocked,
    MissingSource,
    SettingsOnly,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum NotificationPolicyError {
    Owned(NotificationFailure),
    // Opaque across generations; never match or translate Legacy error text.
    Legacy(String),
}

impl NotificationPolicyError {
    #[cfg(test)]
    pub(super) fn validate_messages() {
        WORDS
            .validate()
            .expect("paired notification policy catalog");
    }

    pub(super) fn read(detail: &str) -> Self {
        Self::Owned(NotificationFailure::Read {
            detail: bounded_notification_text(detail, MAX_DETAIL_BYTES),
        })
    }

    pub(super) fn save(detail: &str) -> Self {
        Self::Owned(NotificationFailure::Save {
            detail: bounded_notification_text(detail, MAX_DETAIL_BYTES),
        })
    }

    pub(super) fn valid(&self) -> bool {
        match self {
            Self::Owned(
                NotificationFailure::Read { detail } | NotificationFailure::Save { detail },
            ) => detail.len() <= MAX_DETAIL_BYTES && !detail.chars().any(char::is_control),
            Self::Owned(_) => true,
            Self::Legacy(detail) => detail.len() <= MAX_ERROR_BYTES,
        }
    }

    pub(super) fn render(&self) -> String {
        self.render_in(locale_preferences().language)
    }

    pub(super) fn render_in(&self, language: seeddesk_locale::Language) -> String {
        use NotificationFailure::*;
        let (key, detail) = match self {
            Self::Owned(Read { detail }) => ("read", Some(detail.as_str())),
            Self::Owned(Save { detail }) => ("save", Some(detail.as_str())),
            Self::Owned(Capacity) => ("capacity", None),
            Self::Owned(InvalidRequest) => ("invalid-request", None),
            Self::Owned(EditsBlocked) => ("edits-blocked", None),
            Self::Owned(MissingSource) => ("missing-source", None),
            Self::Owned(SettingsOnly) => ("settings-only", None),
            Self::Legacy(detail) => return bounded_notification_text(detail, MAX_ERROR_BYTES),
        };
        let heading = WORDS.static_text(language, key);
        match detail.filter(|detail| !detail.is_empty()) {
            Some(detail) => format!("{heading}\n{detail}"),
            None => heading.to_owned(),
        }
    }
}

pub(super) fn bounded_notification_text(text: &str, limit: usize) -> String {
    let mut result = String::new();
    for character in text.chars().filter(|character| !character.is_control()) {
        if result.len() + character.len_utf8() > limit {
            break;
        }
        result.push(character);
    }
    result
}
