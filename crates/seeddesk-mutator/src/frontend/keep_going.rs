//! Keep Going never widens agent permissions, so the window writes it via its filesystem worker
//! without asking any chat host (hosts read it when their agent rests); Shift+Enter inserts a
//! newline for goals and Enter confirms. Reused for single-line FieldCardPurpose::Path grants
//! checked and saved across all selected chats.
use super::*;
use crate::{KeepGoingChange, KeepGoingSetting, MAX_KEEP_GOING_GOAL_CHARS};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FieldCardPurpose {
    Goal,
    Path,
}

/// The words a card says for its purpose, each a key of the panels catalog.
pub(crate) struct FieldCardWords {
    pub(crate) title: &'static str,
    pub(crate) explanation: &'static str,
    pub(crate) field: &'static str,
    pub(crate) placeholder: &'static str,
    pub(crate) loading: &'static str,
    pub(crate) failed: &'static str,
    pub(crate) keys: &'static str,
    pub(crate) blank: &'static str,
    pub(crate) too_long: &'static str,
    pub(crate) save_failed: &'static str,
}

impl FieldCardPurpose {
    pub(crate) const fn words(self) -> FieldCardWords {
        match self {
            Self::Goal => FieldCardWords {
                title: "keep_going.dialog.title",
                explanation: "keep_going.dialog.explanation",
                field: "keep_going.dialog.goal",
                placeholder: "keep_going.dialog.placeholder",
                loading: "keep_going.dialog.loading",
                failed: "keep_going.dialog.failed",
                keys: "keep_going.dialog.keys",
                blank: "keep_going.dialog.error.blank",
                too_long: "keep_going.dialog.error.too_long",
                save_failed: "keep_going.dialog.error.save",
            },
            Self::Path => FieldCardWords {
                title: "path_access.dialog.title",
                explanation: "path_access.dialog.explanation",
                field: "path_access.dialog.path",
                placeholder: "path_access.dialog.placeholder",
                loading: "path_access.dialog.loading",
                failed: "path_access.dialog.failed",
                keys: "path_access.dialog.keys",
                blank: "path_access.dialog.error.blank",
                too_long: "path_access.dialog.error.too_long",
                save_failed: "path_access.dialog.error.save",
            },
        }
    }

    pub(crate) const fn max_chars(self) -> usize {
        match self {
            Self::Goal => MAX_KEEP_GOING_GOAL_CHARS,
            Self::Path => crate::MAX_CHAT_PATH_GRANT_BYTES,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeepGoingControl {
    Goal,
    Confirm,
    Cancel,
    Card,
    /// Anywhere beside the card, which puts it away.
    Shade,
}

#[derive(Debug)]
pub(crate) struct KeepGoingDialog {
    pub(crate) purpose: FieldCardPurpose,
    /// The chats it switches on, or gives the path to, held by identity
    /// because the chat list is free to move while it stands.
    pub(crate) chats: Vec<String>,
    /// Whether every one of them already kept going when it was raised, so
    /// its answer saves a new goal rather than starting.
    pub(crate) changing: bool,
    pub(crate) layout: Box<crate::CachedTextLayout>,
    pub(crate) editor: Editor,
    pub(crate) history: EditHistory,
    /// Desired pixel column across short rows during vertical movement.
    pub(crate) column: Option<f32>,
    /// At a soft wrap the same byte belongs to two rows. Retain the row
    /// explicitly reached by a click or vertical movement.
    pub(crate) line_start: Option<usize>,
    /// The first wrapped row on screen. Editing reveals the caret again; the
    /// wheel may hold the field elsewhere meanwhile.
    pub(crate) scroll: usize,
    /// The exact clipboard reads this incarnation of the card accepts, which
    /// also names the writes it is waiting for.
    pub(crate) paste_target: String,
    pub(crate) error: Option<Notice>,
    /// How many of its writes have not answered yet.
    pub(crate) saving: usize,
}

impl KeepGoingDialog {
    pub(crate) const PASTE_TARGET_PREFIX: &'static str = "panel:keep-going-goal:";

    pub(crate) fn caret_line(&self, lines: &[Range<usize>]) -> usize {
        crate::wrapped_caret_line(lines, self.editor.caret_position(), self.line_start)
    }

    pub(crate) fn goal_is_blank(&self) -> bool {
        self.editor.text().trim().is_empty()
    }

    pub(super) fn retained_bytes(&self) -> usize {
        self.chats
            .iter()
            .map(String::len)
            .sum::<usize>()
            .saturating_add(self.editor.retained_text_bytes())
            .saturating_add(self.history.retained_bytes())
            .saturating_add(self.paste_target.len())
            .saturating_add(self.error.as_ref().map_or(0, Notice::retained_bytes))
    }
}

fn goal_chars_after(editor: &Editor, inserted: &str) -> usize {
    let selected = editor
        .selection()
        .map_or(0, |range| editor.text()[range].chars().count());
    editor
        .text()
        .chars()
        .count()
        .saturating_sub(selected)
        .saturating_add(inserted.chars().count())
}

impl Mutator {
    /// Opens the goal card with the caret at the end of goal, dismissing the Settings card and
    /// taking keyboard and pointer focus.
    pub(super) fn open_keep_going_dialog(
        &mut self,
        chats: Vec<String>,
        goal: &str,
        changing: bool,
    ) {
        if chats.is_empty() {
            return;
        }
        self.close_chat_settings_menu();
        self.close_chat_menu();
        self.close_text_menu();
        let mut editor = Editor::with_text(goal.to_owned());
        editor.place_caret(goal.len(), false);
        self.keep_going_dialog = Some(KeepGoingDialog {
            purpose: FieldCardPurpose::Goal,
            chats,
            changing,
            layout: Box::default(),
            editor,
            history: EditHistory::default(),
            column: None,
            line_start: None,
            scroll: 0,
            paste_target: format!(
                "{}{}",
                KeepGoingDialog::PASTE_TARGET_PREFIX,
                uuid::Uuid::new_v4().simple()
            ),
            error: None,
            saving: 0,
        });
        self.held_key = None;
        let _ = diagnostic_line("mutator_keep_going_dialog_opened\n".to_owned());
        self.restart_caret();
        self.frames.invalidate();
    }

    pub(super) fn open_path_dialog(&mut self, chats: Vec<String>) {
        self.open_keep_going_dialog(chats, "", false);
        if let Some(dialog) = self.keep_going_dialog.as_mut() {
            dialog.purpose = FieldCardPurpose::Path;
        }
    }

    /// Put the goal card away. Writes it already handed out still finish,
    /// and the chats they were for take what they wrote.
    pub(super) fn close_keep_going_dialog(&mut self) {
        if matches!(self.pointer_drag, Some(DragTarget::KeepGoingGoal(_))) {
            self.pointer_drag = None;
        }
        if self.keep_going_dialog.take().is_some() {
            self.held_key = None;
            self.frames.invalidate();
        }
    }

    pub(super) fn keep_going_dialog_layout(&self) -> Option<crate::KeepGoingDialogLayout> {
        self.keep_going_dialog.as_ref()?;
        Some(crate::keep_going_dialog_layout(
            &self.font,
            self.keep_going_dialog.as_ref()?.purpose,
            self.sidebar_width,
            self.width,
            self.height,
        ))
    }

    fn keep_going_goal_layout(&self) -> Option<crate::TemplateMessageLayout> {
        self.keep_going_dialog_layout().map(|layout| layout.goal)
    }

    pub(super) fn press_keep_going(
        &mut self,
        control: KeepGoingControl,
        position: (f64, f64),
        double: bool,
    ) {
        match control {
            KeepGoingControl::Goal => self.click_keep_going_goal(position, double),
            KeepGoingControl::Confirm => self.confirm_keep_going(),
            KeepGoingControl::Cancel | KeepGoingControl::Shade => self.close_keep_going_dialog(),
            KeepGoingControl::Card => {}
        }
    }

    pub(super) fn handle_keep_going_key(&mut self, event: KeyEvent) {
        let command = mutator_text_field_command(event.keysym, self.modifiers);
        let extend = self.modifiers.shift;
        let navigation = !self.modifiers.alt && !self.modifiers.logo;
        let vertical = navigation
            && matches!(
                event.keysym,
                Keysym::Up | Keysym::Down | Keysym::Page_Up | Keysym::Page_Down
            );
        let Some(dialog) = self.keep_going_dialog.as_mut() else {
            return;
        };
        if !vertical {
            dialog.column = None;
        }
        match event.keysym {
            Keysym::Escape => self.close_keep_going_dialog(),
            // A path is one line.
            Keysym::Return | Keysym::KP_Enter
                if extend && dialog.purpose == FieldCardPurpose::Goal =>
            {
                self.insert_keep_going_goal_text("\n", true);
            }
            Keysym::Return | Keysym::KP_Enter => self.confirm_keep_going(),
            Keysym::Up | Keysym::Down | Keysym::Page_Up | Keysym::Page_Down if navigation => {
                self.move_keep_going_caret_by_line(event.keysym, extend);
            }
            Keysym::Home | Keysym::End if navigation && !self.modifiers.ctrl => {
                self.move_keep_going_caret_to_line_edge(event.keysym == Keysym::Home, extend);
            }
            _ if matches!(command, Some(TextFieldCommand::Edit(_))) => {
                let Some(TextFieldCommand::Edit(edit)) = command else {
                    unreachable!();
                };
                if edit.changes_text() {
                    self.edit_keep_going_goal(|editor, history| history.try_apply(editor, edit));
                } else {
                    dialog.line_start = None;
                    dialog.history.run = None;
                    dialog.editor.apply(edit);
                    self.restart_caret();
                }
            }
            _ if command == Some(TextFieldCommand::Copy) => self.copy_keep_going_goal(false),
            _ if command == Some(TextFieldCommand::Cut) => self.copy_keep_going_goal(true),
            _ if command == Some(TextFieldCommand::Paste) => self.paste_keep_going_goal(),
            _ if command == Some(TextFieldCommand::Undo) => {
                dialog.layout.invalidate_from(0);
                self.edit_keep_going_goal(|editor, history| history.try_undo(editor));
            }
            _ if command == Some(TextFieldCommand::Redo) => {
                dialog.layout.invalidate_from(0);
                self.edit_keep_going_goal(|editor, history| history.try_redo(editor));
            }
            _ if !self.modifiers.ctrl && !self.modifiers.alt && !self.modifiers.logo => {
                if let Some(text) = event.utf8 {
                    self.insert_keep_going_goal_text(&text, true);
                }
            }
            _ => {}
        }
        self.frames.invalidate();
    }

    /// Change the goal through its own undo history. A change that would
    /// make the goal longer than a goal can be is undone and refused.
    pub(super) fn edit_keep_going_goal(
        &mut self,
        operation: impl FnOnce(&mut Editor, &mut EditHistory) -> Result<bool>,
    ) {
        let Some(dialog) = self.keep_going_dialog.as_mut() else {
            return;
        };
        let invalidated = dialog
            .editor
            .selection()
            .map_or(dialog.editor.caret(), |range| range.start)
            .min(dialog.editor.caret());
        dialog.column = None;
        dialog.line_start = None;
        match operation(&mut dialog.editor, &mut dialog.history) {
            Ok(true) => {
                dialog
                    .layout
                    .invalidate_from(invalidated.min(dialog.editor.caret()));
                dialog.error = None;
                self.restart_caret();
            }
            Ok(false) => {}
            Err(error) => {
                dialog.error = Some(crate::ui::view::panels_localization::notice_with_heading(
                    "dialog.error.edit_field",
                    &[("error", &format!("{error:#}"))],
                    None,
                    "dialog.error.edit_field.overflow",
                ));
            }
        }
        self.frames.invalidate();
    }

    /// Type or paste `text` at the caret. Typing coalesces into words in the
    /// undo history; a paste is one step of its own. Text that would make the
    /// goal longer than a goal can be is refused whole.
    pub(super) fn insert_keep_going_goal_text(&mut self, text: &str, typing: bool) {
        let Some(purpose) = self.keep_going_dialog.as_ref().map(|dialog| dialog.purpose) else {
            return;
        };
        let cleaned = collapse_control_runs(text, purpose == FieldCardPurpose::Goal);
        if cleaned.is_empty() {
            return;
        }
        let Some(dialog) = self.keep_going_dialog.as_mut() else {
            return;
        };
        if goal_chars_after(&dialog.editor, &cleaned) > purpose.max_chars() {
            dialog.error = Some(crate::ui::view::panels_localization::notice(
                purpose.words().too_long,
                &[],
                None,
            ));
            self.frames.invalidate();
            return;
        }
        self.edit_keep_going_goal(|editor, history| {
            let mut characters = cleaned.chars();
            let first = characters.next().expect("nonempty insertion");
            if typing && characters.next().is_none() {
                history.try_insert(editor, first)
            } else {
                history.try_paste(editor, &cleaned)
            }
        });
    }

    pub(super) fn keep_going_goal_admits(&self, removed: usize, inserted: usize) -> bool {
        self.keep_going_dialog.as_ref().is_some_and(|dialog| {
            dialog
                .editor
                .text()
                .chars()
                .count()
                .saturating_sub(removed)
                .saturating_add(inserted)
                <= dialog.purpose.max_chars()
        })
    }

    /// Lay out more of a long goal, a bounded piece each frame.
    pub(super) fn continue_keep_going_goal_loading(&self) -> bool {
        self.keep_going_dialog
            .as_ref()
            .is_some_and(|dialog| dialog.layout.advance(&self.font, dialog.editor.text()))
    }

    /// Keep the desired column across short rows and page movement.
    fn move_keep_going_caret_by_line(&mut self, key: Keysym, extend: bool) {
        let Some(layout) = self.keep_going_goal_layout() else {
            return;
        };
        let Some(dialog) = self.keep_going_dialog.as_mut() else {
            return;
        };
        let text = dialog.editor.text();
        let geometry = dialog.layout.layout(
            &self.font,
            text,
            layout.width,
            crate::hover_card_text_size(),
        );
        let lines = &geometry.lines;
        if lines.is_empty() {
            return;
        }
        let line = dialog.caret_line(lines);
        let column = dialog
            .column
            .unwrap_or_else(|| geometry.caret_x(&lines[line], dialog.editor.caret_position()));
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
        dialog.column = Some(column);
        dialog.line_start = Some(line_start);
        dialog.history.run = None;
        dialog.editor.place_caret_position(placed, extend);
        self.restart_caret();
    }

    /// Home and End address the displayed row; Control addresses the field.
    fn move_keep_going_caret_to_line_edge(&mut self, start: bool, extend: bool) {
        let Some(layout) = self.keep_going_goal_layout() else {
            return;
        };
        let Some(dialog) = self.keep_going_dialog.as_mut() else {
            return;
        };
        let geometry = dialog.layout.layout(
            &self.font,
            dialog.editor.text(),
            layout.width,
            crate::hover_card_text_size(),
        );
        let lines = &geometry.lines;
        if lines.is_empty() {
            return;
        }
        let line = lines[dialog.caret_line(lines)].clone();
        drop(geometry);
        dialog.line_start = Some(line.start);
        dialog.history.run = None;
        dialog.editor.place_caret_position(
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
    pub(super) fn reveal_keep_going_caret(&mut self) {
        let Some(layout) = self.keep_going_goal_layout() else {
            return;
        };
        let Some(dialog) = self.keep_going_dialog.as_mut() else {
            return;
        };
        let geometry = dialog.layout.layout(
            &self.font,
            dialog.editor.text(),
            layout.width,
            crate::hover_card_text_size(),
        );
        let next = crate::wrapped_field_revealing_line(
            dialog.scroll,
            geometry.lines.len(),
            layout.rows,
            dialog.caret_line(&geometry.lines),
        );
        drop(geometry);
        dialog.scroll = next;
    }

    /// Hold the goal field where the wheel moved it, `rows` wrapped rows
    /// further down. A wheel anywhere else on the card moves nothing.
    pub(super) fn wheel_keep_going_goal(&mut self, position: (f64, f64), rows: i32) {
        let Some(layout) = self.keep_going_goal_layout() else {
            return;
        };
        if !layout.pane.contains(position.0, position.1) {
            return;
        }
        self.scroll_keep_going_goal(rows);
    }

    fn scroll_keep_going_goal(&mut self, rows: i32) {
        let Some(layout) = self.keep_going_goal_layout() else {
            return;
        };
        let Some(dialog) = self.keep_going_dialog.as_mut() else {
            return;
        };
        let lines = dialog
            .layout
            .layout(
                &self.font,
                dialog.editor.text(),
                layout.width,
                crate::hover_card_text_size(),
            )
            .lines
            .len();
        let held = layout.first_line(dialog.scroll, lines);
        let scrolled = layout.first_line(
            held.saturating_add_signed(isize::try_from(rows).unwrap_or(0)),
            lines,
        );
        if scrolled != dialog.scroll {
            dialog.scroll = scrolled;
            self.frames.invalidate();
        }
    }

    fn click_keep_going_goal(&mut self, position: (f64, f64), double: bool) {
        if !position.0.is_finite() || !position.1.is_finite() {
            return;
        }
        let Some(layout) = self.keep_going_goal_layout() else {
            return;
        };
        let extend = self.modifiers.shift;
        let Some(dialog) = self.keep_going_dialog.as_mut() else {
            return;
        };
        let geometry = dialog.layout.layout(
            &self.font,
            dialog.editor.text(),
            layout.width,
            crate::hover_card_text_size(),
        );
        let (caret, line_start) = layout.cached_caret_at(&geometry, dialog.scroll, position);
        drop(geometry);
        dialog.column = None;
        dialog.line_start = Some(line_start);
        dialog.history.run = None;
        let word = if double {
            let word = dialog.editor.select_word_at(caret.byte);
            Some(SweptWord {
                start: word.start,
                end: word.end,
            })
        } else {
            dialog.editor.place_caret_position(caret, extend);
            None
        };
        self.pointer_drag = Some(DragTarget::KeepGoingGoal(FieldSweep {
            pressed: position,
            word,
        }));
        self.restart_caret();
    }

    /// Sweep the field's selection to where the pointer has moved. A sweep
    /// beyond the rows on screen brings the next row in.
    pub(super) fn drag_keep_going_goal(&mut self, sweep: FieldSweep, position: (f64, f64)) {
        if !position.0.is_finite() || !position.1.is_finite() {
            return;
        }
        let position = sweep.reached(position);
        let Some(layout) = self.keep_going_goal_layout() else {
            return;
        };
        if position.1 < f64::from(layout.top) {
            self.scroll_keep_going_goal(-1);
        } else if position.1
            >= f64::from(layout.pane.y + layout.pane.height - crate::HOVER_CARD_PADDING)
        {
            self.scroll_keep_going_goal(1);
        }
        let Some(dialog) = self.keep_going_dialog.as_mut() else {
            return;
        };
        let geometry = dialog.layout.layout(
            &self.font,
            dialog.editor.text(),
            layout.width,
            crate::hover_card_text_size(),
        );
        let (caret, line_start) = layout.cached_caret_at(&geometry, dialog.scroll, position);
        drop(geometry);
        dialog.line_start = Some(line_start);
        let moved = match sweep.word {
            Some(word) => dialog.editor.drag_word(word.range(), caret.byte),
            None => {
                let old = dialog.editor.caret_position();
                dialog.editor.place_caret_position(caret, true);
                dialog.editor.caret_position() != old
            }
        };
        if moved {
            self.restart_caret();
        }
    }

    /// Copy the field's selection, and cut it once the clipboard has taken
    /// it.
    fn copy_keep_going_goal(&mut self, cut: bool) {
        let Some(text) = self
            .keep_going_dialog
            .as_ref()
            .and_then(|dialog| dialog.editor.selected_text())
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
        else {
            return;
        };
        if !self.set_clipboard(text) {
            return;
        }
        if cut {
            self.edit_keep_going_goal(|editor, history| history.try_take_selection(editor));
        }
    }

    /// Paste clipboard text at the caret. A goal is text; a picture is
    /// refused on the card's own line.
    fn paste_keep_going_goal(&mut self) {
        if let Some(text) = self.owned_clipboard_text() {
            self.insert_keep_going_goal_text(&text, false);
            return;
        }
        let Some(target) = self
            .keep_going_dialog
            .as_ref()
            .map(|dialog| dialog.paste_target.clone())
        else {
            return;
        };
        if let Err(PanelPasteRefusal::Reported(message)) = self.request_panel_clipboard_text(
            "mutator-keep-going-clipboard-reader",
            "keep going goal",
            &target,
        ) {
            if let Some(dialog) = self.keep_going_dialog.as_mut() {
                dialog.error = Some(message);
            }
            self.frames.invalidate();
        }
    }

    pub(super) fn apply_keep_going_goal_paste(
        &mut self,
        target: &str,
        content: io::Result<PastedContent>,
    ) {
        if self
            .keep_going_dialog
            .as_ref()
            .is_none_or(|dialog| dialog.paste_target != target)
        {
            return;
        }
        match content {
            Ok(PastedContent::Text(text)) => self.insert_keep_going_goal_text(&text, false),
            other => {
                if let Some(dialog) = self.keep_going_dialog.as_mut() {
                    dialog.error = Some(match other {
                        Err(error) => crate::ui::view::panels_localization::notice_with_heading(
                            "dialog.error.read_clipboard",
                            &[("error", &error.to_string())],
                            None,
                            "dialog.error.read_clipboard.overflow",
                        ),
                        _ => crate::ui::view::panels_localization::notice(
                            "dialog.error.picture_field",
                            &[],
                            None,
                        ),
                    });
                }
                self.frames.invalidate();
            }
        }
    }

    pub(super) fn confirm_keep_going(&mut self) {
        let Some(dialog) = self.keep_going_dialog.as_mut() else {
            return;
        };
        if dialog.saving > 0 {
            return;
        }
        if dialog.goal_is_blank() {
            dialog.error = Some(crate::ui::view::panels_localization::notice(
                dialog.purpose.words().blank,
                &[],
                None,
            ));
            self.frames.invalidate();
            return;
        }
        if dialog.purpose == FieldCardPurpose::Path {
            self.confirm_chat_path();
            return;
        }
        let goal = dialog.editor.text().trim().to_owned();
        let session = dialog.paste_target.clone();
        let chats = dialog.chats.clone();
        dialog.error = None;
        let indices: Vec<usize> = chats
            .iter()
            .filter_map(|identity| {
                self.chats
                    .iter()
                    .position(|entry| entry.identity() == identity)
            })
            .collect();
        if indices.is_empty() {
            // Every chat it was raised for has left the list.
            self.close_keep_going_dialog();
            return;
        }
        for index in indices {
            let change = KeepGoingChange::SwitchOn { goal: goal.clone() };
            if let Err(error) = self.write_keep_going(index, change, Some(session.clone())) {
                if let Some(dialog) = self.keep_going_dialog.as_mut() {
                    dialog.error = Some(crate::ui::view::panels_localization::notice(
                        "keep_going.dialog.error.save",
                        &[],
                        Some(format!("{error:#}")),
                    ));
                }
                break;
            }
            if let Some(dialog) = self.keep_going_dialog.as_mut() {
                dialog.saving += 1;
            }
        }
        let _ = diagnostic_line(format!(
            "mutator_keep_going_goal_confirmed chats={} goal_chars={}\n",
            chats.len(),
            goal.chars().count()
        ));
        self.frames.invalidate();
    }

    /// Writes change off the window thread and updates the chat with the resulting stored setting.
    /// Refusals settle the waiting goal card if matching session, or report in the chat otherwise.
    pub(super) fn write_keep_going(
        &mut self,
        index: usize,
        change: KeepGoingChange,
        session: Option<String>,
    ) -> Result<()> {
        let store = self.chat_store.clone();
        let identity = self.chats[index].identity().to_owned();
        let target = identity.clone();
        let queued = self.filesystem(
            format!("keep-going:{identity}"),
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Saving Keep Going setting…",
            ),
            move || store.change_keep_going(&target, &change),
            move |window, result: Result<KeepGoingSetting>| {
                let index = window
                    .chats
                    .iter()
                    .position(|entry| entry.identity() == identity);
                let failure = match result {
                    Ok(setting) => {
                        if let Some(index) = index {
                            window.chats[index].chat.keep_going = setting;
                            window.chats[index].chat.bump_sidecar_revision();
                        }
                        None
                    }
                    Err(error) => Some(format!("{error:#}")),
                };
                let _ = diagnostic_line(format!(
                    "mutator_keep_going_saved chat={identity} ok={}\n",
                    failure.is_none()
                ));
                match (session, failure) {
                    (Some(session), failure) => {
                        window.finish_keep_going_dialog_write(&session, failure);
                    }
                    (None, Some(detail)) => {
                        if let Some(index) = index {
                            window.report_chat_failure(
                                index,
                                format!("Could not save the Keep Going setting: {detail}"),
                            );
                        }
                    }
                    (None, None) => {}
                }
                window.frames.invalidate();
            },
        );
        self.frames.invalidate();
        queued.map(drop)
    }

    /// Take in one answer to the goal card's writes: the card goes away once
    /// every one of them succeeded, and stays saying why while any did not.
    pub(super) fn finish_keep_going_dialog_write(
        &mut self,
        session: &str,
        failure: Option<String>,
    ) {
        let Some(dialog) = self
            .keep_going_dialog
            .as_mut()
            .filter(|dialog| dialog.paste_target == session)
        else {
            return;
        };
        dialog.saving = dialog.saving.saturating_sub(1);
        if let Some(detail) = failure {
            dialog.error = Some(crate::ui::view::panels_localization::notice(
                dialog.purpose.words().save_failed,
                &[],
                Some(detail),
            ));
        }
        if dialog.saving == 0 && dialog.error.is_none() {
            self.close_keep_going_dialog();
        }
        self.frames.invalidate();
    }

    /// What a control of the card is called, its role, and where it stands,
    /// as a screen reader and the widget inspector say it.
    pub(super) fn keep_going_target_geometry(
        &self,
        control: KeepGoingControl,
    ) -> (String, &'static str, Area) {
        let (Some(dialog), Some(layout)) = (
            self.keep_going_dialog.as_ref(),
            self.keep_going_dialog_layout(),
        ) else {
            return (String::new(), "panel", Area::default());
        };
        let text = crate::ui::view::panels_localization::text;
        let words = dialog.purpose.words();
        match control {
            KeepGoingControl::Goal => {
                (text(words.field).to_owned(), "text_field", layout.goal.pane)
            }
            KeepGoingControl::Confirm => (
                crate::keep_going_confirm_label(dialog).to_owned(),
                "button",
                layout.confirm,
            ),
            KeepGoingControl::Cancel => (
                text("keep_going.dialog.cancel").to_owned(),
                "button",
                layout.cancel,
            ),
            KeepGoingControl::Card => (text(words.title).to_owned(), "dialog", layout.card),
            KeepGoingControl::Shade => (
                text("keep_going.dialog.cancel").to_owned(),
                "dismiss_area",
                layout.card,
            ),
        }
    }
}
