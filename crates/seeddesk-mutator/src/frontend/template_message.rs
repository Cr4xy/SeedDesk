//! Template chooser's auto-saving message field: edits write through immediately to local templates
//! for Use, Copy, and reopen.
//! Store saves are debounced by TEMPLATE_MESSAGE_SAVE_DELAY while typing and flushed immediately on
//! switching templates, using, or closing the chooser/window.
use super::state::UnsavedTemplateMessage;
use super::*;

impl TemplateMessageField {
    /// A field over `template`'s message, its caret at the start where the
    /// pane begins showing it.
    fn over(template: &ChatTemplate) -> Result<Self> {
        let mut text = String::new();
        text.try_reserve_exact(template.text.len())
            .context("reserve the template message")?;
        text.push_str(&template.text);
        let mut editor = Editor::with_text(text);
        editor.place_caret(0, false);
        Ok(Self {
            unsaved: false,
            layout: Box::default(),
            name: template.name.clone(),
            editor,
            history: EditHistory::default(),
            column: None,
            line_start: None,
            scroll: 0,
            paste_target: format!(
                "{TEMPLATE_MESSAGE_PASTE_TARGET_PREFIX}{}",
                uuid::Uuid::new_v4().simple()
            ),
        })
    }
}

impl Mutator {
    pub(super) fn template_message_layout(&self) -> Option<crate::TemplateMessageLayout> {
        let Some(TemplateDialog::Choosing { first_visible, .. }) = self.template_dialog.as_ref()
        else {
            return None;
        };
        crate::template_chooser_layout(
            self.sidebar_width,
            self.width,
            self.height,
            *first_visible,
            self.templates.len(),
        )
        .preview
        .map(crate::template_message_layout)
    }

    pub(super) fn writing_template_message(&self) -> bool {
        matches!(
            self.template_dialog,
            Some(TemplateDialog::Choosing { writing: true, .. })
        )
    }

    pub(super) fn template_message_retained(&self) -> bool {
        match &self.template_dialog {
            Some(TemplateDialog::Choosing {
                message: Some(field),
                ..
            }) if field.unsaved => self
                .unsaved_template_messages
                .get(&field.name)
                .is_some_and(|pending| pending.text.as_str() == field.editor.text()),
            _ => true,
        }
    }

    pub(super) fn sync_template_message(&mut self) {
        if !self.template_message_retained() {
            if let Some(TemplateDialog::Choosing {
                message: Some(field),
                highlighted,
                pointed,
                ..
            }) = self.template_dialog.as_mut()
            {
                let index = self
                    .templates
                    .iter()
                    .position(|template| template.name == field.name);
                *highlighted = index;
                *pointed = index;
            }
            return;
        }
        let shown = self
            .previewed_template()
            .and_then(|index| self.templates.get(index));
        let Some(TemplateDialog::Choosing {
            message,
            writing,
            error,
            ..
        }) = self.template_dialog.as_mut()
        else {
            return;
        };
        if message.as_ref().map(|field| field.name.as_str())
            == shown.map(|shown| shown.name.as_str())
            && message
                .as_ref()
                .zip(shown)
                .is_none_or(|(field, shown)| field.unsaved || field.editor.text() == shown.text)
        {
            return;
        }
        let left = message.take().is_some();
        *writing = false;
        *error = self.template_store_error.clone();
        if let Some(shown) = shown {
            match TemplateMessageField::over(shown) {
                Ok(mut field) => {
                    if let Some(unsaved) = self.unsaved_template_messages.get(&field.name) {
                        let mut text = String::new();
                        if let Err(problem) = text.try_reserve(unsaved.text.len()) {
                            *error =
                                Some(crate::ui::view::panels_localization::notice_with_heading(
                                    "dialog.error.show_unsaved",
                                    &[("problem", &format!("{}", problem))],
                                    None,
                                    "dialog.error.show_unsaved.overflow",
                                ));
                            return;
                        }
                        text.push_str(&unsaved.text);
                        field.unsaved = true;
                        field.editor = Editor::with_text(text);
                        field.editor.place_caret(0, false);
                        *error = unsaved.error.clone();
                    }
                    *message = Some(field);
                }
                Err(problem) => {
                    *error = Some(crate::ui::view::panels_localization::notice_with_heading(
                        "dialog.error.show_message",
                        &[("problem", &format!("{:#}", problem))],
                        None,
                        "dialog.error.show_message.overflow",
                    ));
                }
            }
        }
        if matches!(self.pointer_drag, Some(DragTarget::TemplateMessage(_))) {
            self.pointer_drag = None;
        }
        if left {
            self.flush_template_message_save();
        }
        self.restart_caret();
    }

    /// Give the message field the keyboard, with its caret where it stood.
    /// The pane keeps the template it is writing from here on, whatever the
    /// pointer crosses, and Enter uses that template.
    pub(super) fn begin_template_message_writing(&mut self) {
        self.take_template_message_keyboard();
        self.restart_caret();
    }

    /// Defers caret reveal so a click places the caret on visible rows before scrolling.
    fn take_template_message_keyboard(&mut self) {
        let shown = self.previewed_template();
        if shown
            .and_then(|index| self.templates.get(index))
            .is_some_and(|template| template.read_only)
        {
            return;
        }
        let Some(TemplateDialog::Choosing {
            highlighted,
            pointed,
            message: Some(_),
            writing,
            ..
        }) = self.template_dialog.as_mut()
        else {
            return;
        };
        if *writing {
            return;
        }
        *writing = true;
        *highlighted = shown;
        *pointed = None;
        self.held_key = None;
        self.clamp_template_choice();
        let _ = diagnostic_line("mutator_template_message_writing\n".to_owned());
    }

    /// Hand the keyboard back to the rows. The field stays where it is, over
    /// the same template, until the pane shows another one.
    pub(super) fn end_template_message_writing(&mut self) {
        let Some(TemplateDialog::Choosing {
            message, writing, ..
        }) = self.template_dialog.as_mut()
        else {
            return;
        };
        if !*writing {
            return;
        }
        *writing = false;
        if let Some(field) = message.as_mut() {
            field.history.run = None;
            field.column = None;
        }
        self.held_key = None;
        self.restart_caret();
    }

    /// Multiline editor keys: Shift+Enter inserts a newline, bare Enter uses the selected template,
    /// and Tab returns keyboard focus to the template rows.
    pub(super) fn handle_template_message_key(&mut self, event: KeyEvent) {
        let command = mutator_text_field_command(event.keysym, self.modifiers);
        let extend = self.modifiers.shift;
        let navigation = !self.modifiers.alt && !self.modifiers.logo;
        let vertical = navigation
            && matches!(
                event.keysym,
                Keysym::Up | Keysym::Down | Keysym::Page_Up | Keysym::Page_Down
            );
        if !vertical {
            if let Some(TemplateDialog::Choosing {
                message: Some(field),
                ..
            }) = self.template_dialog.as_mut()
            {
                field.column = None;
            }
        }
        match event.keysym {
            Keysym::Tab | Keysym::ISO_Left_Tab => self.end_template_message_writing(),
            Keysym::Return | Keysym::KP_Enter if extend => {
                self.insert_template_message_text("\n", true);
            }
            Keysym::Return | Keysym::KP_Enter => {
                if let Some(index) = self.previewed_template() {
                    self.use_template(index);
                }
            }
            Keysym::Up | Keysym::Down | Keysym::Page_Up | Keysym::Page_Down if navigation => {
                self.move_template_message_caret_by_line(event.keysym, extend);
            }
            Keysym::Home | Keysym::End if navigation && !self.modifiers.ctrl => {
                self.move_template_message_caret_to_line_edge(event.keysym == Keysym::Home, extend);
            }
            _ if matches!(command, Some(TextFieldCommand::Edit(_))) => {
                let Some(TextFieldCommand::Edit(edit)) = command else {
                    unreachable!();
                };
                if edit.changes_text() {
                    self.edit_template_message(|editor, history| history.try_apply(editor, edit));
                } else if let Some(TemplateDialog::Choosing {
                    message: Some(field),
                    ..
                }) = self.template_dialog.as_mut()
                {
                    field.line_start = None;
                    field.history.run = None;
                    field.editor.apply(edit);
                    self.restart_caret();
                }
            }
            _ if command == Some(TextFieldCommand::Copy) => self.copy_template_message(false),
            _ if command == Some(TextFieldCommand::Cut) => self.copy_template_message(true),
            _ if command == Some(TextFieldCommand::Paste) => self.paste_template_message(),
            _ if command == Some(TextFieldCommand::Undo) => {
                self.invalidate_template_message_layout();
                self.edit_template_message(|editor, history| history.try_undo(editor));
            }
            _ if command == Some(TextFieldCommand::Redo) => {
                self.invalidate_template_message_layout();
                self.edit_template_message(|editor, history| history.try_redo(editor));
            }
            _ if !self.modifiers.ctrl && !self.modifiers.alt && !self.modifiers.logo => {
                let Some(text) = event.utf8 else {
                    return;
                };
                self.insert_template_message_text(&text, true);
            }
            _ => {}
        }
    }

    fn invalidate_template_message_layout(&self) {
        if let Some(TemplateDialog::Choosing {
            message: Some(field),
            ..
        }) = &self.template_dialog
        {
            field.layout.invalidate_from(0);
        }
    }

    pub(super) fn continue_template_message_loading(&self) -> bool {
        match &self.template_dialog {
            Some(TemplateDialog::Choosing {
                message: Some(field),
                ..
            }) => field.layout.advance(&self.font, field.editor.text()),
            _ => false,
        }
    }

    pub(super) fn edit_template_message(
        &mut self,
        operation: impl FnOnce(&mut Editor, &mut EditHistory) -> Result<bool>,
    ) {
        let Some(TemplateDialog::Choosing {
            message: Some(field),
            error,
            ..
        }) = self.template_dialog.as_mut()
        else {
            return;
        };
        let invalidated = field
            .editor
            .selection()
            .map_or(field.editor.caret(), |range| range.start)
            .min(field.editor.caret());
        field.column = None;
        field.line_start = None;
        match operation(&mut field.editor, &mut field.history) {
            Ok(true) => {
                field
                    .layout
                    .invalidate_from(invalidated.min(field.editor.caret()));
                *error = None;
                self.template_message_written();
                self.restart_caret();
            }
            Ok(false) => {}
            Err(problem) => {
                *error = Some(crate::ui::view::panels_localization::notice_with_heading(
                    "dialog.error.edit_message",
                    &[("problem", &format!("{:#}", problem))],
                    None,
                    "dialog.error.edit_message.overflow",
                ));
                self.frames.invalidate();
            }
        }
    }

    /// Insert typed or pasted text at the caret. Typing coalesces into words
    /// in the undo history; a paste is one step of its own.
    pub(super) fn insert_template_message_text(&mut self, text: &str, typing: bool) {
        let cleaned = collapse_control_runs(text, true);
        if cleaned.is_empty() {
            return;
        }
        self.edit_template_message(|editor, history| {
            let mut characters = cleaned.chars();
            let first = characters.next().expect("nonempty insertion");
            if typing && characters.next().is_none() {
                history.try_insert(editor, first)
            } else {
                history.try_paste(editor, &cleaned)
            }
        });
    }

    /// Sync the field into the window's template copy and schedule a store save; because the store
    /// rejects empty templates, clearing the field retains the last non-empty message and reports
    /// an error.
    fn template_message_written(&mut self) {
        let Some(TemplateDialog::Choosing {
            message: Some(field),
            error,
            ..
        }) = self.template_dialog.as_mut()
        else {
            return;
        };
        field.unsaved = true;
        let written = field.editor.text();
        let mut copied = String::new();
        if let Err(problem) = copied.try_reserve(written.len()) {
            *error = Some(crate::ui::view::panels_localization::notice_with_heading(
                "dialog.error.memory_save",
                &[("problem", &format!("{}", problem))],
                None,
                "dialog.error.memory_save.overflow",
            ));
            return;
        }
        copied.push_str(written);
        let copied = Arc::new(copied);
        if written.is_empty() {
            let reason = crate::ui::view::panels_localization::notice(
                "dialog.error.empty_message",
                &[],
                None,
            );
            field.unsaved = true;
            *error = Some(reason.clone());
            let saving = self
                .unsaved_template_messages
                .get(&field.name)
                .is_some_and(|pending| pending.saving);
            self.unsaved_template_messages.insert(
                field.name.clone(),
                UnsavedTemplateMessage {
                    text: copied,
                    error: Some(reason),
                    retry_at: None,
                    saving,
                },
            );
            if self
                .template_message_save
                .as_ref()
                .is_some_and(|(name, _)| name == &field.name)
            {
                self.template_message_save = None;
            }
            return;
        }
        let Some(template) = self
            .templates
            .iter_mut()
            .find(|template| template.name == field.name)
        else {
            return;
        };
        // Make room before letting go of the previous message, so a refusal
        // leaves that message in place rather than an empty copy.
        if let Err(problem) = template
            .text
            .try_reserve(written.len().saturating_sub(template.text.len()))
        {
            *error = Some(crate::ui::view::panels_localization::notice_with_heading(
                "dialog.error.keep_message",
                &[("problem", &format!("{}", problem))],
                None,
                "dialog.error.keep_message.overflow",
            ));
            return;
        }
        template.text.clear();
        template.text.push_str(written);
        field.unsaved = true;
        let name = &field.name;
        let saving = self
            .unsaved_template_messages
            .get(name)
            .is_some_and(|pending| pending.saving);
        self.unsaved_template_messages.insert(
            name.clone(),
            UnsavedTemplateMessage {
                text: copied,
                error: None,
                retry_at: Some(seeddesk_core::clock::behaviour() + TEMPLATE_MESSAGE_SAVE_DELAY),
                saving,
            },
        );
        if self
            .template_message_save
            .as_ref()
            .is_some_and(|(pending, _)| pending == name)
        {
            return;
        }
        let name = name.clone();
        self.flush_template_message_save();
        self.template_message_save = Some((
            name,
            seeddesk_core::clock::behaviour() + TEMPLATE_MESSAGE_SAVE_DELAY,
        ));
    }

    pub(super) fn poll_template_message_save(&mut self) {
        if self
            .template_message_save
            .as_ref()
            .is_some_and(|(_, due)| seeddesk_core::clock::behaviour() >= *due)
        {
            self.flush_template_message_save();
        }
        let due: Vec<_> = self
            .unsaved_template_messages
            .iter()
            .filter(|(_, pending)| {
                !pending.saving
                    && pending
                        .retry_at
                        .is_some_and(|due| seeddesk_core::clock::behaviour() >= due)
            })
            .map(|(name, _)| name.clone())
            .collect();
        for name in due {
            self.save_template_message(&name);
        }
    }

    pub(super) fn flush_template_message_save(&mut self) {
        if let Some((name, _)) = self.template_message_save.take() {
            self.save_template_message(&name);
        }
    }

    pub(super) fn retry_template_message_saves(&mut self) {
        if !self.template_message_retained() {
            self.template_message_written();
        }
        let names: Vec<_> = self.unsaved_template_messages.keys().cloned().collect();
        for name in names {
            self.save_template_message(&name);
        }
    }

    fn save_template_message(&mut self, name: &str) -> bool {
        let Some(pending) = self.unsaved_template_messages.get_mut(name) else {
            return false;
        };
        if pending.saving {
            return false;
        }
        pending.saving = true;
        let text = Arc::clone(&pending.text);
        let saved_text = Arc::clone(&text);
        let admitted_text = Arc::clone(&text);
        let store = self.template_store.clone();
        let target = name.to_owned();
        let reported = name.to_owned();
        let queued = self.filesystem(
            "template".to_owned(),
            crate::frontend::filesystem::ProgressLabel::silent(),
            move || store.save(&target, &text).map(drop),
            move |window, saved| window.finish_template_message_save(&reported, &saved_text, saved),
        );
        match queued {
            Ok(true) => {
                if self
                    .template_message_save
                    .as_ref()
                    .is_some_and(|(pending, _)| pending == name)
                {
                    self.template_message_save = None;
                }
                true
            }
            Ok(false) => {
                self.unsaved_template_messages.get_mut(name).unwrap().saving = false;
                false
            }
            Err(error) => {
                self.finish_template_message_save(name, &admitted_text, Err(error));
                false
            }
        }
    }

    /// A close can finish only after all prior saves and deletes were adopted,
    /// and every surviving latest edit reached the store. No debounce marker
    /// or stale completion is authority to discard a retained edit.
    pub(super) fn progress_window_close(&mut self) {
        if !self.workers.filesystem.close_requested || !self.workers.filesystem.is_idle() {
            return;
        }
        if !self.template_message_retained() {
            self.template_message_written();
            if !self.template_message_retained() {
                self.workers.filesystem.close_requested = false;
                self.frames.invalidate();
                return;
            }
            // Retention can have flushed another name through its normal path.
            if !self.workers.filesystem.is_idle() {
                return;
            }
        }
        let uncertain: Vec<_> = self
            .unsaved_template_messages
            .iter()
            .filter(|(_, pending)| pending.saving)
            .map(|(name, _)| name.clone())
            .collect();
        if !uncertain.is_empty() {
            self.workers.filesystem.close_requested = false;
            for name in uncertain {
                let message = crate::ui::view::panels_localization::notice_with_heading(
                    "dialog.error.uncertain_save",
                    &[("name", &name)],
                    None,
                    "dialog.error.uncertain_save.overflow",
                );
                let pending = self.unsaved_template_messages.get_mut(&name).unwrap();
                pending.saving = false;
                pending.error = Some(message.clone());
                pending.retry_at = None;
                self.report_template_message_failure(&name, message);
            }
            self.frames.invalidate();
            return;
        }
        // A previous failed attempt's warning must not cancel this explicit retry.
        if self
            .notice
            .as_ref()
            .and_then(Notice::raw_text)
            .is_some_and(|notice| {
                self.unsaved_template_messages
                    .values()
                    .any(|pending| pending.error.as_deref() == Some(notice))
            })
        {
            self.notice = None;
        }
        if let Some(TemplateDialog::Choosing { error, .. }) = self.template_dialog.as_mut() {
            if error.as_ref().is_some_and(|error| {
                self.unsaved_template_messages
                    .values()
                    .any(|pending| pending.error.as_ref() == Some(error))
            }) {
                *error = None;
            }
        }
        let names: Vec<_> = self
            .unsaved_template_messages
            .keys()
            .take(self.workers.filesystem.remaining_capacity())
            .cloned()
            .collect();
        for name in names {
            if !self.save_template_message(&name) {
                self.workers.filesystem.close_requested = false;
                self.frames.invalidate();
                return;
            }
        }
        if self.workers.filesystem.is_idle() && self.unsaved_template_messages.is_empty() {
            let live_unsaved = matches!(&self.template_dialog,
                Some(TemplateDialog::Choosing { message: Some(field), .. }) if field.unsaved);
            if live_unsaved {
                self.workers.filesystem.close_requested = false;
                self.notice = Some(Notice::navigation_text(
                    "notice.the_latest_template_message_has_not_been_saved_i_3a9897",
                ));
            } else if self.wishlist_close_fenced() && self.frontend_drafts_close_fenced() {
                self.exit = true;
            }
        }
        self.frames.invalidate();
    }

    pub(super) fn finish_template_message_save(
        &mut self,
        name: &str,
        saved_text: &str,
        saved: Result<()>,
    ) {
        self.template_store_revision = None;
        self.next_template_poll = seeddesk_core::clock::behaviour();
        let Some(pending) = self.unsaved_template_messages.get_mut(name) else {
            return;
        };
        pending.saving = false;
        let current = pending.text.as_str() == saved_text;
        match saved {
            Ok(()) if current => {
                let previous_error = self
                    .unsaved_template_messages
                    .remove(name)
                    .and_then(|pending| pending.error);
                if previous_error.is_some() && self.notice.as_ref() == previous_error.as_ref() {
                    self.notice = None;
                }
                if let Some(TemplateDialog::Choosing {
                    message: Some(field),
                    error,
                    ..
                }) = self.template_dialog.as_mut()
                {
                    if field.name == name && field.editor.text() == saved_text {
                        field.unsaved = false;
                        if error
                            .as_ref()
                            .is_some_and(|error| template_unsaved_warning(error, name))
                        {
                            *error = None;
                        }
                    }
                }
                let _ = diagnostic_line(format!(
                    "mutator_template_message_saved message_bytes={}\n",
                    saved_text.len()
                ));
            }
            Ok(()) => {}
            Err(error) => {
                self.workers.filesystem.close_requested = false;
                let message = crate::ui::view::panels_localization::notice_with_heading(
                    "dialog.error.failed_save",
                    &[("name", name)],
                    Some(format!("{error:#}")),
                    "dialog.error.failed_save.overflow",
                );
                let announce = pending.error.as_ref() != Some(&message);
                pending.error = Some(message.clone());
                let permanent = saved_text.is_empty() || permanent_template_failure(&error);
                pending.retry_at = (!permanent)
                    .then(|| seeddesk_core::clock::behaviour() + TEMPLATE_MESSAGE_SAVE_DELAY);
                if announce {
                    self.report_template_message_failure(name, message);
                }
            }
        }
        self.frames.invalidate();
    }

    /// Say that a message did not reach the store: on the chooser while it
    /// stands, and in the notice band once it has gone.
    fn report_template_message_failure(&mut self, name: &str, message: Notice) {
        let _ = diagnostic_line("mutator_template_message_save_failed\n".to_owned());
        match self.template_dialog.as_mut() {
            Some(TemplateDialog::Choosing {
                message: Some(field),
                error,
                ..
            }) if field.name == name => *error = Some(message),
            _ => self.notice = Some(message),
        }
        self.frames.invalidate();
    }

    /// Keep the desired column across short rows and page movement.
    fn move_template_message_caret_by_line(&mut self, key: Keysym, extend: bool) {
        let Some(layout) = self.template_message_layout() else {
            return;
        };
        let Some(TemplateDialog::Choosing {
            message: Some(field),
            ..
        }) = self.template_dialog.as_mut()
        else {
            return;
        };
        let text = field.editor.text();
        let geometry = field.layout.layout(
            &self.font,
            text,
            layout.width,
            crate::hover_card_text_size(),
        );
        let lines = &geometry.lines;
        if lines.is_empty() {
            return;
        }
        let line = field.caret_line(lines);
        let column = field
            .column
            .unwrap_or_else(|| geometry.caret_x(&lines[line], field.editor.caret_position()));
        let steps = if matches!(key, Keysym::Page_Up | Keysym::Page_Down) {
            layout.rows.saturating_sub(1).max(1)
        } else {
            1
        };
        let (target, _placed) = crate::wrapped_vertical_caret(
            text,
            lines,
            line,
            column,
            steps,
            matches!(key, Keysym::Up | Keysym::Page_Up),
            |range, x| geometry.byte_at_x(range, x),
        );
        let placed = geometry.caret_at_x(&lines[target], column);
        let line_start = lines[target].start;
        drop(geometry);
        field.column = Some(column);
        field.line_start = Some(line_start);
        field.history.run = None;
        field.editor.place_caret_position(placed, extend);
        self.restart_caret();
    }

    /// Home and End address the displayed row; Control addresses the field.
    fn move_template_message_caret_to_line_edge(&mut self, start: bool, extend: bool) {
        let Some(layout) = self.template_message_layout() else {
            return;
        };
        let Some(TemplateDialog::Choosing {
            message: Some(field),
            ..
        }) = self.template_dialog.as_mut()
        else {
            return;
        };
        let geometry = field.layout.layout(
            &self.font,
            field.editor.text(),
            layout.width,
            crate::hover_card_text_size(),
        );
        let lines = &geometry.lines;
        if lines.is_empty() {
            return;
        }
        let line = lines[field.caret_line(lines)].clone();
        drop(geometry);
        field.line_start = Some(line.start);
        field.history.run = None;
        field.editor.place_caret_position(
            seeddesk_ui::text_layout::Caret {
                byte: if start { line.start } else { line.end },
                affinity: if start {
                    seeddesk_ui::text_layout::Affinity::Leading
                } else {
                    seeddesk_ui::text_layout::Affinity::Trailing
                },
            },
            extend,
        );
        self.restart_caret();
    }

    /// Bring the row carrying the caret back into the field. Moving within
    /// the rows on screen leaves the wheel's held position alone.
    pub(super) fn reveal_template_message_caret(&mut self) {
        if !self.writing_template_message() {
            return;
        }
        let Some(layout) = self.template_message_layout() else {
            return;
        };
        let Some(TemplateDialog::Choosing {
            message: Some(field),
            ..
        }) = self.template_dialog.as_mut()
        else {
            return;
        };
        let geometry = field.layout.layout(
            &self.font,
            field.editor.text(),
            layout.width,
            crate::hover_card_text_size(),
        );
        let next = wrapped_field_revealing_line(
            field.scroll,
            geometry.lines.len(),
            layout.rows,
            field.caret_line(&geometry.lines),
        );
        drop(geometry);
        field.scroll = next;
    }

    /// Hold the message field where the wheel or its scrollbar moved it,
    /// `rows` wrapped rows further down.
    pub(crate) fn scroll_template_message(&mut self, rows: i32) {
        let Some(layout) = self.template_message_layout() else {
            return;
        };
        let Some(TemplateDialog::Choosing {
            message: Some(field),
            ..
        }) = self.template_dialog.as_mut()
        else {
            return;
        };
        let lines = field
            .layout
            .layout(
                &self.font,
                field.editor.text(),
                layout.width,
                crate::hover_card_text_size(),
            )
            .lines
            .len();
        let held = layout.first_line(field.scroll, lines);
        let scrolled = layout.first_line(
            held.saturating_add_signed(isize::try_from(rows).unwrap_or(0)),
            lines,
        );
        if scrolled != field.scroll {
            field.scroll = scrolled;
            self.frames.invalidate();
        }
    }

    pub(super) fn template_message_scrollbar(&self) -> Option<Scrollbar> {
        let layout = self.template_message_layout()?;
        let Some(TemplateDialog::Choosing {
            message: Some(field),
            ..
        }) = self.template_dialog.as_ref()
        else {
            return None;
        };
        Some(
            layout.scrollbar(
                field
                    .layout
                    .layout(
                        &self.font,
                        field.editor.text(),
                        layout.width,
                        crate::hover_card_text_size(),
                    )
                    .lines
                    .len(),
                field.scroll,
            ),
        )
    }

    pub(super) fn click_template_message(&mut self, position: (f64, f64), double: bool) {
        if !position.0.is_finite() || !position.1.is_finite() {
            return;
        }
        let Some(layout) = self.template_message_layout() else {
            return;
        };
        let extend = self.modifiers.shift;
        let Some(TemplateDialog::Choosing {
            message: Some(field),
            ..
        }) = self.template_dialog.as_mut()
        else {
            return;
        };
        let geometry = field.layout.layout(
            &self.font,
            field.editor.text(),
            layout.width,
            crate::hover_card_text_size(),
        );
        let (caret, line_start) = layout.cached_caret_at(&geometry, field.scroll, position);
        drop(geometry);
        field.column = None;
        field.line_start = Some(line_start);
        field.history.run = None;
        let word = if double {
            let word = field.editor.select_word_at(caret.byte);
            Some(SweptWord {
                start: word.start,
                end: word.end,
            })
        } else {
            field.editor.place_caret_position(caret, extend);
            None
        };
        self.take_template_message_keyboard();
        self.pointer_drag = Some(DragTarget::TemplateMessage(FieldSweep {
            pressed: position,
            word,
        }));
        self.restart_caret();
    }

    /// Sweep the field's selection to where the pointer has moved. A sweep
    /// beyond the rows on screen brings the next row in.
    pub(super) fn drag_template_message(&mut self, sweep: FieldSweep, position: (f64, f64)) {
        if !position.0.is_finite() || !position.1.is_finite() {
            return;
        }
        let position = sweep.reached(position);
        let Some(layout) = self.template_message_layout() else {
            return;
        };
        if position.1 < f64::from(layout.top) {
            self.scroll_template_message(-1);
        } else if position.1
            >= f64::from(layout.pane.y + layout.pane.height - crate::HOVER_CARD_PADDING)
        {
            self.scroll_template_message(1);
        }
        let Some(TemplateDialog::Choosing {
            message: Some(field),
            ..
        }) = self.template_dialog.as_mut()
        else {
            return;
        };
        let geometry = field.layout.layout(
            &self.font,
            field.editor.text(),
            layout.width,
            crate::hover_card_text_size(),
        );
        let (caret, line_start) = layout.cached_caret_at(&geometry, field.scroll, position);
        drop(geometry);
        field.line_start = Some(line_start);
        let moved = match sweep.word {
            Some(word) => field.editor.drag_word(word.range(), caret.byte),
            None => {
                let old = field.editor.caret_position();
                field.editor.place_caret_position(caret, true);
                field.editor.caret_position() != old
            }
        };
        if moved {
            self.restart_caret();
        }
    }

    /// Copy the field's selection, and cut it once the clipboard has taken
    /// it — the order every other field here uses.
    fn copy_template_message(&mut self, cut: bool) {
        let selected = match self.template_dialog.as_ref() {
            Some(TemplateDialog::Choosing {
                message: Some(field),
                ..
            }) => field.editor.selected_text().filter(|text| !text.is_empty()),
            _ => None,
        };
        let Some(selected) = selected else {
            return;
        };
        let mut text = String::new();
        if let Err(problem) = text.try_reserve(selected.len()) {
            if let Some(TemplateDialog::Choosing { error, .. }) = self.template_dialog.as_mut() {
                *error = Some(crate::ui::view::panels_localization::notice_with_heading(
                    "dialog.error.copy_message",
                    &[("problem", &format!("{}", problem))],
                    None,
                    "dialog.error.copy_message.overflow",
                ));
            }
            self.frames.invalidate();
            return;
        }
        text.push_str(selected);
        let bytes = text.len();
        if !self.set_clipboard(text) {
            if let Some(TemplateDialog::Choosing { error, .. }) = self.template_dialog.as_mut() {
                *error = Some(crate::ui::view::panels_localization::notice(
                    "dialog.error.clipboard",
                    &[],
                    None,
                ));
            }
            self.frames.invalidate();
            return;
        }
        let _ = diagnostic_line(format!(
            "{} bytes={bytes}\n",
            if cut {
                "mutator_clipboard_cut"
            } else {
                "mutator_clipboard_copy"
            }
        ));
        if cut {
            self.edit_template_message(|editor, history| history.try_take_selection(editor));
        }
    }

    /// Paste clipboard text at the caret. Only text belongs in a message; a
    /// picture is refused on the chooser's own line.
    fn paste_template_message(&mut self) {
        if let Some(text) = self.owned_clipboard_text() {
            self.insert_template_message_text(&text, false);
            return;
        }
        let Some(target) = (match self.template_dialog.as_ref() {
            Some(TemplateDialog::Choosing {
                message: Some(field),
                ..
            }) => Some(field.paste_target.clone()),
            _ => None,
        }) else {
            return;
        };
        if let Err(PanelPasteRefusal::Reported(message)) = self.request_panel_clipboard_text(
            "mutator-template-message-clipboard-reader",
            "template message",
            &target,
        ) {
            if let Some(TemplateDialog::Choosing { error, .. }) = self.template_dialog.as_mut() {
                *error = Some(message);
            }
            self.frames.invalidate();
        }
    }

    /// Insert a finished clipboard read into the exact field that asked for
    /// it. A reply to a field the chooser has since replaced is dropped.
    pub(super) fn apply_template_message_paste(
        &mut self,
        target: &str,
        content: io::Result<PastedContent>,
    ) {
        let asked = matches!(
            self.template_dialog.as_ref(),
            Some(TemplateDialog::Choosing { message: Some(field), .. })
                if field.paste_target == target
        );
        if !asked {
            return;
        }
        match content {
            Ok(PastedContent::Text(text)) => self.insert_template_message_text(&text, false),
            other => {
                if let Some(TemplateDialog::Choosing { error, .. }) = self.template_dialog.as_mut()
                {
                    *error = Some(match other {
                        Err(error) => crate::ui::view::panels_localization::notice_with_heading(
                            "dialog.error.read_clipboard",
                            &[("error", &error.to_string())],
                            None,
                            "dialog.error.read_clipboard.overflow",
                        ),
                        _ => crate::ui::view::panels_localization::notice(
                            "dialog.error.picture_template",
                            &[],
                            None,
                        ),
                    });
                }
                self.frames.invalidate();
            }
        }
    }
}

/// Validation and permanent OS refusals require an explicit retry. A
/// transient I/O failure keeps the pending edit and retries through polling.
pub(super) fn permanent_template_failure(error: &anyhow::Error) -> bool {
    crate::templates::permanent_template_failure(error)
}

fn template_unsaved_warning(error: &Notice, name: &str) -> bool {
    let message = crate::ui::view::panels_localization::message;
    crate::ui::view::panels_localization::is_notice_source(
        error,
        "dialog.error.failed_save",
        &[("name", name)],
        "dialog.error.failed_save.overflow",
    ) || error.is_owned_message(&message("dialog.error.empty_message", &[]))
        || crate::ui::view::panels_localization::is_notice_source(
            error,
            "dialog.error.uncertain_save",
            &[("name", name)],
            "dialog.error.uncertain_save.overflow",
        )
        || error
            .raw_text()
            .is_some_and(|text| text.starts_with("Unsaved:"))
}
