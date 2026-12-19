//! Email-owned presentation only. Addresses, message text, file names and
//! external errors remain separate opaque detail, never formatter arguments.

use seeddesk_locale::messages::{Catalog, OwnedMessage};

static WORDS: Catalog = Catalog::new(
    "email-compose",
    include_str!("messages-en.json"),
    include_str!("messages-de.json"),
)
.with_translations(&[
    ("fr", include_str!("messages-fr.json")),
    ("es", include_str!("messages-es.json")),
    ("pt_BR", include_str!("messages-pt_BR.json")),
    ("it", include_str!("messages-it.json")),
    ("nl", include_str!("messages-nl.json")),
    ("pl", include_str!("messages-pl.json")),
    ("ru", include_str!("messages-ru.json")),
    ("uk", include_str!("messages-uk.json")),
    ("tr", include_str!("messages-tr.json")),
    ("zh_CN", include_str!("messages-zh_CN.json")),
    ("ko", include_str!("messages-ko.json")),
    ("ja", include_str!("messages-ja.json")),
]);

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Notice {
    ChooseApplication,
    Opening,
    NoCapableHandler,
    NoCapableAttachmentHandler,
    InvalidRequest,
    TransportLimit,
    Unavailable,
    AttachmentUnreadable,
    AttachmentChanged,
    AttachmentsUnavailable,
    StorageFull,
    Cancelled,
    HandoffFailed,
    HandoffUnconfirmed,
    HandoffRequested,
    DefaultNotSaved,
    /// The title of the desktop notice shown when a draft cannot be opened.
    NotOpened,
    DraftTooLong,
}

impl Notice {
    fn key(self) -> &'static str {
        match self {
            Self::ChooseApplication => "choose_application",
            Self::Opening => "opening",
            Self::NoCapableHandler => "no_capable_handler",
            Self::NoCapableAttachmentHandler => "no_capable_attachment_handler",
            Self::InvalidRequest => "invalid_request",
            Self::TransportLimit => "transport_limit",
            Self::Unavailable => "unavailable",
            Self::AttachmentUnreadable => "attachment_unreadable",
            Self::AttachmentChanged => "attachment_changed",
            Self::AttachmentsUnavailable => "attachments_unavailable",
            Self::StorageFull => "storage_full",
            Self::Cancelled => "cancelled",
            Self::HandoffFailed => "handoff_failed",
            Self::HandoffUnconfirmed => "handoff_unconfirmed",
            Self::HandoffRequested => "handoff_requested",
            Self::DefaultNotSaved => "default_not_saved",
            Self::NotOpened => "not_opened",
            Self::DraftTooLong => "draft_too_long",
        }
    }

    pub fn owned(self) -> OwnedMessage {
        OwnedMessage::new(&WORDS, self.key(), &[], None)
    }
}

pub fn attachment_failure(error: super::attachments::Error) -> Notice {
    use super::attachments::Error;
    match error {
        Error::Cancelled => Notice::Cancelled,
        Error::InvalidFile | Error::Unreadable => Notice::AttachmentUnreadable,
        Error::Changed => Notice::AttachmentChanged,
        Error::TooLarge | Error::StorageUnavailable => Notice::AttachmentsUnavailable,
        Error::InsufficientStorage => Notice::StorageFull,
    }
}

#[cfg(test)]
#[path = "email_message_tests.rs"]
mod tests;
