//! Wrapped multi-line editing on the shared field, history, and clipboard.
//! Use `Field::default().with_multiline()`; `field_input::Host` covers the whole content box and
//! the shell routes 2D selection and wheel input through it.

use crate::{
    canvas::Canvas,
    field_input::{Inks, View},
    geom::Rect,
    scroll_view::{Extent, ScrollView},
    scrollbar::{Look, Scrollbar},
    text::Text,
    widget::{Hierarchy, WidgetSource},
    widget_source,
};
use seeddesk_ui::{
    text_layout::{Caret, LineLayout, Paragraph as TextParagraph, SelectionRectangle},
    TextFieldModifiers,
};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    ops::Range,
    sync::Arc,
    time::Instant,
};

pub const DEFINITION: WidgetSource = widget_source!(Definition);
pub const DRAW: WidgetSource = widget_source!(Draw);
pub const HIT_TEST: WidgetSource = widget_source!(HitTest);
pub const ACTION: WidgetSource = widget_source!(Action);
/// Attach these to an app's existing text-field answer.
pub const SOURCES: &[WidgetSource] = &[DEFINITION, DRAW, HIT_TEST, ACTION];

#[derive(Clone, Debug, Default)]
pub(crate) struct State {
    scroll: Cell<ScrollView>,
    /// The [`crate::field::mouse_losses`] count a scrollbar hold began under.
    held_losses: Cell<u64>,
    followed: Cell<Option<(u64, i32, i32, u32)>>,
    preferred_x: Cell<Option<i32>>,
    vertical_token: Cell<Option<(u64, u64)>>,
    cache: RefCell<Option<Cached>>,
    row_hint: Cell<Option<(usize, usize)>>,
    display_edit: RefCell<Option<DisplayEdit>>,
    #[cfg(test)]
    examined_bytes: Cell<usize>,
    #[cfg(test)]
    wrapped_paragraphs: Cell<usize>,
}
#[derive(Clone)]
struct Cached {
    token: (u64, u64),
    width: i32,
    size: u32,
    line_height: i32,
    metrics: u64,
    rows: Arc<[Range<usize>]>,
    paragraphs: Vec<Paragraph>,
    shaped: VecDeque<ShapedRow>,
    shaped_bytes: usize,
    // Separate from bounded cache so oversized viewport/caret rows are not evicted.
    active_keys: Vec<(Arc<TextParagraph>, Range<usize>)>,
    active: Vec<ShapedRow>,
    last_hit: Option<ShapedRow>,
}
impl std::fmt::Debug for Cached {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cached")
            .field("token", &self.token)
            .field("rows", &self.rows)
            .field("paragraphs", &self.paragraphs)
            .field("historical_bytes", &self.shaped_bytes)
            .field("active_rows", &self.active.len())
            .finish()
    }
}
#[derive(Clone)]
struct Paragraph {
    range: Range<usize>,
    /// Relative offsets let unchanged layouts survive edits earlier in source.
    rows: Arc<[Range<usize>]>,
    analysis: Arc<TextParagraph>,
}
impl std::fmt::Debug for Paragraph {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Paragraph")
            .field("range", &self.range)
            .field("rows", &self.rows)
            .finish()
    }
}
#[derive(Clone)]
struct ShapedRow {
    analysis: Arc<TextParagraph>,
    range: Range<usize>,
    line: Arc<LineLayout>,
    bytes: usize,
}
impl std::fmt::Debug for ShapedRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShapedRow")
            .field("range", &self.range)
            .field("bytes", &self.bytes)
            .finish()
    }
}
// Historical geometry stays bounded after scrolling through a document;
// active viewport and caret rows remain owned separately.
const MAX_SHAPED_ROWS: usize = 128;
const MAX_SHAPED_BYTES: usize = 1024 * 1024;
#[derive(Clone, Debug)]
struct DisplayEdit {
    from: (u64, u64),
    to: (u64, u64),
    old: Range<usize>,
    new_len: usize,
}
impl State {
    pub(crate) fn release(&self) {
        let mut scroll = self.scroll.get();
        scroll.release();
        self.scroll.set(scroll);
    }
    pub(crate) fn reset(&self) {
        self.scroll.set(ScrollView::new());
        self.followed.set(None);
        self.preferred_x.set(None);
        self.vertical_token.set(None);
        self.cache.replace(None);
        self.row_hint.set(None);
        self.display_edit.replace(None);
    }
    /// Record the only changed display range without retaining source bytes.
    /// Several candidate updates before the next paint coalesce in place.
    pub(crate) fn display_changed(
        &self,
        from: (u64, u64),
        to: (u64, u64),
        old: Range<usize>,
        new_len: usize,
    ) {
        let cache = self.cache.borrow();
        let mut pending = self.display_edit.borrow_mut();
        if cache.as_ref().is_some_and(|cache| cache.token == from) {
            *pending = Some(DisplayEdit {
                from,
                to,
                old,
                new_len,
            });
        } else if let Some(edit) = pending.as_mut().filter(|edit| {
            edit.to == from && edit.old.start == old.start && edit.new_len == old.len()
        }) {
            edit.to = to;
            edit.new_len = new_len;
        } else {
            *pending = None;
        }
    }
    pub(crate) fn display_selection_changed(&self, from: (u64, u64), to: (u64, u64)) {
        self.followed.set(None);
        self.row_hint.set(None);
        let mut cache = self.cache.borrow_mut();
        if let Some(cache) = cache.as_mut().filter(|cache| cache.token == from) {
            cache.token = to;
        } else if let Some(edit) = self
            .display_edit
            .borrow_mut()
            .as_mut()
            .filter(|edit| edit.to == from)
        {
            edit.to = to;
        }
    }
    #[cfg(test)]
    pub(crate) fn layout_work(&self) -> (usize, usize) {
        (self.examined_bytes.get(), self.wrapped_paragraphs.get())
    }
}

/// Soft wraps preserve all bytes; hard breaks are excluded from row ranges.
fn wrap_paragraph(view: &View<'_>, paragraph: &TextParagraph, width: i32) -> Vec<Range<usize>> {
    #[cfg(test)]
    {
        let state = view.field.text_box.as_deref().unwrap();
        state
            .examined_bytes
            .set(state.examined_bytes.get() + paragraph.text().len());
        state
            .wrapped_paragraphs
            .set(state.wrapped_paragraphs.get() + 1);
    }
    view.text.wrap_paragraph(paragraph, view.size, width)
}
fn paragraphs(view: &View<'_>, text: &str, width: i32, base: usize) -> Vec<Paragraph> {
    seeddesk_ui::text_layout::paragraph_ranges(text)
        .map(|range| {
            let analysis = view.text.layout_paragraph(Arc::from(&text[range.clone()]));
            Paragraph {
                range: base + range.start..base + range.end,
                rows: wrap_paragraph(view, &analysis, width).into(),
                analysis,
            }
        })
        .collect()
}
fn rows(paragraphs: &[Paragraph]) -> Arc<[Range<usize>]> {
    paragraphs
        .iter()
        .flat_map(|paragraph| {
            paragraph
                .rows
                .iter()
                .map(|row| paragraph.range.start + row.start..paragraph.range.start + row.end)
        })
        .collect::<Vec<_>>()
        .into()
}
impl Cached {
    fn active_rows(&mut self, first: usize, count: usize, caret: usize) {
        self.active_keys.clear();
        for row in (first..first.saturating_add(count).min(self.rows.len())).chain([caret]) {
            let range = &self.rows[row];
            let at = self
                .paragraphs
                .partition_point(|p| p.range.start <= range.start)
                .saturating_sub(1);
            let p = &self.paragraphs[at];
            self.active_keys.push((
                p.analysis.clone(),
                range.start - p.range.start..range.end - p.range.start,
            ));
        }
        self.active.retain(|r| {
            self.active_keys
                .iter()
                .any(|(p, range)| Arc::ptr_eq(p, &r.analysis) && *range == r.range)
        });
    }

    fn rewrap(&mut self, view: &View<'_>, edit: &DisplayEdit) {
        let first = self
            .paragraphs
            .partition_point(|p| p.range.end < edit.old.start);
        let last = self
            .paragraphs
            .partition_point(|p| p.range.start <= edit.old.end)
            .saturating_sub(1)
            .max(first);
        let start = self.paragraphs[first].range.start;
        let end = self.paragraphs[last].range.end;
        let new_end = end - edit.old.len() + edit.new_len;
        let shown = view.field.layout_text();
        let changed = paragraphs(view, &shown[start..new_end], self.width, start);
        for p in &mut self.paragraphs[last + 1..] {
            p.range.start = p.range.start - end + new_end;
            p.range.end = p.range.end - end + new_end;
        }
        self.shaped.retain(|row| {
            !self.paragraphs[first..=last]
                .iter()
                .any(|p| Arc::ptr_eq(&p.analysis, &row.analysis))
        });
        self.active.retain(|row| {
            !self.paragraphs[first..=last]
                .iter()
                .any(|p| Arc::ptr_eq(&p.analysis, &row.analysis))
        });
        if self.last_hit.as_ref().is_some_and(|row| {
            self.paragraphs[first..=last]
                .iter()
                .any(|p| Arc::ptr_eq(&p.analysis, &row.analysis))
        }) {
            self.last_hit = None;
        }
        self.shaped_bytes = self.shaped.iter().map(|row| row.bytes).sum();
        self.paragraphs.splice(first..=last, changed);
        self.rows = rows(&self.paragraphs);
        self.token = view.field.display_token();
    }
}

/// The exact wrapping, viewport and scrollbar used by painting and input.
#[derive(Clone, Debug)]
pub struct Layout {
    pub content: Rect,
    pub rows: Arc<[Range<usize>]>,
    pub line_height: i32,
    pub offset: i32,
    pub scrollbar: Scrollbar,
    extent: Extent,
}
impl Layout {
    pub fn new(view: &View<'_>) -> Self {
        let line_height = view.text.line_height(view.size).max(1);
        // Always reserve scrollbar track to avoid reflow when it first appears.
        let track_width = ((view.size * 0.85).round() as i32)
            .clamp(6, 20)
            .min(view.area.width.max(0));
        let content = Rect::new(
            view.area.x,
            view.area.y,
            (view.area.width - track_width - 2).max(1),
            view.area.height.max(1),
        );
        let state = view.field.text_box.as_deref().expect("multi-line field");
        let mut cache = state.cache.borrow_mut();
        let geometry_matches = cache.as_ref().is_some_and(|cached| {
            cached.width == content.width
                && cached.size == view.size.to_bits()
                && cached.line_height == line_height
                && cached.metrics == view.text.layout_key()
        });
        let token = view.field.display_token();
        let matches =
            geometry_matches && cache.as_ref().is_some_and(|cached| cached.token == token);
        let edit = state.display_edit.borrow_mut().take();
        if !matches {
            state.row_hint.set(None);
            if let Some(edit) = edit.filter(|edit| {
                geometry_matches
                    && cache
                        .as_ref()
                        .is_some_and(|cached| cached.token == edit.from)
                    && edit.to == token
            }) {
                cache.as_mut().unwrap().rewrap(view, &edit);
            } else {
                let shown = view.field.layout_text();
                let paragraphs = paragraphs(view, &shown, content.width, 0);
                *cache = Some(Cached {
                    token,
                    width: content.width,
                    size: view.size.to_bits(),
                    line_height,
                    metrics: view.text.layout_key(),
                    rows: rows(&paragraphs),
                    paragraphs,
                    shaped: VecDeque::new(),
                    shaped_bytes: 0,
                    active_keys: Vec::new(),
                    active: Vec::new(),
                    last_hit: None,
                });
            }
        }
        let rows = cache.as_ref().unwrap().rows.clone();
        let height = (rows.len() as i32).saturating_mul(line_height);
        let extent = Extent::pixels(height, content.height);
        let mut scroll = state.scroll.get();
        scroll.clamp(extent);
        // Follow edits and reflow, while allowing a wheel/track scroll to stay
        // away from the caret until the next editing action.
        let follow = (
            view.field.token().1,
            content.width,
            content.height,
            view.size.to_bits(),
        );
        if !matches || state.followed.get() != Some(follow) {
            let row = caret_row(view, &rows);
            let top = (row as i32).saturating_mul(line_height);
            scroll.reveal(top as usize, line_height as usize, extent);
            state.followed.set(Some(follow));
        }
        state.scroll.set(scroll);
        cache.as_mut().unwrap().active_rows(
            (scroll.pixels() / line_height) as usize,
            (content.height / line_height + 2) as usize,
            caret_row(view, &rows),
        );
        let track = Rect::new(
            view.area.right() - track_width,
            view.area.y,
            track_width,
            view.area.height,
        );
        Self {
            content,
            rows,
            line_height,
            offset: scroll.pixels(),
            scrollbar: scroll.bar(track, extent),
            extent,
        }
    }
    /// Geometry in original paragraph bytes; only the pixel origin is row-local.
    fn row_geometry(&self, view: &View<'_>, row: usize) -> RowGeometry {
        let range = &self.rows[row];
        let state = view.field.text_box.as_deref().unwrap();
        let mut borrow = state.cache.borrow_mut();
        let cached = borrow.as_mut().unwrap();
        let at = cached
            .paragraphs
            .partition_point(|p| p.range.start <= range.start)
            .saturating_sub(1);
        let p = &cached.paragraphs[at];
        let base = p.range.start;
        let range = range.start - base..range.end - base;
        let analysis = p.analysis.clone();
        let matches = |r: &ShapedRow| Arc::ptr_eq(&r.analysis, &analysis) && r.range == range;
        let retained = cached
            .active
            .iter()
            .find(|r| matches(r))
            .or_else(|| cached.last_hit.as_ref().filter(|r| matches(r)))
            .cloned();
        let entry = if let Some(entry) = retained {
            Some(entry)
        } else if let Some(i) = cached.shaped.iter().position(matches) {
            let entry = cached.shaped.remove(i).unwrap();
            cached.shaped.push_back(entry.clone());
            Some(entry)
        } else {
            view.text
                .paragraph_line(&analysis, range.clone(), view.size)
                .map(|line| {
                    let bytes = std::mem::size_of::<ShapedRow>()
                        + line.glyphs.capacity()
                            * std::mem::size_of::<seeddesk_ui::text_layout::PositionedGlyph>()
                        + line.clusters.capacity()
                            * std::mem::size_of::<seeddesk_ui::text_layout::Cluster>()
                        + line.carets.capacity()
                            * std::mem::size_of::<seeddesk_ui::text_layout::CaretStop>();
                    let entry = ShapedRow {
                        analysis: analysis.clone(),
                        range: range.clone(),
                        line,
                        bytes,
                    };
                    if bytes <= MAX_SHAPED_BYTES {
                        while cached.shaped.len() >= MAX_SHAPED_ROWS
                            || cached.shaped_bytes + bytes > MAX_SHAPED_BYTES
                        {
                            let old = cached.shaped.pop_front().unwrap();
                            cached.shaped_bytes -= old.bytes;
                        }
                        cached.shaped_bytes += bytes;
                        cached.shaped.push_back(entry.clone());
                    }
                    entry
                })
        };
        let line = entry.as_ref().map(|r| r.line.clone());
        if let Some(entry) = entry {
            if cached
                .active_keys
                .iter()
                .any(|(p, r)| Arc::ptr_eq(p, &analysis) && *r == range)
            {
                if !cached.active.iter().any(matches) {
                    cached.active.push(entry);
                }
            } else {
                cached.last_hit = Some(entry);
            }
        }
        RowGeometry {
            base,
            range,
            analysis,
            line,
        }
    }
    fn row_at_point(&self, y: f64) -> usize {
        (((y as i32)
            .saturating_sub(self.content.y)
            .saturating_add(self.offset))
        .div_euclid(self.line_height))
        .clamp(0, self.rows.len() as i32 - 1) as usize
    }
    pub fn caret_at(&self, view: &View<'_>, x: f64, y: f64) -> Caret {
        let row = self.row_at_point(y);
        let caret = self
            .row_geometry(view, row)
            .hit_test(view, (x as i32).saturating_sub(self.content.x));
        view.field
            .text_box
            .as_deref()
            .unwrap()
            .row_hint
            .set(Some((caret.byte, row)));
        Caret {
            byte: view.field.layout_source_offset(caret.byte),
            ..caret
        }
    }
    pub fn index_at(&self, view: &View<'_>, x: f64, y: f64) -> usize {
        self.caret_at(view, x, y).byte
    }
    pub fn cursor_rectangle(&self, view: &View<'_>) -> seeddesk_ui::composition::CursorRectangle {
        let caret = view.field.layout_caret();
        let row = caret_row(view, &self.rows);
        seeddesk_ui::composition::CursorRectangle {
            x: self.content.x
                + self.row_geometry(view, row).caret_x(
                    view,
                    Caret {
                        byte: caret,
                        affinity: view.field.affinity(),
                    },
                ),
            y: self.content.y + row as i32 * self.line_height - self.offset,
            width: 1,
            height: self.line_height,
        }
    }
}
struct RowGeometry {
    base: usize,
    range: Range<usize>,
    analysis: Arc<TextParagraph>,
    line: Option<Arc<LineLayout>>,
}
impl RowGeometry {
    fn text(&self) -> &str {
        &self.analysis.text()[self.range.clone()]
    }
    fn hit_test(&self, view: &View<'_>, x: i32) -> Caret {
        let caret = self.line.as_ref().map_or_else(
            || {
                let c = view.text.hit_test(self.text(), view.size, x);
                Caret {
                    byte: c.byte + self.range.start,
                    ..c
                }
            },
            |line| line.hit_test(x as f32),
        );
        Caret {
            byte: caret.byte + self.base,
            ..caret
        }
    }
    fn caret_x(&self, view: &View<'_>, caret: Caret) -> i32 {
        self.line.as_ref().map_or_else(
            || {
                view.text.caret_x(
                    self.text(),
                    view.size,
                    Caret {
                        byte: caret
                            .byte
                            .saturating_sub(self.base + self.range.start)
                            .min(self.range.len()),
                        ..caret
                    },
                )
            },
            |line| {
                line.caret_x(Caret {
                    byte: caret.byte.saturating_sub(self.base),
                    ..caret
                })
                .unwrap_or(0.0)
                .round() as i32
            },
        )
    }
    fn selection(&self, view: &View<'_>, range: Range<usize>) -> Vec<SelectionRectangle> {
        self.line.as_ref().map_or_else(
            || {
                view.text.selection_rectangles(
                    self.text(),
                    view.size,
                    range.start - self.base - self.range.start
                        ..range.end - self.base - self.range.start,
                )
            },
            |line| line.selection_rectangles(range.start - self.base..range.end - self.base),
        )
    }
    fn selection_edge(
        &self,
        view: &View<'_>,
        selection: Range<usize>,
        right: bool,
    ) -> Option<Caret> {
        let start = selection.start.max(self.base + self.range.start);
        let end = selection.end.min(self.base + self.range.end);
        if start >= end {
            return None;
        }
        let caret = self.line.as_ref().map_or_else(
            || {
                view.text
                    .selection_edge(
                        self.text(),
                        view.size,
                        start - self.base - self.range.start..end - self.base - self.range.start,
                        right,
                    )
                    .map(|c| Caret {
                        byte: c.byte + self.range.start,
                        ..c
                    })
            },
            |line| line.selection_edge(start - self.base..end - self.base, right),
        )?;
        Some(Caret {
            byte: caret.byte + self.base,
            ..caret
        })
    }
    fn visual_move(&self, view: &View<'_>, caret: Caret, right: bool) -> Caret {
        let next = self.line.as_ref().map_or_else(
            || {
                let c = view.text.visual_move(
                    self.text(),
                    view.size,
                    Caret {
                        byte: caret.byte - self.base - self.range.start,
                        ..caret
                    },
                    right,
                );
                Caret {
                    byte: c.byte + self.range.start,
                    ..c
                }
            },
            |line| {
                line.visual_move(
                    Caret {
                        byte: caret.byte - self.base,
                        ..caret
                    },
                    right,
                )
            },
        );
        Caret {
            byte: next.byte + self.base,
            ..next
        }
    }
}

fn row_at(rows: &[Range<usize>], caret: usize) -> usize {
    // At a soft break the caret belongs to the next line. A hard break's
    // newline has its own byte, so its preceding caret stays on this line.
    rows.partition_point(|row| row.start <= caret)
        .saturating_sub(1)
}

fn caret_row(view: &View<'_>, rows: &[Range<usize>]) -> usize {
    let caret = view.field.layout_caret();
    if let Some((at, row)) = view
        .field
        .text_box
        .as_deref()
        .and_then(|s| s.row_hint.get())
    {
        if at == caret
            && rows
                .get(row)
                .is_some_and(|range| range.contains(&caret) || range.end == caret)
        {
            return row;
        }
    }
    row_at(rows, caret)
}

/// A multi-line movement; ordinary word and character editing stays in Field.
pub(crate) fn navigation(
    view: &View<'_>,
    symbol: u32,
    modifiers: TextFieldModifiers,
) -> Option<Caret> {
    if view.field.preedit().is_some() {
        return None;
    }
    let layout = Layout::new(view);
    let row = caret_row(view, &layout.rows);
    let geometry = layout.row_geometry(view, row);
    let state = view.field.text_box.as_deref()?;
    let caret = Caret {
        byte: view.field.caret(),
        affinity: view.field.affinity(),
    };
    let vertical = matches!(
        symbol,
        0xff52 | 0xff97 | 0xff54 | 0xff99 | 0xff55 | 0xff9a | 0xff56 | 0xff9b
    );
    if !vertical || state.vertical_token.get() != Some(view.field.token()) {
        state.preferred_x.set(None);
    }
    let (next, target) = match symbol {
        0xff50 | 0xff95 if modifiers.control => (Caret::default(), 0),
        0xff57 | 0xff9c if modifiers.control => (
            Caret {
                byte: view.field.text().len(),
                ..Caret::default()
            },
            layout.rows.len() - 1,
        ),
        0xff50 | 0xff95 => (geometry.hit_test(view, i32::MIN), row),
        0xff57 | 0xff9c => (geometry.hit_test(view, i32::MAX), row),
        0xff51 | 0xff96 | 0xff53 | 0xff98
            if !modifiers.control && view.field.has_selection() && !modifiers.shift =>
        {
            let right = matches!(symbol, 0xff53 | 0xff98);
            let (start, end) = view.field.selection();
            let first = row_at(&layout.rows, start);
            let mut last = row_at(&layout.rows, end.saturating_sub(1));
            // A selected hard separator ends at the following row's start;
            // soft-wrap boundaries have no intervening source byte.
            if layout.rows[last].end < end {
                last = row_at(&layout.rows, end);
            }
            let target = if right { last } else { first };
            let geometry = layout.row_geometry(view, target);
            let edge = geometry
                .selection_edge(view, start..end, right)
                .unwrap_or(Caret {
                    byte: if right { end } else { start },
                    ..Caret::default()
                });
            (edge, target)
        }
        0xff51 | 0xff96 | 0xff53 | 0xff98 if !modifiers.control => {
            let right = matches!(symbol, 0xff53 | 0xff98);
            let next = geometry.visual_move(view, caret, right);
            if next == caret
                || (next.byte == caret.byte
                    && geometry.caret_x(view, next) == geometry.caret_x(view, caret))
            {
                let target = if right {
                    (row + 1).min(layout.rows.len() - 1)
                } else {
                    row.saturating_sub(1)
                };
                if target == row {
                    (next, row)
                } else {
                    (
                        layout
                            .row_geometry(view, target)
                            .hit_test(view, if right { i32::MIN } else { i32::MAX }),
                        target,
                    )
                }
            } else {
                (next, row)
            }
        }
        _ if vertical => {
            let x = state
                .preferred_x
                .get()
                .unwrap_or_else(|| geometry.caret_x(view, caret));
            state.preferred_x.set(Some(x));
            let page = (layout.content.height / layout.line_height).max(1) as usize;
            let target = match symbol {
                0xff52 | 0xff97 => row.saturating_sub(1),
                0xff54 | 0xff99 => (row + 1).min(layout.rows.len() - 1),
                0xff55 | 0xff9a => row.saturating_sub(page),
                _ => (row + page).min(layout.rows.len() - 1),
            };
            (layout.row_geometry(view, target).hit_test(view, x), target)
        }
        _ => return None,
    };
    state.row_hint.set(Some((next.byte, target)));
    Some(next)
}

pub(crate) fn moved(view: &View<'_>) {
    if let Some(state) = &view.field.text_box {
        state.vertical_token.set(Some(view.field.token()));
    }
}
pub(crate) fn press_scrollbar(view: &View<'_>, x: f64, y: f64) -> bool {
    let layout = Layout::new(view);
    let state = view.field.text_box.as_deref().unwrap();
    let mut scroll = state.scroll.get();
    let pressed = scroll.press(layout.scrollbar, x, y, layout.extent);
    state.scroll.set(scroll);
    state.held_losses.set(crate::field::mouse_losses());
    pressed
}
pub(crate) fn motion_scrollbar(view: &View<'_>, x: f64, y: f64) -> bool {
    let layout = Layout::new(view);
    let state = view.field.text_box.as_deref().unwrap();
    let mut scroll = state.scroll.get();
    if !scroll.held() {
        return false;
    }
    if state.held_losses.get() != crate::field::mouse_losses() {
        // The mouse holding it went away: the thumb stays where it was.
        state.release();
        return false;
    }
    scroll.drag(layout.scrollbar, x, y, layout.extent);
    state.scroll.set(scroll);
    true
}
pub(crate) fn release(view: &View<'_>) -> bool {
    view.field.text_box.as_deref().is_some_and(|state| {
        let mut scroll = state.scroll.get();
        let released = scroll.release();
        state.scroll.set(scroll);
        released
    })
}

/// Scroll in logical pixels. The caller uses its normalized wheel policy.
pub fn scroll(view: &View<'_>, pixels: f64) -> bool {
    if !pixels.is_finite() {
        return false;
    }
    let layout = Layout::new(view);
    let state = view.field.text_box.as_deref().unwrap();
    let mut scroll = state.scroll.get();
    let changed = scroll.scroll_by(pixels.round() as isize, layout.extent);
    state.scroll.set(scroll);
    changed
}

/// Paint just the content box; the caller draws the shared FieldStyle frame.
pub fn paint(
    canvas: &mut Canvas,
    text: &Text,
    view: &View<'_>,
    focused: bool,
    inks: Inks,
    now: Instant,
) {
    let layout = Layout::new(view);
    let (from, to) = view.field.layout_selection();
    let preedit = view.field.preedit_range();
    let caret_row = caret_row(view, &layout.rows);
    canvas.clipped(view.area, |canvas| {
        canvas.clipped(layout.content, |canvas| {
            let first = (layout.offset / layout.line_height) as usize;
            let count = (layout.content.height / layout.line_height + 2) as usize;
            for (index, range) in layout.rows.iter().enumerate().skip(first).take(count) {
                let geometry = layout.row_geometry(view, index);
                let line = geometry.text();
                let top = layout.content.y + index as i32 * layout.line_height - layout.offset;
                let at = |byte: usize| {
                    layout.content.x
                        + geometry.caret_x(
                            view,
                            Caret {
                                byte,
                                affinity: view.field.affinity(),
                            },
                        )
                };
                if focused && from < to && from <= range.end && to > range.start {
                    let selection = from.max(range.start)..to.min(range.end);
                    for r in geometry.selection(view, selection) {
                        canvas.fill_blended(
                            Rect::new(
                                layout.content.x + r.x.round() as i32,
                                top,
                                r.width.round().max(1.0) as i32,
                                layout.line_height,
                            ),
                            inks.selection.colour,
                            inks.selection.alpha,
                        );
                    }
                    if to > range.end {
                        // The logical end of an RTL row can stand at its left
                        // edge. Extend into blank space after its physical
                        // width, without selecting unrelated visual clusters.
                        let edge = layout.content.x
                            + geometry.line.as_ref().map_or_else(
                                || view.text.measure(line, view.size),
                                |line| line.width.round() as i32,
                            );
                        canvas.fill_blended(
                            Rect::new(
                                edge,
                                top,
                                (layout.content.right() - edge).max(1),
                                layout.line_height,
                            ),
                            inks.selection.colour,
                            inks.selection.alpha,
                        );
                    }
                }
                let row_area = Rect::new(
                    layout.content.x,
                    top,
                    layout.content.width,
                    layout.line_height,
                );
                let baseline = f64::from(text.centred_baseline(row_area, view.size));
                if let Some(shaped) = &geometry.line {
                    text.draw_layout(
                        canvas,
                        (f64::from(layout.content.x), baseline),
                        shaped,
                        view.size,
                        inks.text,
                    );
                } else {
                    text.draw_ink(
                        canvas,
                        f64::from(layout.content.x),
                        baseline,
                        line,
                        view.size,
                        inks.text,
                    );
                }
                if let Some(preedit) = preedit
                    .as_ref()
                    .filter(|p| p.start < range.end && p.end > range.start)
                {
                    for r in geometry.selection(
                        view,
                        preedit.start.max(range.start)..preedit.end.min(range.end),
                    ) {
                        canvas.fill_blended(
                            Rect::new(
                                layout.content.x + r.x.round() as i32,
                                top + layout.line_height - 2,
                                r.width.round().max(2.0) as i32,
                                2,
                            ),
                            inks.caret.colour,
                            inks.caret.alpha,
                        );
                    }
                }
                if focused
                    && index == caret_row
                    && view.field.caret_visible(now)
                    && view.field.preedit().is_none_or(|p| p.cursor_begin >= 0)
                {
                    canvas.fill_blended(
                        Rect::new(
                            at(view.field.layout_caret()).min(layout.content.right() - 1),
                            top,
                            1,
                            layout.line_height,
                        ),
                        inks.caret.colour,
                        inks.caret.alpha,
                    );
                }
            }
        });
        layout
            .scrollbar
            .paint_faded(canvas, Look::standard(), inks.text.alpha);
    });
}

/// Add the shared answer after the app's field answer, using the same geometry.
pub fn inspect(view: &View<'_>, hierarchy: &mut Hierarchy, x: f64, y: f64) {
    if !view.area.holds(x, y) {
        return;
    }
    let layout = Layout::new(view);
    let scrollbar = layout.scrollbar.is_shown() && layout.scrollbar.track.holds(x, y);
    hierarchy.push_rect(
        if scrollbar {
            "Scroll text"
        } else {
            "Multi-line text"
        },
        if scrollbar { "scrollbar" } else { "text-field" },
        true,
        if scrollbar {
            layout.scrollbar.track
        } else {
            view.area
        },
        &[DEFINITION, DRAW, HIT_TEST, ACTION],
    );
}

#[cfg(test)]
mod take_text_tests;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod retained_layout_tests {
    use super::*;
    use crate::field::Field;
    use crate::test_harness::MONO_7;
    #[test]
    fn repeated_layouts_share_rows_and_reflow_only_when_inputs_change() {
        let mut field = Field::default().with_multiline();
        field.set("alpha beta gamma delta\nsecond paragraph".repeat(200));
        let metrics = MONO_7;
        let area = Rect::new(0, 0, 180, 80);
        let lay = |field: &Field, area, size| {
            Layout::new(&View {
                field,
                area,
                text: &metrics,
                size,
            })
        };
        let first = lay(&field, area, 12.0);
        for _ in 0..10 {
            let next = lay(&field, area, 12.0);
            assert!(Arc::ptr_eq(&first.rows, &next.rows));
        }
        field.place_caret(5, false);
        assert!(Arc::ptr_eq(&first.rows, &lay(&field, area, 12.0).rows));
        field.select_all();
        assert!(Arc::ptr_eq(&first.rows, &lay(&field, area, 12.0).rows));
        let changed = lay(&field, Rect::new(0, 0, 120, 80), 12.0);
        assert!(!Arc::ptr_eq(&first.rows, &changed.rows));
        let bigger = lay(&field, area, 15.0);
        assert!(!Arc::ptr_eq(&changed.rows, &bigger.rows));
        field.set("new content");
        let edited = lay(&field, area, 15.0);
        assert!(!Arc::ptr_eq(&bigger.rows, &edited.rows));
    }

    #[test]
    fn text_edits_and_history_reflow_rows_while_selection_keeps_them() {
        let mut field = Field::default().with_multiline();
        field.set("old first\nold second");
        let metrics = MONO_7;
        let rows = |field: &Field| {
            Layout::new(&View {
                field,
                area: Rect::new(0, 0, 180, 80),
                text: &metrics,
                size: 12.0,
            })
            .rows
        };
        let old = rows(&field);
        field.select_all();
        assert!(Arc::ptr_eq(&old, &rows(&field)));
        assert!(field.insert("new\ntext"));
        let inserted = rows(&field);
        assert!(!Arc::ptr_eq(&old, &inserted));
        assert_eq!(inserted.as_ref(), &[0..3, 4..8]);
        assert!(field.undo());
        let undone = rows(&field);
        assert!(!Arc::ptr_eq(&inserted, &undone));
        assert_eq!(undone.as_ref(), old.as_ref());
        assert!(field.redo());
        let redone = rows(&field);
        assert!(!Arc::ptr_eq(&undone, &redone));
        assert_eq!(redone.as_ref(), inserted.as_ref());
        assert!(field.edit(seeddesk_ui::TextFieldEdit::Delete {
            direction: seeddesk_ui::TextDirection::Backward,
            word: false,
        }));
        let deleted = rows(&field);
        assert!(!Arc::ptr_eq(&redone, &deleted));
        assert_eq!(deleted.as_ref(), &[0..3, 4..7]);
        assert!(field.edit(seeddesk_ui::TextFieldEdit::Clear));
        let cleared = rows(&field);
        assert!(!Arc::ptr_eq(&deleted, &cleared));
        assert_eq!(cleared.len(), 1);
        assert_eq!(cleared[0], 0..0);
    }
}
