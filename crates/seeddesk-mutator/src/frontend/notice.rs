//! Frontend notice band helpers backed by `seeddesk-mutator-locale`.
use seeddesk_locale::messages::OwnedMessage;

pub(crate) use seeddesk_mutator_locale::notice::Notice;

pub(crate) fn handover_notice(
    blocker: super::chat_state::HandoverBlocker,
    voice: &str,
    tasks: usize,
    agents: usize,
) -> Notice {
    use super::chat_state::HandoverBlocker as Blocker;
    match blocker {
        Blocker::EarlierAction => Notice::navigation_text("notice.handover_earlier"),
        Blocker::ForeignOwner => Notice::navigation_text("notice.handover_foreign"),
        Blocker::Settling => Notice::navigation_text("notice.handover_settling"),
        Blocker::Working => {
            Notice::navigation("notice.handover_working", &[("voice", voice)], None)
        }
        Blocker::SilentTurn => {
            Notice::navigation("notice.handover_silent", &[("voice", voice)], None)
        }
        Blocker::LeftoverWork => Notice::navigation_plural(
            if agents > 0 {
                "notice.handover_agents"
            } else {
                "notice.handover_tasks"
            },
            if agents > 0 { agents } else { tasks } as u64,
            &[
                ("voice", voice),
                (
                    "count",
                    &(if agents > 0 { agents } else { tasks }).to_string(),
                ),
            ],
            None,
        ),
    }
}

impl super::Mutator {
    pub(crate) fn set_navigation_notice(&mut self, key: &'static str, arguments: &[(&str, &str)]) {
        let message = seeddesk_locale::messages::OwnedMessage::new(
            &crate::localization::CATALOG,
            key,
            arguments,
            None,
        );
        if let Err(error) = self.set_owned_notice(message) {
            self.set_raw_notice(error);
        }
    }

    pub(crate) fn set_navigation_notice_with_detail(
        &mut self,
        key: &'static str,
        arguments: &[(&str, &str)],
        detail: String,
    ) {
        let message = seeddesk_locale::messages::OwnedMessage::new(
            &crate::localization::CATALOG,
            key,
            arguments,
            None,
        );
        if let Err(error) = self.set_owned_notice_with_detail(message, detail.clone()) {
            self.set_raw_notice(format!("{error}: {detail}"));
        }
    }

    pub(crate) fn set_raw_notice(&mut self, value: impl Into<String>) {
        self.notice = Some(Notice::raw(value.into()));
        self.frames.invalidate();
    }

    /// Rendering is transactional: an invalid descriptor leaves the existing
    /// band untouched and gives the caller the exact failure to handle.
    pub(crate) fn set_owned_notice(&mut self, message: OwnedMessage) -> Result<(), String> {
        self.notice = Some(Notice::owned(message)?);
        self.frames.invalidate();
        Ok(())
    }

    pub(crate) fn set_owned_notice_with_detail(
        &mut self,
        message: OwnedMessage,
        detail: String,
    ) -> Result<(), String> {
        self.notice = Some(Notice::with_detail(message, detail)?);
        self.frames.invalidate();
        Ok(())
    }
}
