use super::*;

impl Mutator {
    /// True when multi-selected chats are visible; opening a content panel overlays and hides the
    /// selection without clearing it.
    pub(crate) fn multi_selection_shown(&self) -> bool {
        self.chat_selection.is_multiple() && !self.content_panel_open()
    }

    /// Returns selected chat indices in sidebar order, followed by any unlisted selected chats in
    /// selection order (empty unless multiple are selected).
    pub(crate) fn selected_chat_indices(&self) -> Vec<usize> {
        if !self.chat_selection.is_multiple() {
            return Vec::new();
        }
        let listed: Vec<&str> = self
            .visible_chats()
            .into_iter()
            .map(|index| self.chats[index].identity())
            .collect();
        in_listed_order(&listed, self.chat_selection.chats.clone())
            .iter()
            .filter_map(|identity| self.chats.index_of(identity))
            .collect()
    }

    pub(crate) fn shown_chat_indices(&self) -> Vec<usize> {
        if self.multi_selection_shown() {
            self.selected_chat_indices()
        } else {
            self.active_chat.into_iter().collect()
        }
    }

    /// True when batch header controls (Stop, Settings) are shown: requires multi-selection visible
    /// with no modal picker or template dialog open.
    pub(crate) fn selection_controls_offered(&self) -> bool {
        self.multi_selection_shown() && self.picker.is_none() && self.template_dialog.is_none()
    }

    /// True when at least one shown chat's agent is running; pressing Stop halts all running
    /// selected agents.
    pub(crate) fn header_stop_is_offered(&self) -> bool {
        !self.content_panel_open()
            && self
                .shown_chat_indices()
                .into_iter()
                .any(|index| self.chats[index].agent_is_running())
    }

    /// Whether the chat at `index` is one of several selected chats, whose
    /// conversation keeps everything an open conversation keeps.
    pub(crate) fn chat_is_multi_selected(&self, index: usize) -> bool {
        self.chat_selection.is_multiple()
            && self
                .chats
                .get(index)
                .is_some_and(|entry| self.chat_selection.contains(entry.identity()))
    }

    /// What a Control or Shift press measures itself against: every selected
    /// chat while several are, the open chat while one is on screen, and
    /// nothing while a panel owns the content column.
    fn chats_selected_now(&self) -> Vec<String> {
        if self.chat_selection.is_multiple() {
            return self.chat_selection.chats.clone();
        }
        if self.content_panel_open() {
            return Vec::new();
        }
        self.active_chat
            .map(|index| vec![self.chats[index].identity().to_owned()])
            .unwrap_or_default()
    }

    /// Carry out one press on a chat row that held Control, Shift, or both,
    /// as a file manager would. A press that leaves one chat selected opens
    /// it like any click; one that leaves several shows them side by side.
    pub(super) fn press_chat_row_selection(&mut self, index: usize, press: ChatRowPress) {
        let Some(pressed) = self
            .chats
            .get(index)
            .map(|entry| entry.identity().to_owned())
        else {
            return;
        };
        let listed: Vec<String> = self
            .visible_chats()
            .into_iter()
            .map(|index| self.chats[index].identity().to_owned())
            .collect();
        let listed: Vec<&str> = listed.iter().map(String::as_str).collect();
        let selected = self.chats_selected_now();
        let anchor = self.chat_selection.anchor.clone().or_else(|| {
            self.active_chat
                .map(|index| self.chats[index].identity().to_owned())
        });
        let mut next =
            chat_selection_after_press(&listed, &selected, anchor.as_deref(), &pressed, press);
        // A chat whose durable record has not appeared yet cannot be shown,
        // here any more than on its own.
        next.chats.retain(|identity| {
            self.chats.iter().any(|entry| {
                entry.identity() == identity
                    && !entry.chat.deleting
                    && !matches!(
                        entry.shared.liveness,
                        SharedLiveness::PreparedChatPending { .. }
                    )
            })
        });
        if next.chats.len() > 1 {
            self.show_selected_chats(next);
            return;
        }
        let only = next.chats.first().cloned().unwrap_or(pressed);
        self.chat_selection = ChatSelection {
            chats: Vec::new(),
            anchor: next.anchor,
        };
        if let Some(index) = self.chats.iter().position(|entry| entry.identity() == only) {
            self.close_picker();
            if self.active_chat == Some(index) && !self.content_panel_open() {
                // The chat that stays selected is already the open one, but
                // the panes that were around it are gone.
                self.frames.invalidate();
            } else {
                self.select_chat(index);
            }
        }
    }

    /// Show the chats `selection` names side by side, with one message field
    /// below them that writes to all of them.
    pub(super) fn show_selected_chats(&mut self, selection: ChatSelection) {
        self.close_picker();
        self.close_template_dialog();
        self.close_chat_menu();
        self.close_chat_settings_menu();
        self.close_wishlist();
        self.flake_hunt = None;
        self.close_release_gate();
        *self.test_jobs = None;
        self.close_chat_search();
        self.manager_open = false;
        self.manager_detail = None;
        self.settings_open = false;
        self.notice = None;
        let count = selection.chats.len();
        self.chat_selection = selection;
        // There is no selection among the selected: no chat is the open one
        // while several are shown, so nothing that acts on the open chat acts
        // on one of them behind the reader's back.
        self.transition_active_chat(None);
        for index in self.selected_chat_indices() {
            self.show_restored_draft_notice(index);
            self.chats[index].shared.retry_refused_startup();
            self.chats[index].shared.probe_requested = true;
            self.chats[index].chat.follow_newest_after_reader_action();
            self.request_transcript_restore(index);
        }
        self.enforce_ui_projection_budget(None);
        self.sync_broadcast_agent();
        self.restart_caret();
        self.frames.invalidate();
        let density = self
            .chat_panes()
            .map_or("none", |(density, _)| density.diagnostic_name());
        let _ = diagnostic_line(format!(
            "mutator_chats_selected count={count} density={density}\n"
        ));
    }

    /// Forget a selection of several chats, because one chat was opened on
    /// its own. `opened` becomes the anchor the next Shift press measures
    /// from.
    pub(super) fn end_chat_selection(&mut self, opened: Option<String>) {
        if self.chat_selection.is_multiple() {
            self.frames.invalidate();
        }
        self.chat_selection = ChatSelection {
            chats: Vec::new(),
            anchor: opened.or_else(|| self.chat_selection.anchor.take()),
        };
    }

    /// Take `identity` out of the selection, because its chat left the list
    /// it was selected in. Once a single chat is left it is simply the open
    /// one, which is what a selection of one is everywhere else.
    pub(super) fn deselect_chat(&mut self, identity: &str) {
        if !self.chat_selection.contains(identity) {
            return;
        }
        self.chat_selection.chats.retain(|chat| chat != identity);
        if self.chat_selection.anchor.as_deref() == Some(identity) {
            self.chat_selection.anchor = self.chat_selection.chats.first().cloned();
        }
        self.frames.invalidate();
        if self.chat_selection.chats.len() > 1 {
            self.sync_broadcast_agent();
            return;
        }
        let remaining = self.chat_selection.chats.pop();
        if let Some(index) = remaining.and_then(|identity| {
            self.chats
                .iter()
                .position(|entry| entry.identity() == identity)
        }) {
            if self.content_panel_open() {
                // The panel standing over the content column stays; the chat
                // is simply the open one underneath it.
                self.remap_active_chat_after_permutation(Some(index));
                self.request_transcript_restore(index);
            } else {
                self.select_chat(index);
            }
        }
    }

    /// Layout rect for multi-selection panes: between header/notices and the shared input (plus the
    /// model-button row when any selected chat is mixed).
    pub(crate) fn chat_panes_area(&self) -> Area {
        let width = i32::try_from(self.width).unwrap_or(i32::MAX);
        let height = i32::try_from(self.height).unwrap_or(i32::MAX);
        let (top, bottom) = transcript_band(
            height,
            self.content_top(),
            self.broadcast.agent.is_mixed(),
            self.field_rows(),
        );
        Area {
            x: self.sidebar_width,
            y: top,
            width: width.saturating_sub(self.sidebar_width).max(1),
            height: bottom.saturating_sub(top).max(1),
        }
    }

    /// Every pane this frame shows and how tightly they are drawn, or `None`
    /// while the content column shows no selection. Drawing and every press
    /// in the panes read this one answer, so a press lands on what was drawn.
    pub(crate) fn chat_panes(&self) -> Option<(PaneDensity, Vec<ChatPaneView>)> {
        if !self.multi_selection_shown() {
            return None;
        }
        let chats = self.selected_chat_indices();
        let grid = chat_pane_grid(self.chat_panes_area(), chats.len());
        let indices = self.chats.maintenance_indices();
        let states = self.maintained_attention_states();
        let wanting = self.attention_chats();
        let panes = chats
            .iter()
            .zip(grid.panes)
            .map(|(&chat, pane)| {
                let waiting = indices
                    .binary_search(&chat)
                    .ok()
                    .and_then(|position| states.get(position))
                    .is_some_and(|state| state.pending_confirmation || state.pending_question);
                ChatPaneView {
                    chat,
                    layout: chat_pane_layout(pane, grid.density, waiting),
                    wants_attention: wanting.contains(&chat),
                    thinking: self
                        .thinking_step
                        .filter(|_| self.chats[chat].agent_is_working()),
                }
            })
            .collect();
        Some((grid.density, panes))
    }

    pub(crate) fn chat_pane(&self, index: usize) -> Option<(PaneDensity, ChatPaneView)> {
        let (density, panes) = self.chat_panes()?;
        panes
            .into_iter()
            .find(|pane| pane.chat == index)
            .map(|pane| (density, pane))
    }

    pub(crate) fn chat_pane_at(&self, position: (f64, f64)) -> Option<(PaneDensity, ChatPaneView)> {
        let (density, panes) = self.chat_panes()?;
        panes
            .into_iter()
            .find(|pane| pane.layout.pane.contains(position.0, position.1))
            .map(|pane| (density, pane))
    }

    /// Caller must have the pane's density in effect, as must everything reading the returned
    /// layout.
    pub(crate) fn pane_transcript_layout(&self, pane: &ChatPaneView) -> Arc<TranscriptLayout> {
        let entry = &self.chats[pane.chat];
        let geometry = pane_transcript_geometry(chat_pane_band(pane), entry.chat.agent.is_mixed());
        layout_transcript(
            &self.font,
            &entry.chat,
            geometry.sidebar,
            geometry.width,
            geometry.height,
            geometry.content_top,
            pane.thinking.is_some(),
            chat_background_tasks_block(entry),
            geometry.rows,
            self.scale,
        )
    }

    /// Hit-tests multi-selection targets (shared field/edge, model buttons, pane title/waiting
    /// strip, folded Open message button); the rest of a pane absorbs clicks as a no-op.
    pub(super) fn multi_selection_target(&self, position: (f64, f64)) -> Option<ClickTarget> {
        let (x, y) = position;
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let width = i32::try_from(self.width).unwrap_or(i32::MAX);
        let height = i32::try_from(self.height).unwrap_or(i32::MAX);
        let handover = self.broadcast.agent.is_mixed();
        let rows = self.field_rows();
        if message_field_edge_band(self.sidebar_width, width, height, rows, handover).contains(x, y)
        {
            return Some(ClickTarget::MessageFieldEdge);
        }
        if message_field_area(self.sidebar_width, width, height, rows).contains(x, y) {
            return Some(ClickTarget::MessageField);
        }
        if handover {
            if let Some(model) = handover_target(
                position,
                self.sidebar_width,
                width,
                height,
                rows,
                &self.shown_handover_models().unwrap_or_default(),
            ) {
                return Some(ClickTarget::HandTurn(model));
            }
        }
        let (density, pane) = self.chat_pane_at(position)?;
        if pane.layout.title.contains(x, y)
            || pane
                .layout
                .waiting
                .is_some_and(|strip| strip.contains(x, y))
        {
            return Some(ClickTarget::ChatPane(pane.chat));
        }
        if let Some(block) = self.pane_open_message_at(density, &pane, position) {
            return Some(ClickTarget::PaneOpenMessage {
                chat: pane.chat,
                block,
            });
        }
        Some(ClickTarget::PaneBody)
    }

    /// The folded message whose **Open message** control a pane draws under
    /// `position`, while it draws one there.
    fn pane_open_message_at(
        &self,
        density: PaneDensity,
        pane: &ChatPaneView,
        position: (f64, f64),
    ) -> Option<usize> {
        let chat = &self.chats[pane.chat].chat;
        with_pane_density(density, || {
            let layout = self.pane_transcript_layout(pane);
            let geometry = pane_transcript_geometry(chat_pane_band(pane), chat.agent.is_mixed());
            let found = layout
                .visible_blocks(layout.offset_from_end(chat.scroll))
                .find(|&(index, top)| {
                    layout
                        .blocks
                        .get(index)
                        .filter(|block| block.shortened)
                        .and_then(|block| {
                            BandControl::showing(
                                open_message_button_area(
                                    geometry.sidebar,
                                    geometry.width,
                                    block,
                                    top + bubble_block_drop(),
                                ),
                                layout.band_top,
                                layout.band_bottom,
                            )
                        })
                        .is_some_and(|control| control.shown.contains(position.0, position.1))
                })
                .map(|(index, _)| index);
            found
        })
    }

    /// Open the chat a pane shows on its own, as a press on its title or its
    /// waiting strip does: the selection ends and that chat is the open one.
    pub(super) fn open_pane_chat(&mut self, index: usize) {
        if index >= self.chats.len() {
            return;
        }
        let _ = diagnostic_line(format!(
            "mutator_chat_pane_opened chat={}\n",
            self.chats[index].identity()
        ));
        self.select_chat(index);
    }

    /// Scroll the conversation a pane shows by `pixels`, as the wheel over it
    /// does. Each pane scrolls on its own.
    pub(super) fn scroll_pane(&mut self, position: (f64, f64), pixels: i32) -> bool {
        let Some((density, pane)) = self.chat_pane_at(position) else {
            return false;
        };
        if !pane.layout.transcript.contains(position.0, position.1) {
            return false;
        }
        let scrolled = with_pane_density(density, || {
            self.pane_transcript_layout(&pane)
                .scrolled(self.chats[pane.chat].chat.scroll, pixels)
        });
        if scrolled != self.chats[pane.chat].chat.scroll {
            self.chats[pane.chat].chat.scroll = scrolled;
            self.frames.invalidate();
        }
        true
    }

    /// Returns the backing draft for the message field in priority order: shared multi-selection
    /// broadcast, active question-card answer, or the open chat.
    pub(crate) fn field_chat(&self) -> Option<&Chat> {
        if self.multi_selection_shown() {
            Some(&self.broadcast)
        } else if let Some(panel) = self.active_question_panel() {
            Some(panel.field())
        } else {
            self.active_entry().map(|entry| &entry.chat)
        }
    }

    pub(crate) fn field_chat_mut(&mut self) -> Option<&mut Chat> {
        if self.multi_selection_shown() {
            Some(&mut self.broadcast)
        } else if self.active_question_panel().is_some() {
            self.active_question_panel_mut()
                .map(super::questions::QuestionPanel::field_mut)
        } else {
            let index = self.active_chat?;
            self.chats.get_mut(index).map(|entry| &mut entry.chat)
        }
    }
}
