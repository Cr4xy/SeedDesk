//! Composition for the custom document; small fields use the shared Field host.
use super::{App, ContentState};
use crate::document::{Cursor, Document};
use crate::editor::RowText;
use crate::view::Layout;
use seeddesk_ui::composition::{
    Context, CursorRectangle, Preedit, Purpose, Target, Transaction, Window,
};
use std::{cell::RefCell, ops::Range, sync::Arc};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Subject {
    id: String,
    revision: u64,
    selection_revision: u64,
    cursors: Vec<Cursor>,
    focus: u64,
}

#[derive(Default)]
pub(super) struct State {
    subject: Option<Subject>,
    epoch: u64,
    context: Option<Context>,
    preedit: Option<Preedit>,
    overlay: Option<Overlay>,
}

impl State {
    fn clear(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.subject = None;
        self.context = None;
        self.preedit = None;
        self.overlay = None;
    }
}

/// Only the source paragraphs touched by the primary selection are retained.
/// Source and history stay in Document; display bytes are never persisted.
pub(crate) struct Overlay {
    pub source: Arc<str>,
    replaced: Range<usize>,
    affected: Range<usize>,
    pub preedit: Range<usize>,
    cache: RefCell<crate::editor::Cache>,
    key: Option<(u64, i32, i32, i32, bool)>,
    rows: Vec<RowText>,
}
impl Overlay {
    fn new(document: &Document, preedit: &Preedit) -> Self {
        let replaced = document
            .selection()
            .unwrap_or(document.caret()..document.caret());
        let first = document.position_of(replaced.start).line;
        let last = document.position_of(replaced.end).line;
        let affected =
            document.line_start(first)..document.line_start(last) + document.line(last).len();
        let mut text = String::with_capacity(
            replaced.start - affected.start + preedit.text.len() + affected.end - replaced.end,
        );
        text.push_str(&document.text()[affected.start..replaced.start]);
        let start = text.len();
        text.push_str(&preedit.text);
        let end = text.len();
        text.push_str(&document.text()[replaced.end..affected.end]);
        Self {
            source: Arc::from(text),
            replaced,
            affected,
            preedit: start..end,
            cache: Default::default(),
            key: None,
            rows: Vec::new(),
        }
    }
    fn prepare(&mut self, layout: &Layout, wrapping: bool) -> bool {
        layout.editor_font.0.set_scale(1);
        let key = (
            layout.editor_font.0.layout_key(),
            layout.editor_size,
            layout.text.width,
            layout.advance,
            wrapping,
        );
        if self.key == Some(key) {
            return false;
        }
        self.rows = crate::editor::snapshot_rows(&self.source, &self.cache, layout, wrapping);
        self.key = Some(key);
        true
    }
    fn original_rows(&self, tab: &super::Tab) -> Range<usize> {
        tab.row_of(self.affected.start)..tab.row_of(self.affected.end) + 1
    }
    pub fn source_to_display(&self, byte: usize) -> usize {
        if byte <= self.replaced.start {
            byte.saturating_sub(self.affected.start)
        } else if byte < self.replaced.end {
            self.preedit.start
        } else {
            self.preedit.end + byte - self.replaced.end
        }
    }
    pub fn display_to_source(&self, byte: usize) -> usize {
        if byte <= self.preedit.start {
            self.affected.start + byte
        } else if byte < self.preedit.end {
            self.replaced.start
        } else {
            self.replaced.end + byte - self.preedit.end
        }
    }
    /// Existing marks follow the source prefix and suffix. The selected
    /// committed bytes displaced by preedit have no transient display range.
    pub fn source_ranges(&self, range: Range<usize>) -> Vec<Range<usize>> {
        let start = range.start.max(self.affected.start);
        let end = range.end.min(self.affected.end);
        let mut ranges = Vec::with_capacity(2);
        let left_end = end.min(self.replaced.start);
        if start < left_end {
            ranges.push(start - self.affected.start..left_end - self.affected.start);
        }
        let right_start = start.max(self.replaced.end);
        if right_start < end {
            ranges.push(
                self.preedit.end + right_start - self.replaced.end
                    ..self.preedit.end + end - self.replaced.end,
            );
        }
        ranges
    }
    fn local_row(&self, byte: usize) -> usize {
        self.rows
            .partition_point(|row| row.source_start() <= byte)
            .saturating_sub(1)
    }
    fn positioned(
        &self,
        local: usize,
        layout: &Layout,
        tab: &super::Tab,
        scroll_row: usize,
        scroll_column: usize,
    ) -> Option<RowText> {
        let mut row = self.rows.get(local)?.clone();
        row.x += layout.text.x - scroll_column as i32 * layout.advance;
        row.y = layout.text.y
            + (self.original_rows(tab).start as i32 + local as i32 - scroll_row as i32)
                * layout.line_height;
        Some(row)
    }
    fn point(
        &self,
        byte: usize,
        layout: &Layout,
        tab: &super::Tab,
        scroll_row: usize,
        scroll_column: usize,
    ) -> (i32, i32) {
        self.positioned(self.local_row(byte), layout, tab, scroll_row, scroll_column)
            .map_or((layout.text.x, layout.text.y), |row| {
                (row.caret_x(byte, Default::default()), row.y)
            })
    }
}

impl App {
    /// Whether keys go to the text in the window, editable or not, rather than to a field, a
    /// panel or the divider.
    pub(crate) fn text_has_keys(&self) -> bool {
        self.focused
            && !self.choosing()
            && self.modal.is_none()
            && !self.spelling_panel_open()
            && !self.print.active()
            && !self.typing_in_find()
            && !self.compare_split.has_keys()
            && self.context_menu.is_none()
    }

    fn composition_subject(&self) -> Option<Subject> {
        if self.viewer() || !self.text_has_keys() || self.reference_has_focus() {
            return None;
        }
        let tab = self.active_tab()?;
        if tab.snapshot.is_some()
            || tab.rendering()
            || tab.content_state != ContentState::Ready
            || self.local_note_deletion_blocks(&tab.record.id)
        {
            return None;
        }
        Some(Subject {
            id: tab.record.id.clone(),
            revision: tab.document.revision(),
            selection_revision: tab.document.selection_revision(),
            cursors: tab.document.cursors(),
            focus: self.focus_intent,
        })
    }

    pub fn cancel_composition(&mut self) {
        self.redraw |= self.composition.preedit.is_some();
        self.composition.clear();
    }

    pub fn document_preedit(&self) -> Option<&Preedit> {
        (self.composition.subject == self.composition_subject())
            .then_some(self.composition.preedit.as_ref())
            .flatten()
    }

    pub fn composition_context(&mut self, layout: &Layout) -> Option<Context> {
        let Some(subject) = self.composition_subject() else {
            self.cancel_composition();
            return None;
        };
        if self.composition.subject.as_ref() != Some(&subject) {
            self.composition.clear();
            self.composition.subject = Some(subject);
        }
        let scale = self.scale.max(1);
        self.prepare_composition(layout);
        let tab = self.active_tab()?;
        let document = &tab.document;
        let (x, y) = self
            .composition_caret(layout)
            .unwrap_or_else(|| crate::editor::caret_point(self, layout, document.caret()));
        let context = Context {
            target: Target {
                identity: crate::document::hash_bytes(tab.record.id.as_bytes()),
                revision: self.composition.epoch,
            },
            purpose: Purpose::Normal,
            sensitive: false,
            cursor_rectangle: CursorRectangle {
                x: x / scale,
                y: y / scale,
                width: 2,
                height: (layout.line_height / scale).max(1),
            },
            surrounding: Window::new(
                document.text(),
                document.caret(),
                document.selection_anchor(),
            )
            .ok()
            .filter(|w| !w.surrounding.text.contains('\0'))
            .map(|w| w.surrounding),
        };
        self.composition.context = Some(context.clone());
        Some(context)
    }

    pub(crate) fn composition_overlay(&self) -> Option<&Overlay> {
        self.document_preedit()
            .and(self.composition.overlay.as_ref())
    }
    pub fn prepare_composition(&mut self, layout: &Layout) -> bool {
        if self.document_preedit().is_none() {
            return false;
        }
        if self.composition.overlay.is_none() {
            self.composition.overlay = self.document_preedit().and_then(|preedit| {
                self.active_tab()
                    .map(|tab| Overlay::new(&tab.document, preedit))
            });
        }
        let wrapping = self.wrapping();
        self.composition
            .overlay
            .as_mut()
            .is_some_and(|overlay| overlay.prepare(layout, wrapping))
    }
    pub fn composition_row_count(&self, committed: usize) -> usize {
        self.composition_overlay()
            .zip(self.active_tab())
            .map_or(committed, |(overlay, tab)| {
                committed + overlay.rows.len() - overlay.original_rows(tab).len()
            })
    }
    pub fn composition_source_row(&self, display: usize) -> Option<usize> {
        let Some((overlay, tab)) = self.composition_overlay().zip(self.active_tab()) else {
            return Some(display);
        };
        let original = overlay.original_rows(tab);
        if display < original.start {
            Some(display)
        } else if display < original.start + overlay.rows.len() {
            None
        } else {
            Some(display - overlay.rows.len() + original.len())
        }
    }
    pub fn composition_row(&self, layout: &Layout, display: usize) -> Option<RowText> {
        let overlay = self.composition_overlay()?;
        let tab = self.active_tab()?;
        let local = display.checked_sub(overlay.original_rows(tab).start)?;
        overlay.positioned(
            local,
            layout,
            tab,
            self.scroll_row.offset(),
            self.scroll_column.offset(),
        )
    }
    pub fn composition_caret(&self, layout: &Layout) -> Option<(i32, i32)> {
        let preedit = self.document_preedit()?;
        let overlay = self.composition_overlay()?;
        let tab = self.active_tab()?;
        let byte = overlay.preedit.start + usize::try_from(preedit.cursor_begin).unwrap_or(0);
        Some(overlay.point(
            byte,
            layout,
            tab,
            self.scroll_row.offset(),
            self.scroll_column.offset(),
        ))
    }
    pub fn composition_source_caret(&self, layout: &Layout, byte: usize) -> (i32, i32) {
        let (mut x, mut y) = crate::editor::caret_point(self, layout, byte);
        if let Some((overlay, tab)) = self.composition_overlay().zip(self.active_tab()) {
            if overlay.affected.contains(&byte) || byte == overlay.affected.end {
                (x, y) = overlay.point(
                    overlay.source_to_display(byte),
                    layout,
                    tab,
                    self.scroll_row.offset(),
                    self.scroll_column.offset(),
                );
            } else if byte > overlay.affected.end {
                y += (overlay.rows.len() as i32 - overlay.original_rows(tab).len() as i32)
                    * layout.line_height;
            }
        }
        (x, y)
    }
    pub fn reveal_composition(&mut self) {
        if let Some((overlay, tab)) = self.composition_overlay().zip(self.active_tab()) {
            let byte = overlay.preedit.start
                + usize::try_from(self.document_preedit().unwrap().cursor_begin).unwrap_or(0);
            let row = overlay.original_rows(tab).start + overlay.local_row(byte);
            self.scroll_row.reveal(row, 1, self.rows_extent());
        }
    }

    pub fn composition_transaction(&mut self, transaction: &Transaction) -> bool {
        if self.composition.subject != self.composition_subject() {
            self.cancel_composition();
            return false;
        }
        let Some(context) = self.composition.context.clone() else {
            return false;
        };
        let Some(tab) = self.active_tab_mut() else {
            return false;
        };
        let Ok(plan) = tab.document.apply_composition(&context, transaction) else {
            return false;
        };
        if plan.committed {
            tab.touched(std::time::Instant::now());
            self.after_edit();
            self.composition.clear();
            self.composition.subject = self.composition_subject();
        }
        let same_text = self.composition.preedit.as_ref().map(|p| &p.text)
            == plan.preedit.as_ref().map(|p| &p.text);
        if !same_text {
            self.composition.overlay = plan.preedit.as_ref().and_then(|preedit| {
                self.active_tab()
                    .map(|tab| Overlay::new(&tab.document, preedit))
            });
        }
        self.composition.preedit = plan.preedit;
        self.redraw = true;
        true
    }
}
