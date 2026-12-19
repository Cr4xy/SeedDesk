use super::*;
use seeddesk_core::window_access::{WindowOperation, WindowSessionCommand};

impl Mutator {
    pub(super) fn begin_window_control_decision(&mut self, index: usize) -> u64 {
        self.next_window_control_token = self
            .next_window_control_token
            .checked_add(1)
            .expect("window-control decision counter exhausted");
        let shared = &mut self.chats[index].shared;
        shared.latest_window_control_token = Some(self.next_window_control_token);
        shared.window_control_pick_pending = None;
        shared
            .busy_decisions
            .retain(|retry| !matches!(retry.command, ChatHostWireCommand::WindowControl { .. }));
        self.next_window_control_token
    }

    fn request_window_control_pick(&mut self, index: usize) -> Result<()> {
        ensure!(
            !self.chats[index].chat.archived,
            "Restore this chat before sharing a window with it."
        );
        let token = self.begin_window_control_decision(index);
        self.start_chat_host(index, FrontendHostStartPurpose::WindowControl)?;
        if self.chats[index].shared.host_start_pending {
            self.chats[index].shared.window_control_pick_pending = Some(token);
            return Ok(());
        }
        self.request_private_chat_host_with_window_token(
            index,
            ChatHostWireCommand::WindowControl {
                request: WindowSessionCommand::Pick,
            },
            Some(token),
        )
    }

    pub(super) fn window_control_is_presented(&self) -> bool {
        self.window_control_identity() == self.presented_window_control
            && self
                .window_control_ready_at
                .is_none_or(|deadline| seeddesk_core::clock::behaviour() >= deadline)
    }

    pub(super) fn window_control_identity(&self) -> Option<(String, u64, bool, u64)> {
        if self.active_pending_diagnostic().is_some()
            || self.active_pending_soak().is_some()
            || self.active_pending_prepared_chat().is_some()
        {
            return None;
        }
        let state = self.active_entry()?.shared.window_control.as_ref()?;
        if let Some(window) = &state.pending {
            Some((state.session.clone(), window.window, false, state.epoch))
        } else if self.window_control_open {
            Some((
                state.session.clone(),
                0,
                state.phase == "paused",
                state.epoch,
            ))
        } else {
            None
        }
    }

    /// Returns the tint the chat at `index` already wears, or the first tint unused by other active
    /// sessions so concurrent sessions never collide while sessions <= colours.
    pub(super) fn window_tint_for(&self, index: usize) -> u8 {
        let worn = |entry: &ChatEntry| {
            entry
                .shared
                .window_control
                .as_ref()
                .filter(|status| status.holds_a_grant() && !status.label.is_empty())
                .map(|status| status.tint)
                // Allowed, and not yet in a status this window has read.
                .or(entry.shared.window_tint_offered)
        };
        if let Some(tint) = self.chats.get(index).and_then(worn) {
            return tint;
        }
        let taken = self
            .chats
            .iter()
            .enumerate()
            .filter(|(other, _)| *other != index)
            .filter_map(|(_, entry)| worn(entry))
            .collect::<std::collections::BTreeSet<_>>();
        (0..seeddesk_core::window_access::TINTS)
            .find(|tint| !taken.contains(tint))
            .unwrap_or(0)
    }

    /// Sends a chat's new title to the windows it controls, once the person
    /// renamed it: their badges say what its row says. A label already on its
    /// way is not sent again until the broker's status shows another one.
    pub(super) fn relabel_controlled_windows(&mut self) {
        if !self.chats.has_controlled_windows() {
            self.readiness.window_labels_revision = self.chats.controlled_windows_revision();
            return;
        }
        for index in self.chats.controlled_window_indices() {
            let entry = &self.chats[index];
            let Some(status) = entry
                .shared
                .window_control
                .as_ref()
                .filter(|status| status.holds_a_grant() && !status.label.is_empty())
            else {
                continue;
            };
            let label = seeddesk_core::window_access::badge_label(&entry.chat.title());
            if label == status.label {
                // Arrived, so the same title may be sent again after another.
                if entry.shared.window_label_sent.is_some() {
                    self.chats[index].shared.window_label_sent = None;
                }
                continue;
            }
            if label.is_empty() || entry.shared.window_label_sent.as_deref() == Some(label.as_str())
            {
                continue;
            }
            let tint = status.tint;
            self.chats[index].shared.window_label_sent = Some(label.clone());
            // A rename is no decision about the window, so it supersedes
            // none of the person's that may still be on its way.
            let token = self.chats[index].shared.latest_window_control_token;
            if let Err(error) = self.request_private_chat_host_with_window_token(
                index,
                ChatHostWireCommand::WindowControl {
                    request: WindowSessionCommand::Label { label, tint },
                },
                token,
            ) {
                let _ = diagnostic_line(format!(
                    "mutator_window_label_failed chat={} reason={}\n",
                    self.chats[index].identity(),
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
            }
        }
        self.readiness.window_labels_revision = self.chats.controlled_windows_revision();
    }

    /// Tells a chat's host that its first `presses` badge presses brought the
    /// chat forward. A request that cannot be made is made again after the
    /// host's next snapshot, which still shows them unanswered.
    pub(super) fn answer_window_badge(&mut self, identity: &str, presses: u64) {
        let Some(index) = self.chats.index_of(identity) else {
            return;
        };
        if let Err(error) = self
            .request_private_chat_host(index, ChatHostWireCommand::WindowBadgeAnswered { presses })
        {
            let _ = diagnostic_line(format!(
                "mutator_window_badge_unapplied chat={identity} command=window_badge_answered reason={}\n",
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
        }
    }

    pub(super) fn window_control_panel_is_open(&self) -> bool {
        self.active_entry()
            .and_then(|entry| entry.shared.window_control.as_ref())
            .is_some_and(|state| state.pending.is_some() || self.window_control_open)
    }

    pub(super) fn press_take_over(&mut self) {
        if !self.takeover_is_offered() {
            return;
        }
        let has_access = self
            .active_entry()
            .and_then(|entry| entry.shared.window_control.as_ref())
            .is_some_and(|state| !state.windows.is_empty());
        if has_access {
            self.window_control_open = !self.window_control_open;
            self.frames.invalidate();
        } else {
            self.press_takeover_action(TakeoverAction::Pick);
        }
    }

    pub(super) fn press_takeover_action(&mut self, action: TakeoverAction) {
        let Some(index) = self.active_chat else {
            return;
        };
        if action == TakeoverAction::Close {
            self.window_control_open = false;
            self.frames.invalidate();
            return;
        }
        if !self.takeover_is_offered() {
            return;
        }
        if matches!(action, TakeoverAction::Allow | TakeoverAction::Resume) {
            let Some(identity) = self.window_control_identity() else {
                return;
            };
            // Only a card that has been on screen may be answered: a press
            // queued before the card was drawn must not hand a window over.
            if !self.window_control_is_presented() {
                return;
            }
            let (_, window, resume, _) = identity;
            if resume != (action == TakeoverAction::Resume) {
                return;
            }
            let request = if resume {
                WindowSessionCommand::Resume
            } else {
                let tint = self.window_tint_for(index);
                self.chats[index].shared.window_tint_offered = Some(tint);
                WindowSessionCommand::Confirm {
                    window,
                    label: seeddesk_core::window_access::badge_label(
                        &self.chats[index].chat.title(),
                    ),
                    tint,
                }
            };
            if let Err(error) = self
                .request_private_chat_host(index, ChatHostWireCommand::WindowControl { request })
            {
                self.report_chat_failure(
                    index,
                    format!("Window control could not be confirmed: {error:#}"),
                );
            }
            self.frames.invalidate();
            return;
        }
        let request = match action {
            TakeoverAction::Pick => WindowSessionCommand::Pick,
            TakeoverAction::Stop => WindowSessionCommand::Operate {
                request: WindowOperation::Release,
            },
            TakeoverAction::Dismiss => {
                let Some(window) = self.chats[index]
                    .shared
                    .window_control
                    .as_ref()
                    .and_then(|state| state.pending.as_ref())
                    .map(|window| window.window)
                else {
                    return;
                };
                WindowSessionCommand::Dismiss { window }
            }
            TakeoverAction::Allow | TakeoverAction::Resume | TakeoverAction::Close => return,
        };
        self.window_control_open = false;
        let result = if action == TakeoverAction::Pick {
            self.request_window_control_pick(index)
        } else {
            self.request_private_chat_host(index, ChatHostWireCommand::WindowControl { request })
        };
        if let Err(error) = result {
            self.report_chat_failure(index, format!("Window control is unavailable: {error:#}"));
        }
        self.frames.invalidate();
    }
}
