use super::*;

impl Mutator {
    pub(super) fn open_flake_gate(&mut self) {
        let Some(entry) = self.active_entry() else {
            return;
        };
        if entry.flake_gate().is_none() {
            return;
        }
        let chat = entry.identity().to_owned();
        self.close_picker();
        self.close_template_dialog();
        self.close_chat_menu();
        self.close_changed_files();
        self.close_picture_viewer();
        self.close_find();
        self.cancel_chat_rename();
        self.flake_gate_panel = Some(FlakeGatePanel {
            chat,
            ..FlakeGatePanel::default()
        });
        self.held_key = None;
        self.frames.invalidate();
    }

    pub(super) fn close_flake_gate(&mut self) {
        if self.flake_gate_panel.take().is_some() {
            self.frames.invalidate();
        }
    }

    /// Returns the panel only while the active chat matches it, preventing a user from signing off
    /// on one chat's tests while viewing another.
    pub(super) fn active_flake_gate(&self) -> Option<(&FlakeGatePanel, &FlakeGateWire)> {
        let panel = self.flake_gate_panel.as_ref()?;
        let entry = self.active_entry()?;
        if entry.identity() != panel.chat {
            return None;
        }
        Some((panel, entry.flake_gate()?))
    }

    /// Where the status line stands while it names the Flake Gate, which is
    /// also the control that opens the panel.
    pub(super) fn flake_gate_status_area(&self) -> Option<Area> {
        let entry = self.active_entry()?;
        entry.flake_gate_status()?;
        Some(header_status_line_area(
            self.sidebar_width,
            self.width,
            self.restart_control_state().is_some(),
        ))
    }

    /// Where one test's sign-off control is drawn, for the inspector and for
    /// nothing else: a press is routed by the same layout at the moment it
    /// lands.
    pub(super) fn flake_sign_off_row_area(&self, check: usize) -> Option<Area> {
        let (panel, gate) = self.active_flake_gate()?;
        let layout = flake_gate_layout(self.sidebar_width, self.width, self.height);
        let rows = flake_gate_rows(gate);
        let row = rows
            .iter()
            .position(|row| *row == FlakeGateRow::Check(check))?;
        Some(layout.sign_off_area(layout.visible_row_area(&rows, panel.scroll, row)?))
    }

    /// The panel row the pointer rests on, which alone is drawn lit.
    pub(super) fn hovered_flake_gate_row(&self) -> Option<usize> {
        let position = self.pointer_position?;
        let (panel, gate) = self.active_flake_gate()?;
        let layout = flake_gate_layout(self.sidebar_width, self.width, self.height);
        layout.row_at(position, &flake_gate_rows(gate), panel.scroll)
    }

    pub(super) fn move_flake_gate_highlight(&mut self, delta: i32) {
        let Some(rows) = self
            .active_flake_gate()
            .map(|(_, gate)| flake_gate_rows(gate).len())
        else {
            return;
        };
        let Some(panel) = self.flake_gate_panel.as_mut() else {
            return;
        };
        if rows == 0 {
            return;
        }
        let moved = i64::from(i32::try_from(panel.highlighted).unwrap_or(i32::MAX))
            .saturating_add(i64::from(delta))
            .clamp(0, i64::try_from(rows - 1).unwrap_or(0));
        panel.highlighted = usize::try_from(moved).unwrap_or(0);
        panel.scroll = panel
            .scroll
            .min(panel.highlighted)
            .max(panel.highlighted.saturating_sub(FLAKE_GATE_KEYBOARD_ROWS));
        self.frames.invalidate();
    }

    pub(super) fn scroll_flake_gate(&mut self, rows: i32) {
        let Some(total) = self
            .active_flake_gate()
            .map(|(_, gate)| flake_gate_rows(gate).len())
        else {
            return;
        };
        let Some(panel) = self.flake_gate_panel.as_mut() else {
            return;
        };
        let moved = i64::try_from(panel.scroll)
            .unwrap_or(0)
            .saturating_add(i64::from(rows))
            .clamp(0, i64::try_from(total.saturating_sub(1)).unwrap_or(0));
        let moved = usize::try_from(moved).unwrap_or(0);
        if panel.scroll != moved {
            panel.scroll = moved;
            self.frames.invalidate();
        }
    }

    /// Snapshots the current projection's test contents into a frozen sign-off card for one test or
    /// all pending tests; decides nothing yet and aborts if the underlying tests change.
    pub(super) fn begin_flake_sign_off(&mut self, check: Option<usize>, scope: FlakeSignOffScope) {
        // A chat's card already standing keeps the window until it is
        // answered: the sign-off card never opens over it, where it would
        // hide the card the person is reading.
        if self
            .selected_approval_card()
            .is_some_and(|card| card != ApprovalCard::FlakeSignOff)
        {
            return;
        }
        let Some((panel, gate)) = self.active_flake_gate() else {
            return;
        };
        let chat = panel.chat.clone();
        let targets: Vec<FlakeSignOffTarget> = match check {
            Some(index) => gate
                .checks
                .get(index)
                .filter(|check| check.standing.can_be_signed_off())
                .into_iter()
                .map(sign_off_target_for)
                .collect(),
            None => gate.signable().map(sign_off_target_for).collect(),
        };
        if targets.is_empty() {
            return;
        }
        self.pending_flake_sign_off = Some(FlakeSignOffRequest::new(chat, targets, scope));
        self.flake_sign_off_scroll = None;
        self.held_key = None;
        self.frames.invalidate();
    }

    pub(super) fn flake_sign_off_scroll(&self) -> i32 {
        let Some(request) = &self.pending_flake_sign_off else {
            return 0;
        };
        self.flake_sign_off_scroll
            .as_ref()
            .filter(|(digest, _)| *digest == request.digest)
            .map_or(0, |(_, offset)| *offset)
    }

    pub(super) fn cancel_flake_sign_off(&mut self) {
        if self.pending_flake_sign_off.take().is_some() {
            self.frames.invalidate();
        }
    }

    /// Whether the card the person is about to answer is the one this window
    /// has actually drawn for them.
    pub(super) fn flake_sign_off_is_presented(&self) -> bool {
        self.pending_flake_sign_off
            .as_ref()
            .map(|request| request.digest.clone())
            == self.presented_flake_sign_off
    }

    pub(super) fn confirm_flake_sign_off(&mut self) {
        let Some(request) = self.pending_flake_sign_off.clone() else {
            return;
        };
        if !self.flake_sign_off_is_presented() {
            // A host snapshot and an already-queued press can arrive in the
            // same UI turn. A press must not settle tests out of a card the
            // person has not seen yet.
            self.notice = Some(Notice::navigation_text(
                "notice.nothing_was_signed_off_wait_for_the_card_to_appe_920d87",
            ));
            self.frames.invalidate();
            return;
        }
        let Some(index) = self
            .chats
            .iter()
            .position(|entry| entry.identity() == request.chat)
        else {
            return;
        };
        // Re-verifies the frozen card against current tests because the agent may edit them while
        // the user reads; never signs off on changed content.
        if !self.chats[index]
            .flake_gate()
            .is_some_and(|gate| request.still_matches(gate))
        {
            self.pending_flake_sign_off = None;
            self.notice = Some(Notice::navigation_text(
                "notice.nothing_was_signed_off_these_tests_changed_while_505516",
            ));
            self.frames.invalidate();
            return;
        }
        self.send_flake_sign_off(&request.chat);
    }

    pub(super) fn send_flake_sign_off(&mut self, chat_identity: &str) {
        let Some(request) = self.pending_flake_sign_off.take() else {
            return;
        };
        let Some(index) = self
            .chats
            .iter()
            .position(|entry| entry.identity() == chat_identity)
        else {
            return;
        };
        if let Err(error) = self.request_private_chat_host(
            index,
            ChatHostWireCommand::FlakeSignOff {
                targets: request.targets,
                scope: request.scope,
            },
        ) {
            self.report_chat_failure(index, format!("Nothing was signed off: {error:#}"));
        }
        self.frames.invalidate();
    }
}

/// How far from the panel's top edge the keyboard keeps the row it is on.
const FLAKE_GATE_KEYBOARD_ROWS: usize = 6;

fn sign_off_target_for(check: &FlakeCheckWire) -> FlakeSignOffTarget {
    FlakeSignOffTarget {
        identity: check.identity.clone(),
        fingerprint: check.fingerprint.clone(),
        name: check.name.clone(),
    }
}
