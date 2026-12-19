//! Which security models the window's model choosers offer.
//!
//! Whether an account has access is decided by the accounts' own model
//! lists, which the backend reads ([`crate::best_security_model`]). This
//! window only chooses when a changed answer reaches the choosers: a refresh
//! arriving while one of them is in use waits until it no longer is, so a
//! tile or button never appears, vanishes or changes model under a pointer
//! or a held press.

use super::*;

impl Mutator {
    /// The security models the newest account snapshots confirm an enabled
    /// account can serve, of the providers Settings enables at all.
    pub(crate) fn confirmed_security_offer(&self, now: u64) -> crate::SecurityOffer {
        let best = |backend, accounts| {
            self.settings
                .enabled_providers
                .contains(&backend)
                .then(|| crate::best_security_model(accounts, now))
                .flatten()
        };
        let accounts = &self.settings.accounts;
        crate::SecurityOffer {
            blue: best(Backend::Codex, &accounts.codex.accounts),
            mythos: best(Backend::Claude, &accounts.claude.accounts),
        }
    }

    pub(super) fn model_chooser_in_use(&self) -> bool {
        self.picker.is_some()
            || self.chat_settings_menu.is_some()
            || self.buttons.armed().is_some()
            || self.pointer_drag.is_some()
            || self.pointer_over_handover_buttons()
    }

    /// Bring the choosers up to the newest account snapshot unless one of
    /// them is in use; a deferred change is taken by a later refresh.
    pub(super) fn refresh_security_offer(&mut self, now: u64) {
        let confirmed = self.confirmed_security_offer(now);
        if confirmed != self.security_offer && !self.model_chooser_in_use() {
            self.security_offer = confirmed;
            self.frames.invalidate();
        }
    }

    /// Take the newest answer at once, because the person is opening a
    /// chooser: what it shows from the start is theirs to act on.
    pub(super) fn adopt_security_offer(&mut self) {
        let confirmed = self.confirmed_security_offer(crate::now_unix_ms());
        if confirmed != self.security_offer {
            self.security_offer = confirmed;
            self.frames.invalidate();
        }
    }

    /// The models the shown handover buttons offer the turn to: the open
    /// mixed chat's, or the one row standing under several selected chats.
    /// `None` while no handover row is drawn.
    pub(super) fn shown_handover_models(&self) -> Option<Vec<AgentModel>> {
        let held = if self.multi_selection_shown() {
            if !self.broadcast.agent.is_mixed() {
                return None;
            }
            self.broadcast.holds_the_turn()
        } else {
            let entry = self.active_entry()?;
            if !self.active_chat_is_mixed() {
                return None;
            }
            entry.chat.holds_the_turn()
        };
        Some(crate::handover_models(
            &self.settings.enabled_providers,
            self.security_offer,
            held,
        ))
    }

    fn pointer_over_handover_buttons(&self) -> bool {
        let Some((x, y)) = self.pointer_position else {
            return false;
        };
        let Some(models) = self.shown_handover_models() else {
            return false;
        };
        let width = i32::try_from(self.width).unwrap_or(i32::MAX);
        let height = i32::try_from(self.height).unwrap_or(i32::MAX);
        let rows = self.field_rows();
        // The whole band the buttons stand in, so moving between two of them
        // does not count as leaving.
        let top = crate::handover_row_top(height, rows);
        let bottom = crate::message_field_top(height, rows);
        x >= f64::from(self.sidebar_width)
            && y >= f64::from(top)
            && y < f64::from(bottom)
            && !models.is_empty()
            && x < f64::from(width)
    }
}
