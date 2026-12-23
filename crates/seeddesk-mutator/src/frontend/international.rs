//! One transient composition session for the field holding this window's
//! keyboard. The committed Editor remains the only recovery/copy/send source.
use super::*;
use crate::ui::transcript::{shaping, DraftGeometry};
use crate::{fill_rect, themed};
use seeddesk_ui::composition::{
    self, Context as InputContext, CursorRectangle, Preedit, Target, Transaction,
};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Composer(usize),
    Broadcast,
    Question,
    Find,
    Search,
    Rename,
    NewApp(NewAppField),
    TemplateName,
    TemplateMessage,
    KeepGoingGoal,
    Settings,
    AccountName,
    Wishlist,
    PlanFind,
}
#[derive(Default)]
pub(super) struct CompositionState {
    pub(super) pending: VecDeque<Transaction>,
    pub(super) context: Option<InputContext>,
    field: Option<Field>,
    revision: u64,
    identity: u64,
    lifetime: Option<String>,
    content_revision: u64,
    source: Option<(u64, usize, usize, usize)>,
    pub(super) preedit: Option<Arc<Preedit>>,
    pub(super) caret: Cell<Option<Area>>,
    pub(super) display: RefCell<Option<PreeditDisplay>>,
    preedit_revision: u64,
    original: RefCell<OriginalSource>,
    failure: RefCell<Option<String>>,
    viewport_pending: Cell<bool>,
}
pub(crate) use seeddesk_mutator_paint::international::{
    begin_carets, painted_caret, record_row, with_painted_rows, RowPaint,
};
#[derive(Default)]
struct OriginalSource {
    key: Option<u64>,
    copying: String,
    ready: Option<Arc<String>>,
    failed: bool,
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct PreeditKey {
    revision: u64,
    preedit: u64,
    face: seeddesk_ui::text_layout::FaceId,
    theme: seeddesk_ui::appearance::theme::FaceKey,
    size: u32,
    width: i32,
    scale: u32,
    wrapped: bool,
}
struct PreeditPaint {
    key: (Area, u32),
    last: Option<Arc<seeddesk_ui::text_layout::LineLayout>>,
    failed: bool,
    #[cfg(test)]
    attempts: usize,
}
pub(super) struct PreeditDisplay {
    key: PreeditKey,
    pub(super) overlay: Option<shaping::Overlay>,
    ready: bool,
    request: Option<shaping::OverlayRequest>,
    ticket: Option<shaping::OverlayTicket>,
    views: Option<Arc<shaping::Views>>,
    paints: std::collections::HashMap<usize, PreeditPaint>,
    pub(super) preedit: std::ops::Range<usize>,
    pub(super) cursor: Option<usize>,
}
impl PreeditDisplay {
    fn replace_overlay(&mut self, overlay: shaping::Overlay) {
        if let (Some(previous), Some(views)) = (&self.overlay, &self.views) {
            for index in previous.rows.indices.iter().flatten() {
                views.retire_index(index);
            }
        }
        self.paints.clear();
        self.overlay = Some(overlay);
    }
}

impl CompositionState {
    pub(super) fn retire_geometry(&self) {
        if let Some(display) = self.display.borrow_mut().take() {
            if let (Some(overlay), Some(views)) = (&display.overlay, &display.views) {
                for index in overlay.rows.indices.iter().flatten() {
                    views.retire_index(index);
                }
            }
        }
        self.viewport_pending.set(false);
        self.caret.set(None);
    }
    fn clear_display(&self) {
        self.retire_geometry();
        self.failure.borrow_mut().take();
        self.viewport_pending.set(false);
        *self.original.borrow_mut() = OriginalSource::default();
    }
    pub(super) fn layout_pending(&self) -> bool {
        let display = self.display.borrow();
        display.as_ref().is_some_and(|d| !d.ready) && !self.original.borrow().failed
            || self.viewport_pending.get()
    }
}
#[cfg(test)]
pub(super) fn has_painted_editor(editor: &Editor) -> bool {
    with_painted_rows(|rows| {
        rows.iter()
            .any(|row| row.editor_id == std::ptr::from_ref(editor) as usize)
    })
}
/// Shaped row for horizontal caret movement, its byte origin, and the neighbour row to continue
/// onto when at the row's far end. line_start disambiguates the wrapped row a card field explicitly
/// placed the caret on.
fn geometry_line_for_move(
    geometry: &DraftGeometry,
    editor: &Editor,
    line_start: Option<usize>,
    right: bool,
    extend: bool,
) -> Option<(
    Arc<seeddesk_ui::text_layout::LineLayout>,
    usize,
    Option<seeddesk_ui::text_layout::Caret>,
)> {
    use seeddesk_ui::text_layout::{Affinity, Caret};
    let selected = editor.selection().filter(|_| !extend);
    // A selection collapses on the row holding its own edge character: its
    // end closes a row it reaches, and its start opens one.
    let row = match &selected {
        Some(selection) if right => crate::wrapped_caret_line(
            &geometry.lines,
            Caret {
                byte: selection.end,
                affinity: Affinity::Trailing,
            },
            None,
        ),
        Some(selection) => crate::wrapped_caret_line(
            &geometry.lines,
            Caret {
                byte: selection.start,
                affinity: Affinity::Leading,
            },
            None,
        ),
        None => crate::wrapped_caret_line(&geometry.lines, editor.caret_position(), line_start),
    };
    let range = geometry.lines.get(row)?;
    let line = geometry.shaped_line(range)?.clone();
    let mut current = editor.caret_position();
    current.byte = current
        .byte
        .saturating_sub(range.start)
        .min(line.source_len);
    let neighbour = if selected.is_none() && line.visual_move(current, right) == current {
        let other = if right {
            row.checked_add(1)
        } else {
            row.checked_sub(1)
        };
        other
            .and_then(|row| geometry.lines.get(row))
            .and_then(|range| {
                geometry.shaped_line(range).map(|layout| {
                    let mut caret = layout.hit_test(if right { -f32::MAX } else { f32::MAX });
                    caret.byte += range.start;
                    caret
                })
            })
    } else {
        None
    };
    Some((line, range.start, neighbour))
}

impl Mutator {
    fn input_field(&self) -> Option<Field> {
        if !self.keyboard_focus
            || self.vm_screen_window.is_some()
            || self.active_pending_diagnostic().is_some()
            || self.active_pending_soak().is_some()
            || self.pending_flake_sign_off.is_some()
            || self.active_pending_prepared_chat().is_some()
            || self.window_question.is_some()
            || self.flake_gate_panel.is_some()
            || self.window_control_panel_is_open()
            || self.picture_viewer_open()
            || self.changed_files_open()
            || self.workers.filesystem.close_requested
        {
            return None;
        }
        // The Keep Going goal card holds the keyboard while it stands, over
        // everything else.
        if self.keep_going_dialog.is_some() {
            return Some(Field::KeepGoingGoal);
        }
        // The whole plan holds the keyboard while it stands; only its find
        // field takes text.
        if self.plan_view_open() {
            return self
                .active_plan_view()
                .and_then(|panel| panel.find.as_ref())
                .map(|_| Field::PlanFind);
        }
        if self.rename.is_none() && self.active_question_panel().is_some() {
            return self.question_takes_answers().then_some(Field::Question);
        }
        if let Some(dialog) = &self.template_dialog {
            return match dialog {
                TemplateDialog::Naming { .. } => Some(Field::TemplateName),
                TemplateDialog::Choosing {
                    writing: true,
                    message: Some(_),
                    ..
                } => Some(Field::TemplateMessage),
                _ => None,
            };
        }
        if self.picker.is_some() {
            return self
                .new_app
                .as_ref()
                .filter(|f| f.focus.is_text())
                .map(|f| Field::NewApp(f.focus));
        }
        if self.flake_hunt.is_some() || self.test_jobs.is_some() || self.release_gate_open {
            return None;
        }
        if let Some(panel) = &self.wishlist {
            return panel.comment_focused.then_some(Field::Wishlist);
        }
        if self.rename.is_some() {
            return Some(Field::Rename);
        }
        if self.chat_search.is_some() {
            return Some(Field::Search);
        }
        if self.settings_open {
            // Sign-in codes are credentials even though this window does not
            // mask them. They never expose surrounding text or an IME endpoint.
            if self.settings.sign_in_code().is_some() {
                return None;
            }
            if self.settings.account_rename().is_some() {
                return Some(Field::AccountName);
            }
            if self.settings.page == SettingsPage::General && !self.settings.general_path_focused {
                return None;
            }
            return self
                .settings
                .settings_path_editor()
                .map(|_| Field::Settings);
        }
        if self.manager_open {
            return None;
        }
        if self.find.is_some() {
            return Some(Field::Find);
        }
        if self.multi_selection_shown() {
            return (!self.broadcast_busy()).then_some(Field::Broadcast);
        }
        self.active_chat.map(Field::Composer)
    }
    fn field_editor(&self, field: Field) -> Option<&Editor> {
        Some(match field {
            Field::Composer(i) => &self.chats.get(i)?.chat.input,
            Field::Broadcast => &self.broadcast.input,
            Field::Question => &self.active_question_panel()?.field().input,
            Field::Find => &self.find.as_ref()?.query,
            Field::Search => &self.chat_search.as_ref()?.query,
            Field::Rename => &self.rename.as_ref()?.editor,
            Field::NewApp(NewAppField::Title) => &self.new_app.as_ref()?.title,
            Field::NewApp(NewAppField::Description) => &self.new_app.as_ref()?.description,
            Field::NewApp(_) => return None,
            Field::TemplateName => match self.template_dialog.as_ref()? {
                TemplateDialog::Naming { name, .. } => name,
                _ => return None,
            },
            Field::TemplateMessage => match self.template_dialog.as_ref()? {
                TemplateDialog::Choosing {
                    message: Some(f),
                    writing: true,
                    ..
                } => &f.editor,
                _ => return None,
            },
            Field::KeepGoingGoal => &self.keep_going_dialog.as_ref()?.editor,
            Field::Settings => self.settings.settings_path_editor()?,
            Field::AccountName => &self.settings.account_rename()?.1.editor,
            Field::Wishlist => &self.wishlist.as_ref()?.comment,
            Field::PlanFind => &self.active_plan_view()?.find.as_ref()?.query,
        })
    }
    fn field_editor_mut(&mut self, field: Field) -> Option<&mut Editor> {
        Some(match field {
            Field::Composer(i) => &mut self.chats.get_mut(i)?.chat.input,
            Field::Broadcast => &mut self.broadcast.input,
            Field::Question => &mut self.active_question_panel_mut()?.field_mut().input,
            Field::Find => &mut self.find.as_mut()?.query,
            Field::Search => &mut self.chat_search.as_mut()?.query,
            Field::Rename => &mut self.rename.as_mut()?.editor,
            Field::NewApp(NewAppField::Title) => &mut self.new_app.as_mut()?.title,
            Field::NewApp(NewAppField::Description) => &mut self.new_app.as_mut()?.description,
            Field::NewApp(_) => return None,
            Field::TemplateName => match self.template_dialog.as_mut()? {
                TemplateDialog::Naming { name, .. } => name,
                _ => return None,
            },
            Field::TemplateMessage => match self.template_dialog.as_mut()? {
                TemplateDialog::Choosing {
                    message: Some(f),
                    writing: true,
                    ..
                } => &mut f.editor,
                _ => return None,
            },
            Field::KeepGoingGoal => &mut self.keep_going_dialog.as_mut()?.editor,
            Field::Settings => self.settings.settings_path_editor_mut()?,
            Field::AccountName => &mut self.settings.account_rename_mut()?.editor,
            Field::Wishlist => &mut self.wishlist.as_mut()?.comment,
            Field::PlanFind => &mut self.plan_view.as_mut()?.find.as_mut()?.query,
        })
    }
    pub(super) fn move_international_caret(&mut self, right: bool, extend: bool) -> bool {
        let Some(field) = self.input_field() else {
            return false;
        };
        let Some(editor) = self.field_editor(field) else {
            return false;
        };
        if matches!(field, Field::Composer(_)) && editor.text().is_empty() && right {
            return false; // The ordinary Right shortcut accepts a prompt suggestion.
        }
        let pointer = editor.text().as_ptr() as usize;
        let size = with_painted_rows(|rows| {
            rows.iter()
                .rev()
                .find(|r| r.source_ptr == pointer)
                .map(|r| r.size)
        })
        .unwrap_or_else(crate::input_text_size);
        let (layout, origin, neighbour) = if matches!(
            field,
            Field::Composer(_) | Field::Broadcast | Field::Question
        ) {
            let Some(chat) = self.field_chat() else {
                return false;
            };
            let geometry = chat.message_field_layout_with_rows(
                &self.font,
                self.sidebar_width,
                self.width as i32,
                self.field_row_limit().min(crate::PICTURE_ROWS),
            );
            let Some(line) = geometry_line_for_move(&geometry, editor, None, right, extend) else {
                return false;
            };
            line
        } else if matches!(field, Field::NewApp(NewAppField::Description)) {
            let form = self.new_app.as_ref().unwrap();
            let geometry = form.description_geometry.borrow();
            let Some(line) = geometry_line_for_move(
                &geometry.geometry,
                editor,
                form.description_line_start,
                right,
                extend,
            ) else {
                return false;
            };
            line
        } else if field == Field::TemplateMessage {
            let Some(TemplateDialog::Choosing {
                message: Some(f), ..
            }) = &self.template_dialog
            else {
                return false;
            };
            let cache = f.layout.cache.borrow();
            let Some(line) =
                geometry_line_for_move(&cache.geometry, editor, f.line_start, right, extend)
            else {
                return false;
            };
            line
        } else if field == Field::KeepGoingGoal {
            let Some(dialog) = &self.keep_going_dialog else {
                return false;
            };
            let cache = dialog.layout.cache.borrow();
            let Some(line) =
                geometry_line_for_move(&cache.geometry, editor, dialog.line_start, right, extend)
            else {
                return false;
            };
            line
        } else {
            (self.font.editor_layout(editor, size), 0, None)
        };
        let mut current = editor.caret_position();
        current.byte = current.byte.saturating_sub(origin);
        let mut next = if let Some(selected) = editor.selection().filter(|_| !extend) {
            layout
                .selection_edge(
                    selected.start.saturating_sub(origin)
                        ..selected.end.saturating_sub(origin).min(layout.source_len),
                    right,
                )
                .unwrap_or(current)
        } else {
            layout.visual_move(current, right)
        };
        next.byte += origin;
        if let Some(caret) = neighbour {
            next = caret;
        }
        let Some(editor) = self.field_editor_mut(field) else {
            return false;
        };
        editor.place_caret_position(next, extend);
        match field {
            Field::Composer(i) => self.chats[i].chat.input_history.run = None,
            Field::Broadcast => self.broadcast.input_history.run = None,
            Field::Question => {
                if let Some(p) = self.active_question_panel_mut() {
                    p.field_mut().input_history.run = None;
                }
            }
            Field::Rename => self.rename.as_mut().unwrap().history.run = None,
            Field::NewApp(f) => {
                let form = self.new_app.as_mut().unwrap();
                // The caret now stands where the arrow left it, on the row its
                // side names, rather than on a row a click or a vertical move
                // reached before.
                if f == NewAppField::Description {
                    form.description_column = None;
                    form.description_line_start = None;
                }
                if let Some((_, history)) = form.editing_parts(f) {
                    history.run = None;
                }
            }
            Field::TemplateName => {
                if let Some(TemplateDialog::Naming { history, .. }) = self.template_dialog.as_mut()
                {
                    history.run = None;
                }
            }
            Field::TemplateMessage => {
                if let Some(TemplateDialog::Choosing {
                    message: Some(f), ..
                }) = self.template_dialog.as_mut()
                {
                    f.history.run = None;
                    f.column = None;
                    f.line_start = None;
                }
            }
            Field::KeepGoingGoal => {
                if let Some(dialog) = self.keep_going_dialog.as_mut() {
                    dialog.history.run = None;
                    dialog.column = None;
                    dialog.line_start = None;
                }
            }
            _ => {}
        }
        if matches!(
            field,
            Field::Composer(_) | Field::Broadcast | Field::Question
        ) {
            if let Some(chat) = self.field_chat_mut() {
                chat.selection = None;
            }
            self.reveal_message_field_caret();
        } else if field == Field::TemplateMessage {
            self.reveal_template_message_caret();
        } else if field == Field::KeepGoingGoal {
            self.reveal_keep_going_caret();
        }
        self.restart_caret();
        self.frames.invalidate();
        true
    }
    fn field_lifetime(&self, field: Field) -> (String, u64) {
        match field {
            Field::Composer(i) => (
                format!("chat:{}", self.chats[i].identity()),
                self.chats[i].chat.draft_revision.get(),
            ),
            Field::Broadcast => (
                format!("broadcast:{}", self.draft_checkpoint.frontend),
                self.broadcast.draft_revision.get(),
            ),
            Field::Question => {
                let p = self.active_question_panel().unwrap();
                (
                    format!(
                        "question:{}:{}:{}:{}",
                        p.chat, p.card.key, p.recovery_id, p.page
                    ),
                    p.field().draft_revision.get(),
                )
            }
            Field::Find => (
                format!("find:{}", self.find.as_ref().unwrap().paste_session),
                0,
            ),
            Field::Search => (
                format!(
                    "search:{}",
                    self.chat_search.as_ref().unwrap().paste_session
                ),
                0,
            ),
            Field::Rename => (
                format!("rename:{}", self.rename.as_ref().unwrap().session),
                0,
            ),
            Field::NewApp(f) => {
                let form = self.new_app.as_ref().unwrap();
                (
                    format!("newapp:{}:{f:?}", form.paste_identity),
                    form.description_revision.get(),
                )
            }
            Field::TemplateName => match self.template_dialog.as_ref().unwrap() {
                TemplateDialog::Naming { paste_target, .. } => {
                    (format!("template-name:{paste_target}"), 0)
                }
                _ => unreachable!(),
            },
            Field::TemplateMessage => match self.template_dialog.as_ref().unwrap() {
                TemplateDialog::Choosing {
                    message: Some(f), ..
                } => (
                    format!("template-message:{}", f.paste_target),
                    f.layout.content_revision(),
                ),
                _ => unreachable!(),
            },
            Field::KeepGoingGoal => {
                let dialog = self.keep_going_dialog.as_ref().unwrap();
                (
                    format!("keep-going-goal:{}", dialog.paste_target),
                    dialog.layout.content_revision(),
                )
            }
            Field::Settings => (
                format!(
                    "settings:{}:{:?}:{:?}:{:?}",
                    self.settings.paste_session,
                    self.settings.page,
                    self.settings.provider_path_edit,
                    self.settings.git_identity_field()
                ),
                0,
            ),
            Field::AccountName => {
                let (provider, f) = self.settings.account_rename().unwrap();
                (format!("account:{provider:?}:{}", f.id), f.revision)
            }
            Field::Wishlist => {
                let p = self.wishlist.as_ref().unwrap();
                (
                    format!("wishlist:{}:{:?}", p.paste_session, p.comment_owner),
                    self.wishlist_draft_revision,
                )
            }
            Field::PlanFind => (
                format!("plan-find:{}", self.plan_view.as_ref().unwrap().chat),
                0,
            ),
        }
    }
    pub(super) fn reset_composition(&mut self) {
        self.composition.clear_display();
        self.text_input.clear();
        self.composition.pending.clear();
        self.composition.context = None;
        self.composition.source = None;
        self.composition.field = None;
        self.composition.lifetime = None;
        self.composition.revision = self.composition.revision.wrapping_add(1);
        if self.composition.preedit.take().is_some() {
            self.frames.invalidate();
        }
        self.composition.caret.set(None);
    }
    /// Cancel the transient view and fence earlier batches while retaining the
    /// same editable endpoint. Its next settled context publishes the revision.
    pub(super) fn cancel_local_composition(&mut self) {
        self.composition.clear_display();
        self.composition.pending.clear();
        self.composition.revision = self.composition.revision.wrapping_add(1);
        if let Some(context) = self.composition.context.as_mut() {
            context.target.revision = self.composition.revision;
        }
        if self.composition.preedit.take().is_some() {
            self.frames.invalidate();
        }
    }
    /// Detect a local source/selection/focus change before processing batches.
    /// Comparing a bounded advertised window costs at most 4000 UTF-8 bytes,
    /// including while a committed draft holds megabytes.
    pub(super) fn sync_composition_context(&mut self) {
        let field = self.input_field();
        let Some((signature, surrounding)) =
            field
                .and_then(|field| self.field_editor(field))
                .map(|editor| {
                    (
                        (
                            editor.content_key(),
                            editor.text().len(),
                            editor.caret(),
                            editor.anchor(),
                        ),
                        composition::Window::new(editor.text(), editor.caret(), editor.anchor())
                            .ok()
                            .map(|w| w.surrounding),
                    )
                })
        else {
            if self.composition.field.is_some() {
                self.reset_composition();
            }
            return;
        };
        let (lifetime, content_revision) = self.field_lifetime(field.unwrap());
        let new_field = self.composition.lifetime.as_deref() != Some(lifetime.as_str());
        let changed = new_field
            || self.composition.content_revision != content_revision
            || self.composition.field != field
            || self.composition.source != Some(signature)
            || self
                .composition
                .context
                .as_ref()
                .is_some_and(|c| c.surrounding != surrounding);
        if changed {
            self.composition.clear_display();
            if new_field {
                self.text_input.clear();
                self.composition.identity = self.composition.identity.wrapping_add(1);
            }
            self.composition.revision = self.composition.revision.wrapping_add(1);
            self.composition.preedit = None;
            if new_field {
                self.composition.caret.set(None);
            }
            self.composition.field = field;
            self.composition.source = Some(signature);
            self.composition.lifetime = Some(lifetime);
            self.composition.content_revision = content_revision;
            self.frames.invalidate();
        }
        // Unpainted fields report a zero-height caret so the desktop/IME treats it as absent
        // instead of jumping to a bogus position.
        let cursor_rectangle = match self.composition.caret.get() {
            Some(area) => CursorRectangle {
                x: area.x,
                y: area.y,
                width: area.width,
                height: area.height,
            },
            None => self
                .composition
                .context
                .as_ref()
                .filter(|_| !new_field)
                .map(|context| context.cursor_rectangle)
                .unwrap_or_default(),
        };
        self.composition.context = Some(InputContext {
            target: Target {
                identity: self.composition.identity,
                revision: self.composition.revision,
            },
            purpose: if matches!(field, Some(Field::Find | Field::Search | Field::PlanFind)) {
                composition::Purpose::Search
            } else {
                composition::Purpose::Normal
            },
            sensitive: false,
            cursor_rectangle,
            surrounding,
        });
    }
    pub(super) fn publish_input_geometry(&mut self) {
        self.sync_composition_context();
        self.text_input
            .set_context(self.window.wl_surface(), self.composition.context.clone());
    }
    /// Preserve wire order: a completed batch precedes any later local key,
    /// pointer or focus event even when both arrive in the same dispatch.
    pub(super) fn drain_international_input(&mut self) -> bool {
        let mut committed = false;
        while let Some(transaction) = self.composition.pending.pop_front() {
            let commit = transaction.update.commit.is_some();
            committed |= self.apply_input_transaction(transaction) && commit;
        }
        committed
    }
    pub(super) fn settle_international_input(&mut self) {
        self.sync_composition_context();
        self.drain_international_input();
        self.sync_composition_context();
        self.text_input
            .set_context(self.window.wl_surface(), self.composition.context.clone());
    }
    pub(super) fn apply_input_transaction(&mut self, transaction: Transaction) -> bool {
        self.sync_composition_context();
        let Some(context) = self.composition.context.as_ref() else {
            return false;
        };
        let Some(field) = self.composition.field else {
            return false;
        };
        let Some(editor) = self.field_editor(field) else {
            return false;
        };
        let Ok(plan) = composition::apply(
            editor.text(),
            editor.caret(),
            editor.anchor(),
            context,
            &transaction,
        ) else {
            return false;
        };
        let multiline = matches!(
            field,
            Field::Composer(_)
                | Field::Broadcast
                | Field::Question
                | Field::NewApp(NewAppField::Description)
                | Field::TemplateMessage
                | Field::KeepGoingGoal
        );
        if plan.replacements.iter().any(|r| {
            r.text
                .chars()
                .any(|c| c.is_control() && !(multiline && c == '\n'))
        }) {
            return false;
        }
        let limit = match field {
            Field::Find | Field::Search => MAX_TRANSCRIPT_FIND_BYTES,
            Field::PlanFind => crate::MAX_PLAN_VIEW_FIND_BYTES,
            Field::Rename => MAX_CHAT_RENAME_BYTES,
            Field::NewApp(field) => NewAppForm::field_limit(field),
            _ => usize::MAX,
        };
        let removed: usize = plan.replacements.iter().map(|r| r.range.len()).sum();
        let inserted: usize = plan.replacements.iter().map(|r| r.text.len()).sum();
        // A goal's limit is counted in characters, as the store counts it.
        if field == Field::KeepGoingGoal
            && !self.keep_going_goal_admits(
                plan.replacements
                    .iter()
                    .map(|r| editor.text()[r.range.clone()].chars().count())
                    .sum(),
                plan.replacements
                    .iter()
                    .map(|r| r.text.chars().count())
                    .sum(),
            )
        {
            return false;
        }
        if editor
            .text()
            .len()
            .saturating_sub(removed)
            .saturating_add(inserted)
            > limit
        {
            return false;
        }
        // A preedit-only batch changes no Editor, geometry revision, history,
        // recovery or attachment model. An identical commit can still collapse
        // a selection without copying source or adding an undo step.
        let selection_changed = plan.cursor != editor.caret() || plan.anchor != editor.anchor();
        if plan.replacements.is_empty() && selection_changed {
            let Some(editor) = self.field_editor_mut(field) else {
                return false;
            };
            editor.set_selection(plan.cursor, plan.anchor);
            self.sync_composition_context();
        }
        if !plan.replacements.is_empty() {
            if !self.commit_composition(field, &plan) {
                return false;
            }
            self.sync_composition_context();
        }
        if plan.preedit.is_none() {
            self.composition.clear_display();
        }
        let text_changed = self.composition.preedit.as_ref().map(|p| p.text.as_str())
            != plan.preedit.as_ref().map(|p| p.text.as_str());
        if text_changed {
            self.composition.preedit_revision = self.composition.preedit_revision.wrapping_add(1);
        }
        self.composition.preedit = plan.preedit.map(Arc::new);
        self.restart_caret();
        self.frames.invalidate();
        true
    }
    fn commit_composition(&mut self, field: Field, plan: &composition::EditPlan) -> bool {
        match field {
            Field::Composer(i) => {
                let Some(before) = self.begin_projection_mutation(i, "Text input") else {
                    return false;
                };
                let chat = &mut self.chats[i].chat;
                if let Err(error) = chat.input_history.try_composition(&mut chat.input, plan) {
                    self.abort_projection_mutation(i, before, "Text input", error);
                    return false;
                }
                self.finish_projection_mutation(i, before, "Text input")
            }
            Field::Broadcast => {
                let mut applied = false;
                self.edit_broadcast(|chat| {
                    let result = chat.input_history.try_composition(&mut chat.input, plan);
                    applied = result.is_ok();
                    result
                });
                applied
            }
            Field::Question => {
                let mut applied = false;
                self.edit_answer(|chat| {
                    let result = chat.input_history.try_composition(&mut chat.input, plan);
                    applied = result.is_ok();
                    result
                });
                applied
            }
            Field::NewApp(field) => {
                let mut applied = false;
                self.edit_new_app_field(field, |editor, history| {
                    let result = history.try_composition(editor, plan);
                    applied = result.is_ok();
                    result
                });
                applied
            }
            Field::TemplateMessage => {
                let mut applied = false;
                self.edit_template_message(|editor, history| {
                    let result = history.try_composition(editor, plan);
                    applied = result.is_ok();
                    result
                });
                applied
            }
            Field::KeepGoingGoal => {
                let mut applied = false;
                self.edit_keep_going_goal(|editor, history| {
                    let result = history.try_composition(editor, plan);
                    applied = result.is_ok();
                    result
                });
                applied
            }
            _ => {
                let result = match field {
                    Field::Rename => {
                        let f = self.rename.as_mut().unwrap();
                        f.history.try_composition(&mut f.editor, plan)
                    }
                    Field::TemplateName => match self.template_dialog.as_mut().unwrap() {
                        TemplateDialog::Naming { name, history, .. } => {
                            history.try_composition(name, plan)
                        }
                        _ => return false,
                    },
                    Field::Find
                    | Field::Search
                    | Field::Settings
                    | Field::AccountName
                    | Field::Wishlist
                    | Field::PlanFind => self
                        .field_editor_mut(field)
                        .unwrap()
                        .try_apply_composition(plan)
                        .map(|_| true)
                        .map_err(anyhow::Error::from),
                    _ => unreachable!(),
                };
                if let Err(error) = result {
                    self.notice = Some(Notice::navigation_block(
                        "notice.composition_commit_failed",
                        &[],
                        Some(format!("{error:#}")),
                    ));
                    return false;
                }
                match field {
                    Field::Find => self.find_query_changed(),
                    Field::Search => self.chat_search_query_changed(),
                    Field::Wishlist => self.wishlist_comment_changed(),
                    Field::PlanFind => self.plan_view_query_changed(),
                    _ => {}
                }
                true
            }
        }
    }
    fn replaced_row_count(&self, field: Field, range: std::ops::Range<usize>) -> usize {
        let count = |geometry: &DraftGeometry| {
            let first = geometry.lines.partition_point(|r| r.end < range.start);
            let end = geometry.lines.partition_point(|r| r.start <= range.end);
            end.saturating_sub(first).max(1)
        };
        match field {
            Field::Composer(_) | Field::Broadcast | Field::Question => self
                .field_chat()
                .map_or(1, |chat| count(&chat.draft_geometry.borrow().geometry)),
            Field::NewApp(NewAppField::Description) => self
                .new_app
                .as_ref()
                .map_or(1, |f| count(&f.description_geometry.borrow().geometry)),
            Field::TemplateMessage => match self.template_dialog.as_ref() {
                Some(TemplateDialog::Choosing {
                    message: Some(f), ..
                }) => count(&f.layout.cache.borrow().geometry),
                _ => 1,
            },
            Field::KeepGoingGoal => self
                .keep_going_dialog
                .as_ref()
                .map_or(1, |dialog| count(&dialog.layout.cache.borrow().geometry)),
            _ => 1,
        }
    }
    pub(super) fn input_source_key(&self) -> Option<(u64, u64)> {
        let editor = self
            .input_field()
            .and_then(|field| self.field_editor(field))?;
        Some((self.composition.identity, editor.content_key()))
    }
    fn preedit_owner(&self, field: Field) -> Option<Arc<shaping::Views>> {
        let owner = match field {
            Field::Composer(_) | Field::Broadcast | Field::Question => {
                self.field_chat()?.draft_geometry.borrow_mut().work_owner()
            }
            Field::NewApp(NewAppField::Description) => self
                .new_app
                .as_ref()?
                .description_geometry
                .borrow_mut()
                .work_owner(),
            Field::TemplateMessage => match self.template_dialog.as_ref()? {
                TemplateDialog::Choosing {
                    message: Some(f), ..
                } => f.layout.cache.borrow_mut().work_owner(),
                _ => return None,
            },
            Field::KeepGoingGoal => self
                .keep_going_dialog
                .as_ref()?
                .layout
                .cache
                .borrow_mut()
                .work_owner(),
            _ => self.font.editor_work_owner().map_err(anyhow::Error::from),
        };
        owner.ok()
    }
    /// Assemble an immutable committed source once per source key, in one
    /// 4096-byte permit per frame. Preedit changes share that snapshot.
    pub(super) fn advance_composition_layout(&mut self) {
        if let Some(error) = self.composition.failure.borrow_mut().take() {
            self.notice = Some(Notice::navigation_block(
                "notice.composition_display_failed",
                &[],
                Some(error.to_string()),
            ));
            self.frames.invalidate();
        }
        if self.composition.preedit.is_none() {
            return;
        }
        let Some(editor) = self
            .composition
            .field
            .and_then(|field| self.field_editor(field))
        else {
            return;
        };
        let mut original = self.composition.original.borrow_mut();
        if original.key != Some(editor.content_key()) {
            *original = OriginalSource {
                key: Some(editor.content_key()),
                ..Default::default()
            };
        }
        if let Some(snapshot) = self.font.editor_snapshot(editor) {
            original.ready = snapshot;
        }
        if original.ready.is_none()
            && !original.failed
            && self.font.editor_snapshot(editor).is_none()
        {
            let start = original.copying.len();
            let mut end = (start + 4096).min(editor.text().len());
            while !editor.text().is_char_boundary(end) {
                end -= 1;
            }
            if let Err(error) = original.copying.try_reserve(end - start) {
                original.copying = String::new();
                original.failed = true;
                *self.composition.failure.borrow_mut() = Some(error.to_string());
                self.frames.invalidate();
                return;
            }
            original.copying.push_str(&editor.text()[start..end]);
            if end == editor.text().len() {
                original.ready = Some(Arc::new(std::mem::take(&mut original.copying)));
            }
        }
        drop(original);
        if self.composition.layout_pending() {
            self.frames.invalidate();
        }
    }
    /// Paint finalized contextual rows. Committed copy, save, send and undo
    /// never consult this transient paragraph.
    pub(super) fn paint_preedit(&self, canvas: &mut Canvas<'_>) {
        self.composition.viewport_pending.set(false);
        if let Some(caret) = painted_caret() {
            self.composition.caret.set(Some(caret));
        }
        let Some(preedit) = &self.composition.preedit else {
            return;
        };
        let Some(field) = self.composition.field else {
            return;
        };
        let Some(editor) = self.field_editor(field) else {
            return;
        };
        let selection = editor.selection().unwrap_or(editor.caret()..editor.caret());
        let painted = with_painted_rows(|rows| {
            rows.iter()
                .filter(|row| row.editor_id == std::ptr::from_ref(editor) as usize)
                .cloned()
                .collect::<Vec<_>>()
        });
        let Some(row) = painted
            .iter()
            .find(|row| row.source.start <= selection.start && row.source.end >= selection.start)
            .or(painted.first())
        else {
            return;
        };
        let key = PreeditKey {
            revision: self.composition.revision,
            preedit: self.composition.preedit_revision,
            face: self.font.shape_identity(),
            theme: seeddesk_ui::appearance::face_key(
                seeddesk_ui::appearance::theme::FaceRole::Interface,
            ),
            size: row.size.to_bits(),
            width: row.area.width,
            scale: self.scale.to_bits(),
            wrapped: row.wrapped,
        };
        let mut original = self.composition.original.borrow_mut();
        if original.key != Some(editor.content_key()) {
            *original = OriginalSource {
                key: Some(editor.content_key()),
                ..Default::default()
            };
        }
        // Small fields settle in the frame that received the batch. Larger
        // snapshots advance after painting, once per frame, on the same permit.
        if original.ready.is_none() && editor.text().len() <= 4096 {
            original.ready = Some(Arc::new(editor.text().to_owned()));
        }
        let mut display = self.composition.display.borrow_mut();
        if display.as_ref().is_none_or(|d| d.key != key) {
            original.failed = false;
            let (previous, previous_views, previous_paints) = display.take().map_or_else(
                || (None, None, Default::default()),
                |d| (d.overlay, d.views, d.paints),
            );
            let shown_preedit = previous
                .as_ref()
                .map_or(0..preedit.text.len(), |old| old.preedit.clone());
            let shown_cursor = previous.as_ref().map_or_else(
                || usize::try_from(preedit.cursor_begin).ok(),
                |old| old.cursor,
            );
            *display = Some(PreeditDisplay {
                key,
                overlay: previous,
                ready: false,
                request: None,
                ticket: None,
                views: previous_views,
                paints: previous_paints,
                preedit: shown_preedit,
                cursor: shown_cursor,
            });
        }
        let display = display.as_mut().unwrap();
        if let Some(ticket) = &display.ticket {
            if let Some(result) = ticket.poll() {
                display.ticket = None;
                match result {
                    Ok(overlay) => {
                        display.preedit = overlay.preedit.clone();
                        display.cursor = overlay.cursor;
                        display.replace_overlay(overlay);
                        display.ready = true;
                    }
                    Err(shaping::OverlayError::Obsolete) => display.ready = true,
                    Err(shaping::OverlayError::Failed(error)) => {
                        display.ready = true;
                        display.request = None;
                        original.ready = None;
                        original.copying = String::new();
                        original.failed = true;
                        *self.composition.failure.borrow_mut() = Some(error);
                    }
                }
            }
        }
        if !display.ready && display.ticket.is_none() {
            if display.request.is_none() {
                if let Some(source) = &original.ready {
                    display.request = Some(shaping::OverlayRequest {
                        source: source.clone(),
                        selection: selection.clone(),
                        preedit: preedit.clone(),
                        size: row.size,
                        width: if row.wrapped {
                            row.area.width as f32
                        } else {
                            f32::MAX
                        },
                        face: key.theme.face,
                        font: self.font.layout_worker_font(),
                        objects: self
                            .field_chat()
                            .filter(|_| {
                                matches!(
                                    field,
                                    Field::Composer(_) | Field::Broadcast | Field::Question
                                )
                            })
                            .map_or_else(Vec::new, |chat| {
                                chat.pictures
                                    .iter()
                                    .map(|picture| {
                                        (
                                            picture.mark,
                                            (crate::draft_picture_display_size(
                                                picture,
                                                crate::PICTURE_ROWS,
                                            )
                                            .0 + crate::PICTURE_GAP * 2)
                                                as f32,
                                        )
                                    })
                                    .collect()
                            }),
                        heights: self
                            .field_chat()
                            .filter(|_| {
                                matches!(
                                    field,
                                    Field::Composer(_) | Field::Broadcast | Field::Question
                                )
                            })
                            .map_or_else(Vec::new, |chat| {
                                chat.pictures
                                    .iter()
                                    .map(|picture| {
                                        (
                                            picture.mark,
                                            crate::picture_line_rows_for_budget(
                                                picture,
                                                crate::PICTURE_ROWS,
                                            ),
                                        )
                                    })
                                    .collect()
                            }),
                    });
                }
            }
            if let Some(request) = display.request.take() {
                if request.source.len() + request.preedit.text.len() <= 4096 {
                    match shaping::prepare_overlay(request, || false, |_| {}) {
                        Ok(overlay) => {
                            display.preedit = overlay.preedit.clone();
                            display.cursor = overlay.cursor;
                            display.replace_overlay(overlay);
                            display.ready = true;
                        }
                        Err(error) => {
                            display.ready = true;
                            original.ready = None;
                            original.copying = String::new();
                            original.failed = true;
                            *self.composition.failure.borrow_mut() = Some(error);
                        }
                    }
                } else if let Some(views) = self.preedit_owner(field) {
                    match views.overlay(request) {
                        Ok(ticket) => {
                            display.ticket = Some(ticket);
                            display.views = Some(views);
                        }
                        Err(request) => display.request = Some(*request),
                    }
                } else {
                    display.ready = true;
                    original.ready = None;
                    original.copying = String::new();
                    original.failed = true;
                    *self.composition.failure.borrow_mut() = Some(
                        "The layout worker is unavailable. Try editing the field again.".into(),
                    );
                }
            }
        }
        drop(original);
        let Some(overlay) = &display.overlay else {
            return;
        };
        display.cursor = usize::try_from(preedit.cursor_begin)
            .ok()
            .map(|byte| overlay.preedit.start + byte);
        let rows = &overlay.rows;
        let cursor = display.cursor.unwrap_or(display.preedit.start);
        let candidate_row = rows
            .lines
            .partition_point(|range| range.end < cursor)
            .min(rows.lines.len().saturating_sub(1));
        let band_top = painted
            .iter()
            .map(|row| row.area.y)
            .min()
            .unwrap_or(row.area.y);
        let band_bottom = painted
            .iter()
            .map(|row| row.area.y + row.area.height)
            .max()
            .unwrap_or(row.area.y + row.area.height);
        let line_height = row.line_height.max(1);
        let anchor_original = row.source.start;
        let mapped_anchor = if anchor_original <= selection.start {
            anchor_original - overlay.replaced.start.min(anchor_original)
        } else if anchor_original < selection.end {
            display.preedit.start
        } else {
            anchor_original
                .saturating_sub(overlay.replaced.start)
                .saturating_sub(selection.len())
                .saturating_add(preedit.text.len())
        };
        let anchor_byte = mapped_anchor;
        let anchor_row = rows
            .lines
            .partition_point(|range| range.end < anchor_byte)
            .min(rows.lines.len().saturating_sub(1));
        let tops = &overlay.row_tops;
        let row_y = |index: usize| {
            tops[index]
                .saturating_mul(i64::from(line_height))
                .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
        };
        let mut top = row.area.y.saturating_sub(row_y(anchor_row));
        let candidate_top = top.saturating_add(row_y(candidate_row));
        if candidate_top < band_top {
            top = band_top.saturating_sub(row_y(candidate_row));
        }
        if candidate_top + line_height > band_bottom {
            top = band_bottom - line_height - row_y(candidate_row);
        }
        let baseline_offset = row.baseline - row.area.y - (row.area.height - line_height).max(0);
        let shifted_rows = rows.lines.len() as i64
            - self.replaced_row_count(field, overlay.replaced.clone()) as i64;
        let row_shift = shifted_rows
            .saturating_mul(i64::from(line_height))
            .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        let clip = Area {
            x: row.area.x,
            y: band_top,
            width: row.area.width,
            height: band_bottom - band_top,
        };
        let mut candidate = Area {
            width: crate::caret_width(),
            ..row.area
        };
        canvas.clipped(clip, |canvas| {
            fill_rect(
                canvas,
                clip.x,
                clip.y,
                clip.width,
                clip.height,
                themed(|p| p.field.fill),
            );
            for original in &painted {
                if original.source.end < overlay.replaced.start
                    || original.source.start > overlay.replaced.end
                {
                    if let Some(line) = &original.layout {
                        let shift = if original.source.start >= overlay.replaced.end {
                            row_shift
                        } else {
                            0
                        };
                        crate::ui::paint::draw_layout(
                            canvas,
                            &self.font,
                            original.left,
                            original.baseline.saturating_add(shift),
                            line,
                            0..line.source_len,
                            original.size,
                            original.color,
                            Default::default(),
                            clip.y,
                            clip.y + clip.height,
                        );
                    }
                }
            }
            let first = tops
                .partition_point(|offset| {
                    offset.saturating_mul(i64::from(line_height)) <= i64::from(band_top - top)
                })
                .saturating_sub(1);
            let end = tops.partition_point(|offset| {
                offset.saturating_mul(i64::from(line_height)) < i64::from(band_bottom - top)
            });
            for index in first..end.min(rows.lines.len()) {
                let line = &rows.layouts[index];
                let range = &rows.lines[index];
                let y = top.saturating_add(row_y(index));
                let height = rows.heights[index].saturating_mul(line_height);
                let baseline = y + height - line_height + baseline_offset;
                let at = cursor.saturating_sub(range.start).min(range.len());
                let x = if rows.cheap[index] {
                    line.width * at as f32 / range.len().max(1) as f32
                } else {
                    line.caret_x(seeddesk_ui::text_layout::Caret {
                        byte: at,
                        ..Default::default()
                    })
                    .unwrap_or(0.0)
                };
                let pan = if row.wrapped {
                    0.0
                } else {
                    (x - clip.width as f32 + 2.0).max(0.0)
                };
                let left = row.left - pan.round() as i32;
                if index == candidate_row {
                    candidate = Area {
                        x: left + x.round() as i32,
                        y: y + height - line_height,
                        width: crate::caret_width(),
                        height: line_height,
                    };
                }
                let mut paint = line.clone();
                if let Some(index) = &rows.indices[index] {
                    if let Some(views) = &display.views {
                        let area = Area {
                            x: clip.x - left,
                            y: clip.y - baseline,
                            width: clip.width,
                            height: clip.height,
                        };
                        let key = (area, self.scale.to_bits());
                        let state = display.paints.entry(Arc::as_ptr(index) as usize).or_insert(
                            PreeditPaint {
                                key,
                                last: None,
                                failed: false,
                                #[cfg(test)]
                                attempts: 0,
                            },
                        );
                        if state.key != key {
                            state.key = key;
                            state.failed = false;
                        }
                        if !state.failed {
                            #[cfg(test)]
                            {
                                state.attempts += 1;
                            }
                            match views.paint_view(index, area, 2.0 / self.scale) {
                                Ok((view, pending)) => {
                                    self.composition
                                        .viewport_pending
                                        .set(self.composition.viewport_pending.get() || pending);
                                    if let Some(view) = view {
                                        state.last = Some(view.line.clone());
                                    }
                                }
                                Err(error) => {
                                    state.failed = true;
                                    *self.composition.failure.borrow_mut() = Some(error);
                                }
                            }
                        }
                        if let Some(last) = &state.last {
                            paint = last.clone();
                        } else {
                            continue;
                        }
                    }
                }
                if let (Ok(begin), Ok(end)) = (
                    usize::try_from(preedit.cursor_begin),
                    usize::try_from(preedit.cursor_end),
                ) {
                    let selected = (overlay.preedit.start + begin.min(end))
                        .max(range.start)
                        .saturating_sub(range.start)
                        ..(overlay.preedit.start + begin.max(end))
                            .min(range.end)
                            .saturating_sub(range.start);
                    for span in line.selection_rectangles(selected) {
                        crate::ui::skins::on(canvas).field_selection(
                            Area {
                                x: left + span.x.round() as i32,
                                y: y + height - line_height,
                                width: span.width.ceil() as i32,
                                height: line_height,
                            },
                            &crate::ui::skins::looks::field_marks(),
                        );
                    }
                }
                crate::ui::paint::draw_layout(
                    canvas,
                    &self.font,
                    left,
                    baseline,
                    &paint,
                    0..line.source_len,
                    row.size,
                    row.color,
                    Default::default(),
                    clip.y,
                    clip.y + clip.height,
                );
                if let Some(chat) = self.field_chat() {
                    crate::paint_draft_objects(
                        canvas,
                        &self.font,
                        &rows.object_positions[index],
                        &chat.pictures,
                        crate::PICTURE_ROWS,
                        left,
                        y,
                        height,
                    );
                }
                let selected = display
                    .preedit
                    .start
                    .max(range.start)
                    .saturating_sub(range.start)
                    ..display
                        .preedit
                        .end
                        .min(range.end)
                        .saturating_sub(range.start);
                if selected.start < selected.end {
                    for span in line.selection_rectangles(selected) {
                        fill_rect(
                            canvas,
                            left + span.x.round() as i32,
                            baseline + 2,
                            span.width.ceil() as i32,
                            1,
                            row.color,
                        );
                    }
                }
            }
        });
        if preedit.cursor_begin >= 0 && display.cursor.is_some() {
            crate::ui::skins::on(canvas)
                .field_caret(candidate, &crate::ui::skins::looks::field_marks());
        }
        self.composition.caret.set(Some(candidate));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::headless::HeadlessMutator;

    #[test]
    fn international_preedit_view_failure_keeps_matching_ink_and_retries_changed_view() {
        seeddesk_test_seal::seal_test!();
        fn draw(window: &mut HeadlessMutator) {
            window.mutator.frames.invalidate();
            window.draw();
        }
        let mut window = HeadlessMutator::open();
        let chat = window.store_chat("79797979797979797979797979797979");
        window.mutator.select_chat(chat);
        window.focus();
        window.mutator.select_settings();
        window.mutator.select_settings_page(SettingsPage::General);
        window.mutator.settings.general_path_focused = true;
        let source = "a".repeat(4000);
        let transient = "b".repeat(200);
        window.mutator.settings.path_editor = Editor::with_text(source.clone());
        window.mutator.sync_composition_context();
        window.compose(composition::Update {
            preedit: Some(Preedit {
                text: transient.clone(),
                cursor_begin: 200,
                cursor_end: 200,
            }),
            ..Default::default()
        });
        draw(&mut window);
        {
            let display = window.mutator.composition.display.borrow();
            let display = display.as_ref().unwrap();
            if let Some(ticket) = &display.ticket {
                ticket.wait_ready().unwrap();
            } else {
                assert!(display.ready, "the paragraph finished during the frame");
            }
        }
        draw(&mut window);
        let views = window
            .mutator
            .composition
            .display
            .borrow()
            .as_ref()
            .unwrap()
            .views
            .as_ref()
            .unwrap()
            .clone();
        views.wait_for_view().unwrap();
        draw(&mut window);
        let (index, key, subset) = {
            let display = window.mutator.composition.display.borrow();
            let display = display.as_ref().unwrap();
            let index = display.overlay.as_ref().unwrap().rows.indices[0]
                .as_ref()
                .unwrap()
                .clone();
            let state = &display.paints[&(Arc::as_ptr(&index) as usize)];
            (
                index,
                state.key,
                state.last.clone().expect("settled visible ink"),
            )
        };
        assert!(index.line().glyphs.len() > 4096);
        assert!(subset.glyphs.len() < 4096);
        assert!(subset.carets.is_empty());
        let caret = window.mutator.composition.caret.get();
        assert!(!window.mutator.composition.layout_pending());
        window.mutator.notice = None;
        views.fail_view_for_test(
            &index,
            key.0,
            2.0 / window.mutator.scale,
            "The preedit viewport could not be prepared.".into(),
        );
        draw(&mut window);
        assert!(window
            .mutator
            .notice
            .take()
            .unwrap()
            .contains("preedit viewport"));
        assert!(!window.mutator.composition.layout_pending());
        assert_eq!(caret, window.mutator.composition.caret.get());
        let attempts = {
            let display = window.mutator.composition.display.borrow();
            let state = &display.as_ref().unwrap().paints[&(Arc::as_ptr(&index) as usize)];
            assert!(state.failed);
            assert!(Arc::ptr_eq(&subset, state.last.as_ref().unwrap()));
            state.attempts
        };
        for _ in 0..3 {
            draw(&mut window);
            assert!(window.mutator.notice.take().is_none());
            assert!(!window.mutator.composition.layout_pending());
            let display = window.mutator.composition.display.borrow();
            let state = &display.as_ref().unwrap().paints[&(Arc::as_ptr(&index) as usize)];
            assert_eq!(attempts, state.attempts);
            assert!(Arc::ptr_eq(&subset, state.last.as_ref().unwrap()));
        }
        // Cursor-only preedit changes retain the full paragraph while changing
        // its horizontal viewport, which permits a fresh query after failure.
        window.compose(composition::Update {
            preedit: Some(Preedit {
                text: transient,
                cursor_begin: 0,
                cursor_end: 0,
            }),
            ..Default::default()
        });
        draw(&mut window);
        {
            let display = window.mutator.composition.display.borrow();
            let display = display.as_ref().unwrap();
            let state = &display.paints[&(Arc::as_ptr(&index) as usize)];
            assert_ne!(key, state.key);
            assert!(!state.failed);
            assert!(state.attempts > attempts);
            assert!(Arc::ptr_eq(
                &index,
                display.overlay.as_ref().unwrap().rows.indices[0]
                    .as_ref()
                    .unwrap()
            ));
        }
        views.wait_for_view().unwrap();
        draw(&mut window);
        assert!(!window.mutator.composition.layout_pending());
        assert!(window.mutator.notice.take().is_none());
        assert_eq!(window.mutator.settings.path_editor.text(), source);
    }
}
