//! Hover-card dwell state (CHAT_ROW_CARD_DELAY) for sidebar rows: waits for a resting pointer to
//! avoid flicker while scanning rows, and hides on press until the next dwell.

use super::*;

/// Tracks pointer dwell by chat identity rather than row index so background list rebuilds or
/// reordering never transfer a hover card to another chat.
#[derive(Debug, Default)]
pub(crate) struct ChatRowCardDwell {
    chat: Option<String>,
    since: Option<Instant>,
    shown: bool,
    dismissed: bool,
}

impl ChatRowCardDwell {
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.since
            .filter(|_| !self.shown && !self.dismissed)
            .map(|since| since + crate::CHAT_ROW_CARD_DELAY)
    }
}

impl Mutator {
    pub(super) fn dwell_on_chat_row(&mut self) {
        let resting = self
            .chat_row_card_candidate()
            .map(|index| self.chats[index].identity().to_owned());
        let dwell = &mut self.chat_row_card;
        if resting != dwell.chat {
            let was_shown = dwell.shown;
            *dwell = ChatRowCardDwell {
                since: resting.is_some().then(seeddesk_core::clock::behaviour),
                chat: resting,
                shown: false,
                dismissed: false,
            };
            if was_shown {
                self.invalidate_presentation();
            }
            return;
        }
        let due = !dwell.shown
            && !dwell.dismissed
            && dwell.since.is_some_and(|since| {
                seeddesk_core::clock::behaviour_since(since) >= crate::CHAT_ROW_CARD_DELAY
            });
        if due {
            dwell.shown = true;
            self.invalidate_presentation();
        }
    }

    pub(super) fn dismiss_chat_row_card(&mut self) {
        let dwell = &mut self.chat_row_card;
        let was_shown = dwell.shown;
        dwell.shown = false;
        dwell.dismissed = dwell.chat.is_some();
        if was_shown {
            self.invalidate_presentation();
        }
    }

    /// Returns the hovered (row_index, row_area) if dwell elapsed and that rested chat's row is
    /// still under the pointer.
    pub(super) fn shown_chat_row_card(&self) -> Option<(usize, Area)> {
        let dwell = &self.chat_row_card;
        if !dwell.shown || dwell.dismissed {
            return None;
        }
        let index = self.chat_row_card_candidate()?;
        if Some(self.chats[index].identity()) != dwell.chat.as_deref() {
            return None;
        }
        Some((index, self.painted_chat_row_area(index)?))
    }

    /// Returns the hovered row index unless suppressed: must match usage-panel suppression (never
    /// cover menus, pickers, or trusted cards), active rename, or agent widget targeting.
    fn chat_row_card_candidate(&self) -> Option<usize> {
        // Every turn asks, so a pointer resting anywhere but the sidebar is
        // answered without laying the chat list out.
        if self
            .pointer_position
            .is_none_or(|(x, _)| x >= f64::from(self.sidebar_width))
        {
            return None;
        }
        if self.widget_pick.is_some()
            || self.active_pending_diagnostic().is_some()
            || self.active_pending_soak().is_some()
            || self.active_pending_prepared_chat().is_some()
        {
            return None;
        }
        let index = self.hovered_chat()?;
        if self
            .rename
            .as_ref()
            .is_some_and(|rename| rename.index == index)
        {
            return None;
        }
        Some(index)
    }
}
