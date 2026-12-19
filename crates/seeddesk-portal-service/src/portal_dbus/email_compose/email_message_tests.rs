use super::*;
use seeddesk_locale::Language;

#[test]
fn email_catalogs_cover_every_notice_and_keep_semantic_identity_across_languages() {
    WORDS.validate().unwrap();
    for notice in [
        Notice::ChooseApplication,
        Notice::Opening,
        Notice::NoCapableHandler,
        Notice::NoCapableAttachmentHandler,
        Notice::InvalidRequest,
        Notice::TransportLimit,
        Notice::Unavailable,
        Notice::AttachmentUnreadable,
        Notice::AttachmentChanged,
        Notice::AttachmentsUnavailable,
        Notice::StorageFull,
        Notice::Cancelled,
        Notice::HandoffFailed,
        Notice::HandoffUnconfirmed,
        Notice::HandoffRequested,
        Notice::DefaultNotSaved,
        Notice::NotOpened,
        Notice::DraftTooLong,
    ] {
        let message = notice.owned();
        assert_eq!(message.component(), "email-compose");
        assert_eq!(message.key(), notice.key());
        let english = message.render(Language::English).unwrap();
        let german = message.render(Language::German).unwrap();
        assert!(!english.is_empty());
        assert!(!german.is_empty());
        assert_ne!(english, german);
        assert_eq!(message.key(), notice.key());
    }
    assert_eq!(
        attachment_failure(super::super::attachments::Error::InsufficientStorage)
            .owned()
            .render(Language::English)
            .unwrap(),
        "There is not enough storage to prepare the email attachments."
    );
    assert_eq!(
        Notice::HandoffRequested
            .owned()
            .render(Language::English)
            .unwrap(),
        "Asked the email application to open a draft."
    );
}
