use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PreparationAdmission {
    Queued,
    Deferred,
    Refused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PreparationCompletion {
    Durable,
    Failed,
}

/// Receipts belong to one shared-field submission and stable destination identities.
/// The field owns the text until every selected destination owns its own copy.
pub(super) struct BroadcastAttempt {
    id: uuid::Uuid,
    revision: u64,
    projection: crate::DraftContentSnapshot,
    destinations: BTreeSet<String>,
    received: BTreeSet<String>,
    pending: BTreeSet<String>,
    deferred: BTreeMap<String, String>,
}

impl Mutator {
    pub(crate) fn broadcast_placeholder(&self) -> String {
        let count = self.selected_chat_indices().len();
        crate::localization::plural_message(
            if self.broadcast.agent.is_mixed() {
                "placeholder.broadcast.mixed"
            } else {
                "placeholder.broadcast"
            },
            count as u64,
            &[("count", &count.to_string())],
        )
    }

    /// Keeps the shared draft's kind in sync with the selection: treated as a mixed chat (with the
    /// model buttons row above it) iff any selected chat is mixed.
    pub(crate) fn sync_broadcast_agent(&mut self) {
        let mixed = self
            .selected_chat_indices()
            .iter()
            .any(|&index| self.chats[index].chat.agent.is_mixed());
        let agent = if mixed {
            ChatAgent::Mixed
        } else {
            ChatAgent::Single {
                model: AgentModel::ALL[0],
            }
        };
        if self.broadcast.agent != agent {
            self.broadcast.agent = agent;
            self.frames.invalidate();
        }
    }

    /// Whether the row of model buttons over the shared field can act: while
    /// any selected mixed chat could be handed the turn right now.
    pub(crate) fn broadcast_handover_offered(&self) -> bool {
        !self.broadcast_busy()
            && self.broadcast.agent.is_mixed()
            && self.selected_chat_indices().into_iter().any(|index| {
                self.chats[index].chat.agent.is_mixed() && self.handover_blocker_at(index).is_none()
            })
    }

    pub(super) fn handle_broadcast_key(&mut self, event: KeyEvent) {
        let alt_shortcut = self.modifiers.alt && !self.modifiers.ctrl && !self.modifiers.logo;
        let command = mutator_text_field_command(event.keysym, self.modifiers);
        match event.keysym {
            Keysym::Return | Keysym::KP_Enter if self.modifiers.shift => {
                self.edit_broadcast(|chat| chat.input_history.try_insert(&mut chat.input, '\n'));
            }
            Keysym::Return | Keysym::KP_Enter => self.send_to_selected_chats(),
            // Alt and an arrow walk the sidebar, which opens one chat on its
            // own, exactly as it does from any open chat.
            Keysym::Up | Keysym::Down if alt_shortcut => {
                self.step_chat_selection(event.keysym == Keysym::Down)
            }
            Keysym::Up | Keysym::Down => {
                self.move_input_caret_by_line(event.keysym == Keysym::Up, self.modifiers.shift)
            }
            Keysym::Home | Keysym::End => {
                let extend = self.modifiers.shift;
                let start = event.keysym == Keysym::Home;
                let whole_draft = self.modifiers.ctrl;
                let line = self.caret_line_bounds();
                let draft = &mut self.broadcast.input;
                match (start, whole_draft) {
                    (true, true) => draft.move_to_start(extend),
                    (false, true) => draft.move_to_end(extend),
                    (true, false) => draft.place_caret_position(
                        seeddesk_ui::text_layout::Caret {
                            byte: line.start,
                            affinity: seeddesk_ui::text_layout::Affinity::Leading,
                        },
                        extend,
                    ),
                    (false, false) => draft.place_caret_position(
                        seeddesk_ui::text_layout::Caret {
                            byte: line.end,
                            affinity: seeddesk_ui::text_layout::Affinity::Trailing,
                        },
                        extend,
                    ),
                }
                self.restart_caret();
            }
            _ if matches!(
                command,
                Some(TextFieldCommand::Edit(edit)) if edit.changes_text()
            ) =>
            {
                let Some(TextFieldCommand::Edit(edit)) = command else {
                    unreachable!();
                };
                self.edit_broadcast(|chat| chat.input_history.try_apply(&mut chat.input, edit));
            }
            _ if matches!(command, Some(TextFieldCommand::Edit(_))) => {
                let Some(TextFieldCommand::Edit(edit)) = command else {
                    unreachable!();
                };
                self.broadcast.input.apply(edit);
                self.restart_caret();
            }
            _ if command == Some(TextFieldCommand::Copy) => self.copy_broadcast_selection(false),
            _ if command == Some(TextFieldCommand::Cut) => self.copy_broadcast_selection(true),
            _ if command == Some(TextFieldCommand::Paste) => self.paste_into_broadcast(),
            _ if command == Some(TextFieldCommand::Undo) => {
                self.edit_broadcast(|chat| chat.input_history.try_undo(&mut chat.input));
            }
            _ if command == Some(TextFieldCommand::Redo) => {
                self.edit_broadcast(|chat| chat.input_history.try_redo(&mut chat.input));
            }
            _ if !self.modifiers.ctrl && !self.modifiers.alt && !self.modifiers.logo => {
                let Some(text) = event.utf8 else {
                    return;
                };
                self.edit_broadcast(|chat| {
                    for character in text.chars().filter(|character| !character.is_control()) {
                        chat.input_history.try_insert(&mut chat.input, character)?;
                    }
                    Ok::<(), anyhow::Error>(())
                });
            }
            _ => {}
        }
    }

    pub(super) fn edit_broadcast<T, E: std::fmt::Display>(
        &mut self,
        edit: impl FnOnce(&mut Chat) -> std::result::Result<T, E>,
    ) {
        if self.broadcast_busy() {
            return;
        }
        let before = match self.broadcast.draft_projection_snapshot() {
            Ok(before) => before,
            Err(error) => {
                self.set_navigation_notice_with_detail(
                    "notice.message_change_failed",
                    &[],
                    format!("{error:#}"),
                );
                self.frames.invalidate();
                return;
            }
        };
        if let Err(error) = edit(&mut self.broadcast) {
            self.notice = Some(Notice::navigation_detail(
                "notice.the_message_could_not_take_that_change_22b7d6",
                format!("{error}"),
            ));
        }
        if self.broadcast.input.text() != before.input.text()
            || self.broadcast.pictures.len() != before.pictures_len
        {
            self.broadcast.invalidate_draft_layout();
            if self.broadcast.input.text().is_empty() {
                self.broadcast_attempt = None;
            }
        }
        self.reveal_message_field_caret();
        self.restart_caret();
        self.frames.invalidate();
    }

    fn copy_broadcast_selection(&mut self, cut: bool) {
        let Some(text) =
            self.broadcast.input.selected_text().map(|text| {
                try_resolve_pictures_bounded(text, &self.broadcast.pictures, usize::MAX)
            })
        else {
            return;
        };
        let text = match text {
            Ok(text) => text,
            Err(error) => {
                self.notice = Some(Notice::navigation_detail(
                    "notice.could_not_copy_the_field_s_selection_eb78bb",
                    format!("{error:#}"),
                ));
                self.frames.invalidate();
                return;
            }
        };
        if !self.set_clipboard(text) {
            return;
        }
        if cut {
            self.edit_broadcast(|chat| chat.input_history.try_take_selection(&mut chat.input));
        }
    }

    fn paste_into_broadcast(&mut self) {
        if let Some(text) = self.owned_clipboard_text() {
            self.insert_broadcast_text(&text);
            return;
        }
        if let Err(PanelPasteRefusal::Reported(message)) = self.request_panel_clipboard_text(
            "mutator-selection-clipboard-reader",
            "message",
            SELECTED_CHATS_PASTE_TARGET,
        ) {
            self.notice = Some(message);
            self.frames.invalidate();
        }
    }

    pub(super) fn insert_broadcast_text(&mut self, text: &str) {
        let text = sanitize_pasted_message(text);
        if text.is_empty() {
            return;
        }
        if !self.multi_selection_shown() {
            return;
        }
        self.edit_broadcast(|chat| chat.input_history.try_paste(&mut chat.input, &text));
    }

    /// Inserts a sidebar-dragged chat as a badge at the caret in the shared field; sending writes
    /// it out as the same chat link in every selected chat reached.
    pub(super) fn attach_chat_link_to_selected_chats(&mut self, link: DraftChatLink) {
        let Some(mark) = next_picture_mark(&self.broadcast.pictures) else {
            self.notice = Some(Notice::navigation_text(
                "notice.this_message_already_carries_too_many_rich_items_c986a4",
            ));
            self.frames.invalidate();
            return;
        };
        let source = link.identity.clone();
        let item = self.chat_link_draft_item(mark, link);
        let mut attached = false;
        self.edit_broadcast(|draft| -> Result<()> {
            let named = try_attachment_message_text(&draft.input, &mark.to_string())?;
            draft
                .pictures
                .try_reserve(1)
                .context("reserve the dropped chat link")?;
            ensure!(
                draft.input_history.try_paste(&mut draft.input, &named)?,
                "it has no room left for the chat link"
            );
            draft.pictures.push(item);
            attached = true;
            Ok(())
        });
        if attached {
            let _ = diagnostic_line(format!(
                "mutator_chat_link_attached source={source} target=selected_chats count={}\n",
                self.selected_chat_indices().len()
            ));
        }
    }

    /// Applies each selected chat's Enter behavior (send, attach to unopened opening, or
    /// empty-Enter start ready openings) while leaving per-chat unsent drafts untouched. Refused
    /// chats retain the message in their own field and are named in the band.
    pub(super) fn send_to_selected_chats(&mut self) {
        if self.broadcast_busy() {
            return;
        }
        if self
            .notice
            .as_deref()
            .is_some_and(|notice| notice.starts_with("Not sent to "))
        {
            self.notice = None;
        }
        let text = match self.broadcast.try_draft_message() {
            Ok(text) => text,
            Err(error) => {
                self.notice = Some(Notice::navigation_detail(
                    "notice.send_retry",
                    format!("{error:#}"),
                ));
                self.frames.invalidate();
                return;
            }
        };
        let targets: Vec<String> = self
            .selected_chat_indices()
            .into_iter()
            .map(|index| self.chats[index].identity().to_owned())
            .collect();
        let linked = self.broadcast.draft_chat_links();
        if !text.is_empty() {
            let projection = match self.broadcast.draft_content_snapshot() {
                Ok(projection) => projection,
                Err(error) => {
                    self.notice = Some(Notice::navigation_detail(
                        "notice.send_retry",
                        format!("{error:#}"),
                    ));
                    self.frames.invalidate();
                    return;
                }
            };
            let revision = self.broadcast.draft_revision.get();
            if let Some(attempt) = self.broadcast_attempt.as_mut() {
                attempt.projection = projection;
                attempt.revision = revision;
                attempt.destinations.extend(targets.iter().cloned());
            } else {
                self.broadcast_attempt = Some(BroadcastAttempt {
                    id: uuid::Uuid::new_v4(),
                    revision,
                    projection,
                    destinations: targets.iter().cloned().collect(),
                    received: BTreeSet::new(),
                    pending: BTreeSet::new(),
                    deferred: BTreeMap::new(),
                });
            }
        }
        let mut reached = 0;
        for identity in &targets {
            if !text.is_empty()
                && self
                    .broadcast_attempt
                    .as_ref()
                    .is_some_and(|attempt| attempt.received.contains(identity))
            {
                continue;
            }
            let Some(index) = self
                .chats
                .iter()
                .position(|entry| entry.identity() == identity)
            else {
                continue;
            };
            if self.chats[index].prepared_deferred {
                self.report_chat_failure(index, "This chat's saved opening has not been loaded safely. The shared message stays in its field; nothing was replaced.".to_owned());
                continue;
            }
            let step = message_enter_step(
                self.chats[index].conversation_has_begun(),
                self.chats[index].chat.prepared_to_send().len(),
                &text,
            );
            if !text.is_empty() && matches!(step, EnterStep::Prepare | EnterStep::Send) {
                self.record_person_links(identity, linked.clone(), &text);
            }
            match step {
                EnterStep::Prepare => {
                    if text.is_empty() {
                        continue;
                    }
                    self.follow_newest_if_at_bottom(index);
                    self.note_person_wrote_to_child(index);
                    self.note_person_wrote_to_chat(index);
                    let attempt_id = self.broadcast_attempt.as_ref().unwrap().id;
                    let admission =
                        self.prepare_shared_text_keeping_draft(index, text.clone(), attempt_id);
                    let attempt = self.broadcast_attempt.as_mut().unwrap();
                    match admission {
                        PreparationAdmission::Queued => {
                            attempt.pending.insert(identity.clone());
                        }
                        PreparationAdmission::Deferred => {
                            attempt.pending.insert(identity.clone());
                            attempt.deferred.insert(identity.clone(), text.clone());
                        }
                        PreparationAdmission::Refused => {}
                    }
                }
                EnterStep::Start => {
                    self.follow_newest_if_at_bottom(index);
                    self.start_prepared_conversation(index);
                    reached += 1;
                }
                EnterStep::Send => {
                    if text.is_empty() {
                        continue;
                    }
                    self.follow_newest_if_at_bottom(index);
                    self.note_person_wrote_to_chat(index);
                    self.note_person_wrote_to_child(index);
                    let mut refusal = None;
                    let taken = match self.resolve_unknown_dispatch_command(index, &text) {
                        Some(taken) => taken,
                        None => {
                            self.submit_shared_text_keeping_draft(index, text.clone(), &mut refusal)
                        }
                    };
                    if taken {
                        self.broadcast_attempt
                            .as_mut()
                            .unwrap()
                            .received
                            .insert(identity.clone());
                        reached += 1;
                    }
                }
            }
        }
        let _ = diagnostic_line(format!(
            "mutator_selected_chats_sent chats={} reached={reached} bytes={}\n",
            targets.len(),
            text.len()
        ));
        self.settle_broadcast_attempt();
        self.restart_caret();
        self.frames.invalidate();
    }

    pub(crate) fn broadcast_busy(&self) -> bool {
        self.broadcast_attempt
            .as_ref()
            .is_some_and(|attempt| !attempt.pending.is_empty())
    }

    pub(super) fn finish_broadcast_preparation(
        &mut self,
        id: uuid::Uuid,
        identity: &str,
        completion: PreparationCompletion,
    ) {
        let Some(attempt) = self
            .broadcast_attempt
            .as_mut()
            .filter(|attempt| attempt.id == id)
        else {
            return;
        };
        if !attempt.pending.remove(identity) {
            return;
        }
        attempt.deferred.remove(identity);
        if completion == PreparationCompletion::Durable {
            attempt.received.insert(identity.to_owned());
        }
        self.settle_broadcast_attempt();
    }

    /// Issue a deferred preparation only after the earlier writer released its key.
    pub(super) fn progress_deferred_broadcast_preparations(&mut self) {
        let Some(attempt) = self.broadcast_attempt.as_mut() else {
            return;
        };
        let id = attempt.id;
        let ready: Vec<_> = attempt
            .deferred
            .keys()
            .filter(|identity| {
                !self
                    .workers
                    .filesystem
                    .pending(&format!("prepared:{identity}"))
            })
            .cloned()
            .collect();
        for identity in ready {
            let text = self
                .broadcast_attempt
                .as_mut()
                .unwrap()
                .deferred
                .remove(&identity)
                .unwrap();
            let admission = match self
                .chats
                .iter()
                .position(|entry| entry.identity() == identity)
            {
                Some(index) => self.prepare_shared_text_keeping_draft(index, text, id),
                None => PreparationAdmission::Refused,
            };
            if admission != PreparationAdmission::Queued {
                self.finish_broadcast_preparation(id, &identity, PreparationCompletion::Failed);
            }
        }
    }

    fn settle_broadcast_attempt(&mut self) {
        let Some(attempt) = self.broadcast_attempt.as_ref() else {
            return;
        };
        if !attempt.pending.is_empty() {
            return;
        }
        let missing: Vec<_> = attempt
            .destinations
            .iter()
            .filter(|identity| !attempt.received.contains(*identity))
            .filter(|identity| {
                !self.chat_selection.is_multiple() || self.chat_selection.chats.contains(*identity)
            })
            .filter_map(|identity| {
                self.chats
                    .iter()
                    .find(|entry| entry.identity() == identity)
                    .map(|entry| entry.chat.title())
            })
            .collect();
        if missing.is_empty() {
            if self
                .notice
                .as_deref()
                .is_some_and(|notice| notice.starts_with("Not sent to "))
            {
                self.notice = None;
            }
            if attempt.revision == self.broadcast.draft_revision.get()
                && self.broadcast.matches_draft_content(&attempt.projection)
            {
                self.broadcast.clear_draft();
                self.broadcast_attempt = None;
            }
        } else {
            self.notice = Some(Notice::navigation_plural(
                "notice.broadcast_missing",
                missing.len() as u64,
                &[("count", &missing.len().to_string())],
                Some(missing.join(", ")),
            ));
        }
        self.frames.invalidate();
    }

    /// Converts every selected mixed chat to a solo chat answered by `model` (matching its model
    /// menu); non-mixed selected chats are left unchanged.
    pub(super) fn convert_selected_chats_to_solo(&mut self, model: AgentModel) {
        let targets: Vec<String> = self
            .selected_chat_indices()
            .into_iter()
            .filter(|&index| self.chats[index].chat.agent.is_mixed())
            .map(|index| self.chats[index].identity().to_owned())
            .collect();
        for identity in &targets {
            if let Some(index) = self
                .chats
                .iter()
                .position(|entry| entry.identity() == identity)
            {
                self.convert_chat_to_solo(index, model);
            }
        }
        let _ = diagnostic_line(format!(
            "mutator_selected_chats_to_solo model={} chats={}\n",
            model.context_key(),
            targets.len()
        ));
        self.frames.invalidate();
    }

    /// Hands the next turn of every idle selected mixed chat to `model`; non-mixed chats and chats
    /// still answering keep their turn.
    pub(super) fn hand_selected_chats_to_model(&mut self, model: AgentModel) {
        let targets: Vec<String> = self
            .selected_chat_indices()
            .into_iter()
            .filter(|&index| {
                self.chats[index].chat.agent.is_mixed() && self.handover_blocker_at(index).is_none()
            })
            .map(|index| self.chats[index].identity().to_owned())
            .collect();
        let mut handed = 0_usize;
        for identity in &targets {
            let Some(index) = self
                .chats
                .iter()
                .position(|entry| entry.identity() == identity)
            else {
                continue;
            };
            self.follow_newest_if_at_bottom(index);
            match self.begin_handover(index, model) {
                Ok(()) => handed += 1,
                Err(error) => self.report_chat_failure(
                    index,
                    format!(
                        "{} could not be handed the turn: {error:#}",
                        model.full_label()
                    ),
                ),
            }
        }
        let _ = diagnostic_line(format!(
            "mutator_selected_chats_handed model={} chats={handed}\n",
            ChatAgent::chosen(model).diagnostic_model()
        ));
        self.frames.invalidate();
    }
}
