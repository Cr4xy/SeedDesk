//! Shared ordinary text-field interaction; the window forwards keyboard, pointer, focus, and clock
//! events here before its own keys.
//! Clipboard replies are applied only to the exact field state that requested them.

use crate::{
    field::{Field, Outcome},
    geom::Rect,
    text::Ink,
};
pub use seeddesk_app_ui::clipboard::{Clipboard, PasteFailure};
use seeddesk_ui::composition::{Context, CursorRectangle, Transaction};
use seeddesk_ui::text_layout::{
    visibility::HorizontalIndex, Caret, Direction, LineLayout, Paragraph, SelectionRectangle,
};
use seeddesk_ui::{TextFieldKey, TextFieldModifiers};
use std::{
    collections::VecDeque,
    ops::Range,
    sync::Arc,
    time::{Duration, Instant},
};

mod background;
#[cfg(any(test, feature = "test-support"))]
pub use background::{
    fail_next as fail_layout_for_test, hold as hold_layouts_for_test, step as step_layout_for_test,
};
pub use background::{wake_with, WakeGuard};

/// The moment a drawn text field's caret blinks at: the toolkit's clock,
/// which an app the footage recorder started reads from the recorder.
#[must_use]
pub fn caret_clock() -> std::time::Instant {
    seeddesk_ui::clock::behaviour()
}

/// Deterministic layout preparation for app tests, on the test's own thread.
#[cfg(any(test, feature = "test-support"))]
pub mod test {
    /// Hold background requests until `step` is called. Drop restores normal
    /// immediate preparation for this thread and releases pending fixtures.
    pub struct Layouts;
    impl Layouts {
        pub fn hold() -> Self {
            super::background::hold(true);
            Self
        }
        pub fn step(&self) -> bool {
            super::background::step()
        }
    }
    impl Drop for Layouts {
        fn drop(&mut self) {
            while super::background::step() {}
            super::background::hold(false);
        }
    }
}

#[cfg(test)]
mod background_tests;

// Glyphs inline painting handed to the rasterizer, lines placed anew and
// bytes of provisional excerpts shaped, on this thread.
#[cfg(test)]
thread_local! {
    static PAINTED_GLYPHS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static PLACEMENTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static EXCERPT_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub trait Metrics {
    /// Shape one active field line without retaining its source in a historical cache.
    fn line_layout(&self, _text: &str, _size: f32) -> Option<Arc<LineLayout>> {
        None
    }
    fn layout_paragraph(&self, source: Arc<str>) -> Arc<Paragraph> {
        Arc::new(Paragraph::new(source, Direction::Auto))
    }
    /// What [`Self::line_layout`] shapes with, detached so a worker can shape
    /// a long line while the window goes on. None makes nonwaiting long-line
    /// preparation fail; legacy infallible geometry queries still shape here.
    fn line_shaper(&self, _size: f32) -> Option<crate::text::LineShaper> {
        None
    }
    /// Native adapters supply the exact geometry they paint. Simple metric
    /// adapters can keep their scalar fallback without implementing shaping.
    fn paragraph_line(
        &self,
        _paragraph: &Paragraph,
        _range: Range<usize>,
        _size: f32,
    ) -> Option<Arc<LineLayout>> {
        None
    }
    fn wrap_paragraph(&self, paragraph: &Paragraph, size: f32, width: i32) -> Vec<Range<usize>> {
        paragraph.wrap_ranges(width as f32, |range| {
            self.paragraph_line(paragraph, range.clone(), size)
                .map_or_else(
                    || self.measure(&paragraph.text()[range], size) as f32,
                    |l| l.width,
                )
        })
    }
    /// Shared grapheme-safe wrapping with logarithmic prefix probes. Width and
    /// size use the same logical coordinates as the field's painter.
    fn wrap_ranges(&self, text: &str, size: f32, width: i32) -> Vec<Range<usize>> {
        seeddesk_ui::text_layout::wrap_ranges(text, width as f32, |part| {
            self.measure(part, size) as f32
        })
    }

    fn hit_test(&self, text: &str, size: f32, offset: i32) -> Caret {
        Caret {
            byte: self.index_at_offset(text, size, offset),
            ..Caret::default()
        }
    }

    fn caret_x(&self, text: &str, size: f32, caret: Caret) -> i32 {
        self.caret_offset(text, size, caret.byte)
    }
    fn visual_move(&self, text: &str, _size: f32, caret: Caret, right: bool) -> Caret {
        Caret {
            byte: if right {
                seeddesk_ui::text_layout::next_grapheme_boundary(text, caret.byte)
            } else {
                seeddesk_ui::text_layout::previous_grapheme_boundary(text, caret.byte)
            },
            ..caret
        }
    }

    fn selection_edge(
        &self,
        text: &str,
        _size: f32,
        range: Range<usize>,
        right: bool,
    ) -> Option<Caret> {
        (range.start < range.end && range.end <= text.len()).then_some(Caret {
            byte: if right { range.end } else { range.start },
            ..Caret::default()
        })
    }

    fn selection_rectangles(
        &self,
        text: &str,
        size: f32,
        range: Range<usize>,
    ) -> Vec<SelectionRectangle> {
        let left = self.caret_offset(text, size, range.start);
        let right = self.caret_offset(text, size, range.end);
        if range.is_empty() {
            Vec::new()
        } else {
            vec![SelectionRectangle {
                x: left.min(right) as f32,
                y: 0.0,
                width: (right - left).abs().max(1) as f32,
                height: self.line_height(size) as f32,
            }]
        }
    }
    fn measure(&self, text: &str, size: f32) -> i32;
    /// Identifies changes to font metrics at the same size.
    fn layout_key(&self) -> u64 {
        0
    }
    fn line_height(&self, size: f32) -> i32 {
        (size * 1.3).round().max(1.0) as i32
    }
    fn caret_offset(&self, text: &str, size: f32, byte: usize) -> i32 {
        let mut byte = byte.min(text.len());
        while !text.is_char_boundary(byte) {
            byte -= 1;
        }
        self.measure(&text[..byte], size)
    }
    fn index_at_offset(&self, text: &str, size: f32, offset: i32) -> usize {
        let boundaries = seeddesk_ui::text_layout::grapheme_boundaries(text);
        let index = boundaries[..boundaries.len() - 1].partition_point(|at| {
            let end = seeddesk_ui::text_layout::next_grapheme_boundary(text, *at);
            let left = self.caret_offset(text, size, *at);
            let right = self.caret_offset(text, size, end);
            offset >= left + (right - left) / 2
        });
        boundaries[index]
    }
}

#[macro_export]
macro_rules! text_field_metrics {
    ($text:ty) => {
        impl $crate::field_input::Metrics for $text {
            fn measure(&self, text: &str, size: f32) -> i32 {
                self.measure(text, size)
            }
            fn caret_offset(&self, text: &str, size: f32, byte: usize) -> i32 {
                self.caret_offset(text, size, byte)
            }
            fn index_at_offset(&self, text: &str, size: f32, offset: i32) -> usize {
                self.index_at_offset(text, size, offset)
            }
        }
    };
}
impl Metrics for crate::text::Text {
    fn line_layout(&self, text: &str, size: f32) -> Option<Arc<LineLayout>> {
        Some(self.layout_uncached_line(text, size))
    }
    fn line_shaper(&self, size: f32) -> Option<crate::text::LineShaper> {
        self.line_shaper(size)
    }
    fn layout_paragraph(&self, source: Arc<str>) -> Arc<Paragraph> {
        self.layout_paragraph(source, Direction::Auto)
    }
    fn paragraph_line(
        &self,
        paragraph: &Paragraph,
        range: Range<usize>,
        size: f32,
    ) -> Option<Arc<LineLayout>> {
        self.layout_paragraph_line(paragraph, range, size, None)
    }
    fn wrap_ranges(&self, text: &str, size: f32, width: i32) -> Vec<Range<usize>> {
        seeddesk_ui::text_layout::wrap_ranges(text, width as f32, |part| {
            self.layout_line(part, size).width
        })
    }

    fn hit_test(&self, text: &str, size: f32, offset: i32) -> Caret {
        self.layout_line(text, size).hit_test(offset as f32)
    }

    fn caret_x(&self, text: &str, size: f32, caret: Caret) -> i32 {
        self.layout_line(text, size)
            .caret_x(caret)
            .unwrap_or(0.0)
            .round() as i32
    }
    fn visual_move(&self, text: &str, size: f32, caret: Caret, right: bool) -> Caret {
        self.layout_line(text, size).visual_move(caret, right)
    }
    fn selection_edge(
        &self,
        text: &str,
        size: f32,
        range: Range<usize>,
        right: bool,
    ) -> Option<Caret> {
        self.layout_line(text, size).selection_edge(range, right)
    }
    fn selection_rectangles(
        &self,
        text: &str,
        size: f32,
        range: Range<usize>,
    ) -> Vec<SelectionRectangle> {
        self.layout_line(text, size).selection_rectangles(range)
    }

    /// The face the text's lines are set in, which a theme's face or the
    /// person's font choice changes alike.
    fn layout_key(&self) -> u64 {
        crate::text::Text::layout_key(self)
    }
    fn measure(&self, text: &str, size: f32) -> i32 {
        self.measure(text, size)
    }
    fn line_height(&self, size: f32) -> i32 {
        self.line_height(size)
    }
    fn caret_offset(&self, text: &str, size: f32, byte: usize) -> i32 {
        self.caret_offset(text, size, byte)
    }
    fn index_at_offset(&self, text: &str, size: f32, offset: i32) -> usize {
        self.index_at_offset(text, size, offset)
    }
}

/// Whether the current field text has exact geometry. Failed preparation
/// stays failed until the display revision changes; repainting never retries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutStatus {
    Ready,
    Pending,
    Failed,
}

/// The content box, after the app has removed its border and padding.
pub struct View<'a> {
    pub field: &'a Field,
    pub text: &'a dyn Metrics,
    pub area: Rect,
    pub size: f32,
}

/// Keep a host's explicit layout size (including buffer scaling). Resolve the
/// standard size again inside the same trusted appearance as the glyphs.
pub(crate) fn field_metrics(
    field: &Field,
    size: f32,
) -> (Option<seeddesk_ui::appearance::TrustedSurface>, f32) {
    use seeddesk_ui::appearance::TrustedSurface;
    if !field.is_sensitive() || TrustedSurface::active() {
        return (None, size);
    }
    let standard = size == crate::theme::text_size();
    let guard = TrustedSurface::enter();
    (
        Some(guard),
        if standard {
            crate::theme::text_size()
        } else {
            size
        },
    )
}

pub(crate) fn protect_field(canvas: &crate::canvas::Canvas<'_>, area: Rect) {
    if !canvas.reach().intersect(canvas.device(area)).is_empty() {
        crate::shown_text::mark_sensitive_input();
    }
}

impl View<'_> {
    fn measured<T>(&self, read: impl FnOnce(&Self) -> T) -> T {
        let (_trusted, size) = field_metrics(self.field, self.size);
        read(&Self { size, ..*self })
    }

    /// Where the caret is painted, for an input method's candidate window.
    pub fn cursor_rectangle(&self) -> CursorRectangle {
        if self.field.is_multiline() {
            return crate::text_box::Layout::new(self).cursor_rectangle(self);
        }
        let placed = self.measured(Placed::of);
        CursorRectangle {
            x: self.area.x - placed.scroll + placed.caret,
            y: self.area.y + 3,
            width: 1,
            height: (self.area.height - 6).max(1),
        }
    }
    pub fn scroll(&self) -> i32 {
        self.measured(|view| view.scroll_line(&RetainedLine::new(view)))
    }
    fn scroll_line(&self, line: &RetainedLine) -> i32 {
        let caret = line.caret_x(self, line.caret(self.field));
        let width = (self.area.width - 8).max(1);
        let in_view = |offset: i32| {
            if caret < offset {
                caret
            } else if caret > offset + width {
                caret - width
            } else {
                offset
            }
        };
        let Some(excerpt) = &line.excerpt else {
            let maximum = (line.width(self) - width).max(0);
            let offset = in_view(self.field.horizontal_scroll.get().clamp(0, maximum));
            self.field.horizontal_scroll.set(offset);
            return offset;
        };
        // A provisional excerpt scrolls in its own coordinates, kept beside
        // it; the field's own scroll waits for the whole line. Only an end of
        // the line itself stops the scroll.
        let low = if excerpt.start == 0 { 0 } else { i32::MIN / 2 };
        let high = if excerpt.end == line.shown.len() {
            (line.width(self) - width).max(low)
        } else {
            i32::MAX / 2
        };
        let mut inline = self.field.inline.borrow_mut();
        let Some(provisional) = inline.as_mut().and_then(|s| s.provisional.as_mut()) else {
            return in_view(0);
        };
        provisional.scroll = in_view(provisional.scroll.clamp(low, high));
        provisional.scroll
    }
    pub fn caret_at(&self, x: f64) -> Caret {
        self.measured(|view| view.caret_on(&RetainedLine::new(view), x))
    }
    /// Non-blocking [`Self::caret_at`]: returns None until the long line has exact geometry (use
    /// [`Self::layout_status`] to distinguish Pending from Failed).
    /// A Pending result wakes the event loop; a Failed revision retries only when its display
    /// changes.
    pub fn try_caret_at(&self, x: f64) -> Option<Caret> {
        self.measured(|view| RetainedLine::exact(view).map(|line| view.caret_on(&line, x)))
    }
    /// Non-blocking exact width (None = Pending or Failed per [`Self::layout_status`]); transformed
    /// content providers retain native width rounding before transforming.
    /// Preparation depends only on text/font state, never `View::area`, so a temporary viewport can
    /// start it before sizing.
    pub fn try_width(&self) -> Option<i32> {
        self.measured(|view| RetainedLine::exact(view).and_then(|line| line.measured_width))
    }
    /// Width for display sizing: current exact width, or the last adopted exact width while its
    /// replacement is pending or failed (None = none yet, use viewport).
    /// A prior width never makes current hit testing or caret movement ready.
    pub fn retained_width(&self) -> Option<i32> {
        self.try_width().or_else(|| {
            self.field
                .inline
                .borrow()
                .as_ref()?
                .adopted
                .as_ref()?
                .line
                .measured_width
        })
    }
    pub fn try_caret_at_point(&self, x: f64, y: f64) -> Option<Caret> {
        if self.field.is_multiline() {
            Some(crate::text_box::Layout::new(self).caret_at(self, x, y))
        } else {
            self.try_caret_at(x)
        }
    }
    pub fn layout_ready(&self) -> bool {
        self.layout_status() == LayoutStatus::Ready
    }
    pub fn layout_status(&self) -> LayoutStatus {
        if self.field.is_multiline() || self.measured(|view| RetainedLine::exact(view).is_some()) {
            return LayoutStatus::Ready;
        }
        if self
            .field
            .inline
            .borrow()
            .as_ref()
            .and_then(|state| state.pending.as_ref())
            .is_some_and(|pending| matches!(pending.preparation, Preparation::Failed))
        {
            LayoutStatus::Failed
        } else {
            LayoutStatus::Pending
        }
    }
    fn caret_on(&self, line: &RetainedLine, x: f64) -> Caret {
        let offset = (x as i32)
            .saturating_sub(self.area.x)
            .saturating_add(self.scroll_line(line));
        let caret = line.geometry.as_ref().map_or_else(
            || self.text.hit_test(&line.shown, self.size, offset),
            |l| l.hit_test(offset as f32),
        );
        Caret {
            byte: self
                .field
                .layout_source_offset(line.mapping.source(caret.byte, line.shown.len())),
            ..caret
        }
    }
    pub fn index_at(&self, x: f64) -> usize {
        self.caret_at(x).byte
    }
    pub fn caret_at_point(&self, x: f64, y: f64) -> Caret {
        if self.field.is_multiline() {
            crate::text_box::Layout::new(self).caret_at(self, x, y)
        } else {
            self.caret_at(x)
        }
    }
    pub fn index_at_point(&self, x: f64, y: f64) -> usize {
        if self.field.is_multiline() {
            crate::text_box::Layout::new(self).index_at(self, x, y)
        } else {
            self.index_at(x)
        }
    }
    /// Where a byte range of the field's own text stands across the painted
    /// line, as its left and right x, scrolled exactly as the caret is.
    pub fn span(&self, start: usize, end: usize) -> (i32, i32) {
        self.measured(|view| view.span_on(&RetainedLine::new(view), start, end))
    }
    pub fn try_span(&self, start: usize, end: usize) -> Option<(i32, i32)> {
        self.measured(|view| RetainedLine::exact(view).map(|line| view.span_on(&line, start, end)))
    }
    fn span_on(&self, line: &RetainedLine, start: usize, end: usize) -> (i32, i32) {
        let x = self.area.x - self.scroll_line(line);
        let at = |byte| {
            x + line.caret_x(
                self,
                Caret {
                    byte: line
                        .mapping
                        .display(self.field.source_layout_offset(byte), &line.shown),
                    ..Caret::default()
                },
            )
        };
        (at(start), at(end))
    }
}

pub trait Host {
    fn text_field(&self) -> Option<View<'_>>;
    fn text_field_mut(&mut self) -> Option<&mut Field>;
    fn focus_text_field_at(&mut self, _x: f64, _y: f64) -> bool {
        false
    }
    /// Called after an edit, including undo, cut and an asynchronous paste.
    fn text_field_changed(&mut self) {}
    fn copy_field_text(&self) -> Option<String> {
        self.text_field()
            .and_then(|view| view.field.copy_selection())
    }
    /// Called before a cut takes the selection. A host that cuts more than
    /// the selection — its whole line when nothing is selected, say — selects
    /// that here, and the cut copies and removes it like any selection.
    fn select_cut(&mut self) {}
    /// Override only for document-specific insertion (for example paired brackets).
    fn insert_field_text(&mut self, text: &str) -> bool {
        self.text_field_mut()
            .is_some_and(|field| field.insert(text))
    }
    /// Text the clipboard handed over for this field. Override where a paste
    /// means less than typing all of it: an address line keeps only the first
    /// line of what was copied, where typing keeps every character typed.
    fn paste_field_text(&mut self, text: &str) -> bool {
        self.insert_field_text(text)
    }
    fn text_field_paste_failed(&mut self, _failure: PasteFailure) {}
    /// The current text could not be prepared. Exact hit testing is unavailable;
    /// typing and closing remain usable. Called once for that failed display.
    fn text_field_layout_failed(&mut self) {
        eprintln!("Text could not be updated. Typing and closing remain available.");
    }
    /// A copy or a cut out of a field that never hands its contents over — a
    /// password — was refused. The field has already done nothing; a window
    /// says why here, because a key that does nothing looks broken.
    fn refused_sensitive_copy(&mut self) {}
    /// Called before offering an ordinary editing key (typing, deleting, moving, clipboard) so a
    /// scrolled-away active field can be brought back into view.
    /// Tab, Enter, Escape, and window shortcuts are never announced here.
    fn prepare_text_key(&mut self) {}
    /// Whether pointer events here must be ignored for now (e.g. a field just moved under the
    /// cursor).
    /// Blocked presses, wheels, or drags are consumed and dropped without moving the caret or
    /// cancelling a pending paste.
    fn pointer_blocked_at(&self, _x: f64, _y: f64) -> bool {
        false
    }
}

impl<H: Host + ?Sized> Host for &mut H {
    fn text_field(&self) -> Option<View<'_>> {
        (**self).text_field()
    }
    fn text_field_mut(&mut self) -> Option<&mut Field> {
        (**self).text_field_mut()
    }
    fn focus_text_field_at(&mut self, x: f64, y: f64) -> bool {
        (**self).focus_text_field_at(x, y)
    }
    fn text_field_changed(&mut self) {
        (**self).text_field_changed();
    }
    fn copy_field_text(&self) -> Option<String> {
        (**self).copy_field_text()
    }
    fn select_cut(&mut self) {
        (**self).select_cut();
    }
    fn insert_field_text(&mut self, text: &str) -> bool {
        (**self).insert_field_text(text)
    }
    fn paste_field_text(&mut self, text: &str) -> bool {
        (**self).paste_field_text(text)
    }
    fn text_field_paste_failed(&mut self, failure: PasteFailure) {
        (**self).text_field_paste_failed(failure);
    }
    fn text_field_layout_failed(&mut self) {
        (**self).text_field_layout_failed();
    }
    fn refused_sensitive_copy(&mut self) {
        (**self).refused_sensitive_copy();
    }
    fn prepare_text_key(&mut self) {
        (**self).prepare_text_key();
    }
    fn pointer_blocked_at(&self, x: f64, y: f64) -> bool {
        (**self).pointer_blocked_at(x, y)
    }
}

pub type Pasted = Result<String, PasteFailure>;

/// Window text-field input and the window's single shared clipboard.
/// Hosts pasting non-field data (documents, pictures, files) use [`Clipboard::paste_for_window`],
/// which [`Input::poll`] drives alongside field pastes.
pub struct Input {
    pub clipboard: Clipboard,
    focused: bool,
    active: Option<u64>,
    next_blink: Option<Instant>,
    context: Option<Context>,
    offset: (i32, i32),
    surface_scale: i32,
    composition: Option<crate::field::CompositionCancellation>,
    transactions: VecDeque<(Context, Transaction)>,
    held: Vec<Held>,
    new_hold: Option<u64>,
    unclaimed: VecDeque<(u64, Unclaimed)>,
    window_routed: bool,
    shell_routed: bool,
    unclaimed_route: bool,
    event_at: Option<Instant>,
    layout_failures: VecDeque<u64>,
}

/// FIFO queue of input held for one field until its long line finishes exact layout: the
/// geometry-dependent event and all later events for that field stay in order.
/// Events for other fields are not held.
struct Held {
    field: u64,
    events: VecDeque<HeldEvent>,
}
impl Held {
    fn pointer(&self) -> bool {
        self.events
            .iter()
            .any(|event| matches!(event, HeldEvent::Press { .. } | HeldEvent::Motion { .. }))
    }
}
enum HeldEvent {
    Key {
        keysym: u32,
        typed: Option<Typed>,
        modifiers: TextFieldModifiers,
    },
    Press {
        x: f64,
        y: f64,
        shift: bool,
        now: Instant,
    },
    Motion {
        x: f64,
        y: f64,
    },
    Release,
}
/// Held input declined by its field or orphaned when the field ceased to be active.
/// The host drains and routes it via [`Input::take_unclaimed`] like normal unhandled input so
/// nothing typed is lost.
pub enum Unclaimed {
    Key {
        keysym: u32,
        typed: Option<Typed>,
        modifiers: TextFieldModifiers,
    },
    Press {
        x: f64,
        y: f64,
        shift: bool,
        now: Instant,
    },
    Release,
}
/// Typed text waiting its turn, wiped when dropped: it may be a password's.
pub struct Typed(String);
impl Typed {
    pub fn text(&self) -> &str {
        &self.0
    }
}
impl Drop for Typed {
    fn drop(&mut self) {
        seeddesk_private_text::wipe_text(&mut self.0);
    }
}
/// Keys that move the caret visually, which only exact geometry can do.
fn visual_key(keysym: u32, modifiers: TextFieldModifiers) -> bool {
    matches!(keysym, 0xff51 | 0xff96 | 0xff53 | 0xff98)
        && !modifiers.control
        && !modifiers.logo
        && !modifiers.alt
}

impl Input {
    pub fn new(clipboard: Clipboard) -> Self {
        Self {
            clipboard,
            focused: false,
            active: None,
            next_blink: None,
            context: None,
            offset: (0, 0),
            surface_scale: 1,
            composition: None,
            transactions: VecDeque::new(),
            held: Vec::new(),
            new_hold: None,
            unclaimed: VecDeque::new(),
            window_routed: false,
            shell_routed: false,
            unclaimed_route: false,
            event_at: None,
            layout_failures: VecDeque::new(),
        }
    }

    /// A host drawn inside another surface supplies its content origin.
    pub fn set_surface_offset(&mut self, x: i32, y: i32) {
        self.offset = (x, y);
    }
    /// Buffer-pixel hosts keep their painters/pointer route in buffer pixels;
    /// only their protocol cursor rectangle is divided into surface pixels.
    pub fn set_surface_scale(&mut self, scale: i32) {
        self.surface_scale = scale.max(1);
    }
    pub fn composition_context(&self) -> Option<&Context> {
        self.context.as_ref()
    }
    pub fn has_pending_composition(&self) -> bool {
        !self.transactions.is_empty()
    }
    pub fn reset_composition(&mut self) {
        if let Some(cancel) = self.composition.take() {
            cancel.cancel();
        }
        self.context = None;
        self.transactions.clear();
    }
    pub fn receive_composition(&mut self, transaction: Transaction) -> bool {
        let Some(context) = self
            .context
            .as_ref()
            .filter(|c| c.target == transaction.target)
        else {
            return false;
        };
        if self.transactions.len() >= 64 {
            self.reset_composition();
            return false;
        }
        self.transactions.push_back((context.clone(), transaction));
        true
    }
    fn register<H: Host>(&mut self, host: &H) {
        let context = host.text_field().filter(|_| self.focused).and_then(|view| {
            let mut rectangle = view.cursor_rectangle();
            rectangle.x = rectangle
                .x
                .div_euclid(self.surface_scale)
                .saturating_add(self.offset.0);
            rectangle.y = rectangle
                .y
                .div_euclid(self.surface_scale)
                .saturating_add(self.offset.1);
            rectangle.width =
                rectangle.width.saturating_add(self.surface_scale - 1) / self.surface_scale;
            rectangle.height =
                rectangle.height.saturating_add(self.surface_scale - 1) / self.surface_scale;
            view.field.composition_context(rectangle)
        });
        if self.context.as_ref().map(|c| c.target) != context.as_ref().map(|c| c.target) {
            if let Some(cancel) = self.composition.take() {
                cancel.cancel();
            }
        }
        self.context = context;
    }
    fn apply_composition<H: Host>(&mut self, host: &mut H) -> bool {
        let mut visible = false;
        while let Some((context, transaction)) = self.transactions.pop_front() {
            let Some(field) = host.text_field_mut() else {
                continue;
            };
            let before = field.content_token();
            let Ok(changed) = field.apply_composition(&context, &transaction) else {
                continue;
            };
            let committed = field.content_token() != before;
            self.composition = field.composition_cancellation();
            // Store the new target before registration so its own new preedit
            // survives a commit that advanced the committed-text revision.
            if let Some(current) = &mut self.context {
                current.target = field
                    .composition_context(CursorRectangle::default())
                    .unwrap()
                    .target;
            }
            visible |= changed;
            if committed {
                host.text_field_changed();
            }
        }
        visible
    }

    pub fn focus<H: Host>(&mut self, host: &mut H, focused: bool) {
        self.apply_composition(host);
        self.reset_composition();
        self.focused = focused;
        self.clipboard.cancel_paste();
        if let Some(field) = host.text_field_mut() {
            field.set_window_focused(focused);
            if !focused {
                field.pointer_release();
            }
            field.touch();
        }
        self.next_blink = None;
    }
    pub fn wait_with(&self, other: impl Into<Option<Duration>>) -> Option<Duration> {
        match (self.wait(), other.into()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
    pub fn wait(&self) -> Option<Duration> {
        self.wait_at(seeddesk_ui::clock::behaviour())
    }
    /// [`Self::wait`] from `now` on the caller's own clock: the window's,
    /// which a test window moves only when its test says.
    pub fn wait_at(&self, now: Instant) -> Option<Duration> {
        if self.clipboard.busy() {
            return Some(Duration::from_millis(16));
        }
        self.next_blink
            .map(|next| next.saturating_duration_since(now))
    }
    pub fn poll<H: Host>(&mut self, host: &mut H, now: Instant) -> bool {
        // Input held for a line being laid out goes first; a paste or a
        // composition arriving meanwhile waits behind it.
        let mut changed = self.replay_held(host);
        let waiting = Self::active_field(host).is_some_and(|field| self.holds(field));
        if !waiting {
            if let Some((token, text)) = self.clipboard.poll(now) {
                changed |= self.received(host, token, Ok(text));
            }
            if let Some((token, failure)) = self.clipboard.take_failure() {
                changed |= self.received(host, token, Err(failure));
            }
        }

        changed |= self.adopt(host);
        if !waiting {
            changed |= self.apply_composition(host);
        }
        self.register(host);
        changed |= self.report_layout_failure(host);
        let identity = host.text_field().map(|view| view.field.token().0);
        if self.focused && identity.is_some() {
            if self.next_blink.is_none_or(|next| now >= next) {
                self.next_blink = host
                    .text_field()
                    .map(|view| now + view.field.next_blink(now));
                changed = true;
            }
        } else {
            self.next_blink = None;
        }
        changed
    }

    fn layout_failed<H: Host>(host: &H) -> bool {
        host.text_field()
            .is_some_and(|view| view.layout_status() == LayoutStatus::Failed)
    }
    fn report_layout_failure<H: Host>(&mut self, host: &mut H) -> bool {
        let failed = host.text_field().and_then(|view| {
            if view.layout_status() != LayoutStatus::Failed {
                return None;
            }
            let mut cache = view.field.inline.borrow_mut();
            let pending = cache.as_mut()?.pending.as_mut()?;
            if std::mem::replace(&mut pending.failure_reported, true) {
                return None;
            }
            Some(view.field.token().0)
        });
        if let Some(field) = failed {
            if self.shell_routed {
                self.layout_failures.push_back(field);
            }
            host.text_field_layout_failed();
            true
        } else {
            false
        }
    }
    pub fn take_layout_failure(&mut self) -> Option<u64> {
        self.layout_failures.pop_front()
    }

    /// Delivers a paste reply only if the active field's exact token still matches the requester;
    /// replies for left or modified fields are discarded.
    /// Returns whether a field changed or was notified.
    fn received<H: Host>(&mut self, host: &mut H, token: (u64, u64), pasted: Pasted) -> bool {
        struct WipePaste(Pasted);
        impl Drop for WipePaste {
            fn drop(&mut self) {
                if let Ok(text) = &mut self.0 {
                    seeddesk_private_text::wipe_text(text);
                }
            }
        }
        let pasted = WipePaste(pasted);
        if !host
            .text_field()
            .is_some_and(|view| view.field.token() == token)
        {
            return false;
        }
        match &pasted.0 {
            Ok(text) => self.apply_paste(host, token, text),
            Err(failure) => Self::report_failure(host, token, *failure),
        }
    }

    /// Follow the host's active field when it is another one than before: a
    /// paste asked for the old one is not this one's, and the new one takes
    /// the window's focus and blinks from now. Answers whether it changed.
    fn adopt<H: Host>(&mut self, host: &mut H) -> bool {
        let identity = host.text_field().map(|view| view.field.token().0);
        // Check held owners even when identity is unchanged (admission/focus can hold before
        // adoption); window-routed hosts retire fields themselves.
        let mut returned = false;
        if !self.window_routed {
            while let Some(field) = self
                .held
                .iter()
                .find_map(|held| (Some(held.field) != identity).then_some(held.field))
            {
                self.unclaim(field);
                returned = true;
            }
        }
        if self.active == identity {
            return returned;
        }
        self.clipboard.cancel_paste();
        self.active = identity;
        self.next_blink = None;
        if let Some(field) = host.text_field_mut() {
            field.pointer_release();
            field.set_window_focused(self.focused);
            field.touch();
        }
        true
    }

    /// Tell the field that asked for a paste why it brought nothing — that
    /// field only, as it still is: one edited since, or another one, asked
    /// nothing. Answers whether it was told.
    fn report_failure<H: Host>(host: &mut H, token: (u64, u64), failure: PasteFailure) -> bool {
        if host
            .text_field()
            .is_some_and(|view| view.field.token() == token)
        {
            host.text_field_paste_failed(failure);
            true
        } else {
            false
        }
    }

    fn apply_paste<H: Host>(&self, host: &mut H, token: (u64, u64), text: &str) -> bool {
        if self.focused
            && host
                .text_field()
                .is_some_and(|view| view.field.token() == token)
            && host.paste_field_text(text)
        {
            host.text_field_changed();
            true
        } else {
            false
        }
    }

    pub fn key<H: Host>(
        &mut self,
        host: &mut H,
        keysym: u32,
        typed: Option<&str>,
        modifiers: TextFieldModifiers,
    ) -> bool {
        if self.unclaimed_route {
            return false;
        }
        if self.hold_key(host, keysym, typed, modifiers) {
            return true;
        }
        self.key_now(host, keysym, typed, modifiers)
    }
    fn key_now<H: Host>(
        &mut self,
        host: &mut H,
        keysym: u32,
        typed: Option<&str>,
        modifiers: TextFieldModifiers,
    ) -> bool {
        let editing = key(keysym, modifiers).is_some()
            || (!modifiers.control
                && typed.is_some_and(|text| text.chars().any(|c| !c.is_control())));
        if editing && !modifiers.logo && !modifiers.alt {
            host.prepare_text_key();
        }
        // Completed protocol batches precede this local key in dispatch order.
        self.apply_composition(host);
        if let Some(field) = host.text_field_mut() {
            field.cancel_composition();
        }
        self.reset_composition();
        let result = self.key_inner(host, keysym, typed, modifiers);
        self.register(host);
        result
    }

    /// Consumes ordinary editing keys; Enter/Tab/Escape remain the host's actions.
    fn key_inner<H: Host>(
        &mut self,
        host: &mut H,
        keysym: u32,
        typed: Option<&str>,
        modifiers: TextFieldModifiers,
    ) -> bool {
        if matches!(keysym, 0xff09 | 0xfe20 | 0xff1b) {
            self.clipboard.cancel_paste();
            self.release(host);
        }
        if host.text_field().is_none() || modifiers.logo || modifiers.alt {
            return false;
        }
        // Adopt active field now rather than at next poll, which would cancel any paste this key
        // requests.
        self.adopt(host);
        if matches!(keysym, 0xff0d | 0xff8d)
            && !modifiers.control
            && host
                .text_field()
                .is_some_and(|v| v.field.accepts_line_breaks())
        {
            self.clipboard.cancel_paste();
            if host.insert_field_text("\n") {
                host.text_field_changed()
            }
            self.next_blink = None;
            return true;
        }
        if let Some(target) = host
            .text_field()
            .filter(|v| v.field.is_multiline())
            .and_then(|view| crate::text_box::navigation(&view, keysym, modifiers))
        {
            self.clipboard.cancel_paste();
            host.text_field_mut()
                .unwrap()
                .place_visual_caret(target, modifiers.shift);
            crate::text_box::moved(&host.text_field().unwrap());
            self.next_blink = None;
            return true;
        }
        if matches!(keysym, 0xff51 | 0xff96 | 0xff53 | 0xff98) && !modifiers.control {
            let view = host.text_field().unwrap();
            let (_trusted, size) = field_metrics(view.field, view.size);
            let view = View { size, ..view };
            let Some(line) = RetainedLine::exact(&view) else {
                if view.layout_status() == LayoutStatus::Failed {
                    self.report_layout_failure(host);
                    return true;
                }
                // Cancelling preedit or revealing the active field may have
                // changed its display since the admission check. Keep this
                // same key first; never complete the new line on this thread.
                let field = view.field.token().0;
                self.hold(
                    field,
                    HeldEvent::Key {
                        keysym,
                        typed: typed.map(|text| Typed(text.to_owned())),
                        modifiers,
                    },
                );
                let held = self
                    .held
                    .iter_mut()
                    .find(|held| held.field == field)
                    .unwrap();
                let event = held.events.pop_back().unwrap();
                held.events.push_front(event);
                return true;
            };
            let right = matches!(keysym, 0xff53 | 0xff98);
            let caret = if view.field.has_selection() && !modifiers.shift {
                let range = line.selection(view.field);
                line.geometry.as_ref().map_or_else(
                    || {
                        view.text
                            .selection_edge(&line.shown, view.size, range.clone(), right)
                    },
                    |l| l.selection_edge(range.clone(), right),
                )
            } else {
                let caret = line.caret(view.field);
                Some(line.geometry.as_ref().map_or_else(
                    || view.text.visual_move(&line.shown, view.size, caret, right),
                    |l| l.visual_move(caret, right),
                ))
            };
            if let Some(caret) = caret {
                let caret = Caret {
                    byte: view
                        .field
                        .layout_source_offset(line.mapping.source(caret.byte, line.shown.len())),
                    ..caret
                };
                self.clipboard.cancel_paste();
                host.text_field_mut()
                    .unwrap()
                    .place_visual_caret(caret, modifiers.shift);
                self.next_blink = None;
                return true;
            }
        }
        let command = key(keysym, modifiers);
        if let Some(command) = command {
            self.clipboard.cancel_paste();
            let before = host.text_field().unwrap().field.text().to_owned();
            let sensitive = host.text_field().unwrap().field.is_sensitive();
            let outcome = host.text_field_mut().unwrap().key(command, modifiers);
            if sensitive && matches!(command, TextFieldKey::Copy | TextFieldKey::Cut) {
                host.refused_sensitive_copy();
            }
            if outcome == Outcome::Ignored {
                // The field has no meaning for it — an undo with nothing of
                // its own to take back — so the window may make something of
                // it, as `Field::key` says.
                return false;
            }
            match outcome {
                Outcome::Command(seeddesk_ui::TextFieldCommand::Copy) => {
                    if let Some(text) = host.copy_field_text() {
                        self.clipboard.copy(text);
                    }
                }
                Outcome::Command(seeddesk_ui::TextFieldCommand::Cut) => {
                    host.select_cut();
                    if let Some(text) = host
                        .text_field()
                        .and_then(|view| view.field.copy_selection())
                    {
                        if self.clipboard.copy(text) {
                            host.text_field_mut().unwrap().take_selection();
                        }
                    }
                }
                Outcome::Command(seeddesk_ui::TextFieldCommand::Paste) => {
                    self.clipboard
                        .paste(host.text_field().unwrap().field.token());
                }
                _ => {}
            }
            if host
                .text_field()
                .is_some_and(|view| view.field.text() != before)
            {
                host.text_field_changed();
            }
            self.next_blink = None;
            return true;
        }
        if !modifiers.control && typed.is_some_and(|text| text.chars().any(|c| !c.is_control())) {
            self.clipboard.cancel_paste();
            if host.insert_field_text(typed.unwrap()) {
                host.text_field_changed();
            }
            self.next_blink = None;
            return true;
        }
        false
    }

    pub fn press<H: Host>(&mut self, host: &mut H, x: f64, y: f64, shift: bool) -> bool {
        self.press_at(
            host,
            x,
            y,
            shift,
            self.event_at.unwrap_or_else(Instant::now),
        )
    }

    /// [`Self::press`] using a caller-supplied timestamp so double/triple-click detection never
    /// depends on machine load.
    /// Windows pass their frame clock; tests pass a deterministic clock.
    pub fn press_at<H: Host>(
        &mut self,
        host: &mut H,
        x: f64,
        y: f64,
        shift: bool,
        now: Instant,
    ) -> bool {
        if self.unclaimed_route {
            return false;
        }
        let press = HeldEvent::Press { x, y, shift, now };
        if let Some(field) = Self::active_field(host).filter(|field| self.holds(*field)) {
            self.hold(field, press);
            return true;
        }
        match self.press_now(host, x, y, shift, now) {
            Some(handled) => handled,
            None => {
                if let Some(field) = Self::active_field(host) {
                    self.hold(field, press);
                }
                true
            }
        }
    }
    /// The press itself; None when it landed on a line still being laid out
    /// and must wait for it.
    fn press_now<H: Host>(
        &mut self,
        host: &mut H,
        x: f64,
        y: f64,
        shift: bool,
        now: Instant,
    ) -> Option<bool> {
        // A press the host holds back is taken before it can cancel the
        // paste or the composition of a field that only moved.
        if host.pointer_blocked_at(x, y) {
            return Some(true);
        }
        self.apply_composition(host);
        self.reset_composition();
        if let Some(field) = host.text_field_mut() {
            field.cancel_composition();
        }
        self.clipboard.cancel_paste();
        match Pointer::press_with(host, x, y, shift, self.focused, now, false) {
            Some(false) => return Some(false),
            None => {
                if Self::layout_failed(host) {
                    self.report_layout_failure(host);
                    return Some(true);
                }
                return None;
            }
            Some(true) => {}
        }
        self.active = host.text_field().map(|view| view.field.token().0);
        self.next_blink = None;
        self.register(host);
        Some(true)
    }
    /// Compatibility for a host with single-line fields. A multiline host
    /// forwards both coordinates through `motion_at`.
    pub fn motion<H: Host>(&mut self, host: &mut H, x: f64) -> bool {
        let y = host.text_field().map_or(0.0, |view| f64::from(view.area.y));
        self.motion_at(host, x, y)
    }
    pub fn motion_at<H: Host>(&mut self, host: &mut H, x: f64, y: f64) -> bool {
        if self.unclaimed_route {
            return false;
        }
        let field = Self::active_field(host);
        if let Some(field) = field.filter(|field| self.held_pointer(*field)) {
            self.hold(field, HeldEvent::Motion { x, y });
            return true;
        }
        match Pointer::motion_with(host, x, y, false) {
            Some(handled) => handled,
            None => {
                if Self::layout_failed(host) {
                    self.report_layout_failure(host);
                    Pointer::release(host);
                    return true;
                }
                if let Some(field) = field {
                    self.hold(field, HeldEvent::Motion { x, y });
                }
                true
            }
        }
    }
    /// A normalized wheel over the active text box, before the window scrolls.
    pub fn scroll<H: Host>(&mut self, host: &mut H, x: f64, y: f64, pixels: f64) -> bool {
        if self.unclaimed_route {
            return false;
        }
        if host.pointer_blocked_at(x, y) {
            return true;
        }
        let Some(view) = host
            .text_field()
            .filter(|v| v.field.is_multiline() && v.area.holds(x, y))
        else {
            return false;
        };
        crate::text_box::scroll(&view, pixels);
        true
    }
    /// Whether any field's input is queued waiting for long-line layout; [`Self::poll`] replays it
    /// in order once ready and yields declined/orphaned events via [`Self::take_unclaimed`].
    /// Callers that route window-level keys/closes alongside fields must hold those later events
    /// while `holding()` is true to preserve ordering.
    pub fn holding(&self) -> bool {
        !self.held.is_empty()
    }
    pub fn holds(&self, field: u64) -> bool {
        self.held.iter().any(|held| held.field == field)
    }
    pub fn take_unclaimed(&mut self) -> Option<Unclaimed> {
        self.unclaimed.pop_front().map(|(_, event)| event)
    }
    pub fn take_unclaimed_for(&mut self, field: u64) -> Option<Unclaimed> {
        let at = self
            .unclaimed
            .iter()
            .position(|(owner, _)| *owner == field)?;
        self.unclaimed.remove(at).map(|(_, event)| event)
    }
    /// Route a returned event through the host's ordinary handlers without
    /// offering it to a field again. Its original field already declined it;
    /// a newly active field must not reinterpret it.
    pub fn route_unclaimed<R>(&mut self, route: impl FnOnce(&mut Self) -> R) -> R {
        let previous = self.set_unclaimed_route(true);
        let answer = route(self);
        self.set_unclaimed_route(previous);
        answer
    }
    pub fn event_at(&self) -> Option<Instant> {
        self.event_at
    }
    pub fn set_event_at(&mut self, at: Option<Instant>) -> Option<Instant> {
        std::mem::replace(&mut self.event_at, at)
    }
    pub fn set_unclaimed_route(&mut self, routed: bool) -> bool {
        std::mem::replace(&mut self.unclaimed_route, routed)
    }
    pub fn new_hold_pending(&self) -> bool {
        self.new_hold.is_some()
    }
    pub fn take_new_hold(&mut self) -> Option<u64> {
        self.new_hold.take()
    }
    /// Whether a window shell routes this input: it then decides itself when
    /// a field's held input no longer belongs to the active field.
    pub fn set_window_routed(&mut self, routed: bool) {
        self.window_routed = routed;
        self.shell_routed = true;
    }
    pub fn unclaim(&mut self, field: u64) {
        let Some(at) = self.held.iter().position(|held| held.field == field) else {
            return;
        };
        for event in self.held.remove(at).events {
            match event {
                HeldEvent::Key {
                    keysym,
                    typed,
                    modifiers,
                } => self.unclaimed.push_back((
                    field,
                    Unclaimed::Key {
                        keysym,
                        typed,
                        modifiers,
                    },
                )),
                HeldEvent::Press { x, y, shift, now } => {
                    self.unclaimed
                        .push_back((field, Unclaimed::Press { x, y, shift, now }));
                }
                HeldEvent::Release => self.unclaimed.push_back((field, Unclaimed::Release)),
                // Where a drag had got to means nothing without its field.
                HeldEvent::Motion { .. } => {}
            }
        }
    }
    /// Drop what is held for `field`, whose window is gone.
    pub fn forget_held(&mut self, field: u64) {
        self.held.retain(|held| held.field != field);
    }
    pub fn release<H: Host>(&mut self, host: &mut H) -> bool {
        if self.unclaimed_route {
            return false;
        }
        if let Some(field) = Self::active_field(host).filter(|field| self.held_pointer(*field)) {
            self.hold(field, HeldEvent::Release);
            return true;
        }
        Pointer::release(host)
    }

    fn active_field<H: Host>(host: &H) -> Option<u64> {
        host.text_field().map(|view| view.field.token().0)
    }
    fn held_pointer(&self, field: u64) -> bool {
        self.held
            .iter()
            .any(|held| held.field == field && held.pointer())
    }
    /// Whether this key waits its turn: a visual caret move over a line still
    /// being laid out, or any key for a field whose input already waits.
    fn hold_key<H: Host>(
        &mut self,
        host: &mut H,
        keysym: u32,
        typed: Option<&str>,
        modifiers: TextFieldModifiers,
    ) -> bool {
        let Some(field) = Self::active_field(host) else {
            return false;
        };
        if !self.holds(field) {
            if !visual_key(keysym, modifiers) {
                return false;
            }
            match host.text_field().map(|view| view.layout_status()) {
                Some(LayoutStatus::Pending) => {}
                Some(LayoutStatus::Failed) => {
                    self.report_layout_failure(host);
                    return true;
                }
                _ => return false,
            }
        }
        let typed = typed.map(|text| Typed(text.to_owned()));
        self.hold(
            field,
            HeldEvent::Key {
                keysym,
                typed,
                modifiers,
            },
        );
        true
    }
    fn waits<H: Host>(host: &H) -> bool {
        host.text_field()
            .is_some_and(|view| view.layout_status() == LayoutStatus::Pending)
    }
    fn hold(&mut self, field: u64, event: HeldEvent) {
        let at = match self.held.iter().position(|held| held.field == field) {
            Some(at) => at,
            None => {
                self.new_hold = Some(field);
                self.held.push(Held {
                    field,
                    events: VecDeque::new(),
                });
                self.held.len() - 1
            }
        };
        let events = &mut self.held[at].events;
        // A drag only matters where it has got to.
        if matches!(event, HeldEvent::Motion { .. })
            && matches!(events.back(), Some(HeldEvent::Motion { .. }))
        {
            events.pop_back();
        }
        events.push_back(event);
    }
    /// Replays held events for the active field in order until one hits a pending layout, returning
    /// whether anything was applied.
    /// If a press activates another field, subsequent held events follow that newly active field.
    pub fn replay_held<H: Host>(&mut self, host: &mut H) -> bool {
        let mut applied = false;
        while let Some(field) = Self::active_field(host) {
            if self.unclaimed.iter().any(|(owner, _)| *owner == field) {
                break;
            }
            let Some(at) = self.held.iter().position(|held| held.field == field) else {
                break;
            };
            let Some(event) = self.held[at].events.pop_front() else {
                self.held.remove(at);
                break;
            };
            let needs_geometry = match &event {
                HeldEvent::Key {
                    keysym, modifiers, ..
                } => visual_key(*keysym, *modifiers),
                HeldEvent::Press { .. } | HeldEvent::Motion { .. } => true,
                HeldEvent::Release => false,
            };
            let unclaimed = match event {
                HeldEvent::Key {
                    keysym,
                    typed,
                    modifiers,
                } => {
                    if visual_key(keysym, modifiers) && Self::waits(host) {
                        self.held[at].events.push_front(HeldEvent::Key {
                            keysym,
                            typed,
                            modifiers,
                        });
                        break;
                    }
                    if visual_key(keysym, modifiers) && Self::layout_failed(host) {
                        // A failed move is consumed here. It never becomes a
                        // different host command when the fence is released.
                        self.report_layout_failure(host);
                        None
                    } else {
                        let text = typed.as_ref().map(Typed::text);
                        (!self.key_now(host, keysym, text, modifiers)).then_some(Unclaimed::Key {
                            keysym,
                            typed,
                            modifiers,
                        })
                    }
                }
                HeldEvent::Press { x, y, shift, now } => match self
                    .press_now(host, x, y, shift, now)
                {
                    None => {
                        self.held[at]
                            .events
                            .push_front(HeldEvent::Press { x, y, shift, now });
                        break;
                    }
                    Some(handled) => (!handled).then_some(Unclaimed::Press { x, y, shift, now }),
                },
                HeldEvent::Motion { x, y } => {
                    if Pointer::motion_with(host, x, y, false).is_none() {
                        if Self::layout_failed(host) {
                            self.report_layout_failure(host);
                            Pointer::release(host);
                        } else {
                            self.held[at].events.push_front(HeldEvent::Motion { x, y });
                            break;
                        }
                    }
                    None
                }
                HeldEvent::Release => (!Pointer::release(host)).then_some(Unclaimed::Release),
            };
            applied |= !needs_geometry || !Self::layout_failed(host);
            let returned = unclaimed.is_some();
            if let Some(unclaimed) = unclaimed {
                self.unclaimed.push_back((field, unclaimed));
            }
            // What is left follows the field that is active now.
            let now_active = Self::active_field(host);
            if let Some(at) = self.held.iter().position(|held| held.field == field) {
                if self.held[at].events.is_empty() {
                    self.held.remove(at);
                } else if let Some(active) = now_active.filter(|active| *active != field) {
                    if self.holds(active) {
                        let moved = self.held.remove(at).events;
                        let into = self
                            .held
                            .iter()
                            .position(|held| held.field == active)
                            .unwrap();
                        self.held[into].events.extend(moved);
                    } else {
                        self.held[at].field = active;
                    }
                }
            }
            // The host must see its action before any later field event.
            if returned {
                break;
            }
        }
        applied
    }
}

/// Field pointer interaction without clipboard ownership. A deferred input
/// lane uses the same focus, geometry, selection and scrollbar behavior as
/// the live shell, with the original event's modifiers and clock.
pub struct Pointer;
impl Pointer {
    pub fn press_at<H: Host>(
        host: &mut H,
        x: f64,
        y: f64,
        shift: bool,
        window_focused: bool,
        now: Instant,
    ) -> bool {
        Self::press_with(host, x, y, shift, window_focused, now, true).unwrap_or(false)
    }
    /// The press; None, without `wait`, when it landed on a line still being
    /// laid out, before anything but focus changed.
    fn press_with<H: Host>(
        host: &mut H,
        x: f64,
        y: f64,
        shift: bool,
        window_focused: bool,
        now: Instant,
        wait: bool,
    ) -> Option<bool> {
        Self::release(host);
        if host.pointer_blocked_at(x, y) {
            return Some(true);
        }
        let focused = host.focus_text_field_at(x, y)
            || host.text_field().is_some_and(|view| view.area.holds(x, y));
        let Some(view) = host.text_field().filter(|_| focused) else {
            return Some(false);
        };
        let scrollbar = view.field.is_multiline() && crate::text_box::press_scrollbar(&view, x, y);
        let caret = match (scrollbar, wait) {
            (true, _) => None,
            (false, true) => Some(view.caret_at_point(x, y)),
            (false, false) => Some(view.try_caret_at_point(x, y)?),
        };
        host.text_field_mut()
            .unwrap()
            .set_window_focused(window_focused);
        if let Some(caret) = caret {
            let field = host.text_field_mut().unwrap();
            field.pointer_press(caret.byte, shift, now);
            field.set_affinity(caret.affinity);
        }
        Some(true)
    }

    pub fn motion_at<H: Host>(host: &mut H, x: f64, y: f64) -> bool {
        Self::motion_with(host, x, y, true).unwrap_or(false)
    }
    /// The motion; None, without `wait`, when a drag over a line still being
    /// laid out must wait for it.
    fn motion_with<H: Host>(host: &mut H, x: f64, y: f64, wait: bool) -> Option<bool> {
        let Some(view) = host.text_field() else {
            return Some(false);
        };
        if view.field.is_multiline() && crate::text_box::motion_scrollbar(&view, x, y) {
            return Some(true);
        }
        if !view.field.dragging() {
            return Some(false);
        }
        if view.field.is_multiline() {
            let height = f64::from(view.text.line_height(view.size));
            if y < f64::from(view.area.y) {
                crate::text_box::scroll(&view, -height);
            }
            if y >= f64::from(view.area.bottom()) {
                crate::text_box::scroll(&view, height);
            }
        }
        let caret = if wait {
            view.caret_at_point(x, y)
        } else {
            view.try_caret_at_point(x, y)?
        };
        let field = host.text_field_mut().unwrap();
        field.pointer_drag(caret.byte);
        field.set_affinity(caret.affinity);
        Some(true)
    }

    pub fn release<H: Host>(host: &mut H) -> bool {
        let scrollbar = host
            .text_field()
            .is_some_and(|view| crate::text_box::release(&view));
        let Some(field) = host.text_field_mut() else {
            return scrollbar;
        };
        // A gesture the lost mouse ended is cleared too, without counting
        // as a release of anything still held.
        let dragging = field.dragging();
        field.pointer_release();
        dragging || scrollbar
    }
}

/// XKB keysyms, not control-transformed UTF-8, determine shortcuts.
pub fn key(symbol: u32, modifiers: TextFieldModifiers) -> Option<TextFieldKey> {
    use TextFieldKey::*;
    Some(match symbol {
        0xff08 => Backspace,
        0xffff | 0xff9f => Delete,
        0xff51 | 0xff96 => Left,
        0xff53 | 0xff98 => Right,
        0xff50 | 0xff95 => Home,
        0xff57 | 0xff9c => End,
        0x41 | 0x61 if modifiers.control => SelectAll,
        0x43 | 0x63 if modifiers.control => Copy,
        0x58 | 0x78 if modifiers.control => Cut,
        0x56 | 0x76 if modifiers.control => Paste,
        0x5a | 0x7a if modifiers.control => Undo,
        0x59 | 0x79 if modifiers.control => Redo,
        0x55 | 0x75 if modifiers.control => Clear,
        _ => return None,
    })
}

#[macro_export]
macro_rules! delegate_text_input {
    ($state:ty) => {
        impl $crate::field_input::ClipboardHandler for $state {
            fn clipboard(&mut self) -> &mut $crate::field_input::Clipboard {
                &mut self.text_input.clipboard
            }
        }
        $crate::field_input::delegate_clipboard!($state);
    };
}
pub use seeddesk_app_ui::{clipboard::Handler as ClipboardHandler, delegate_clipboard};

/// Paint using exactly the same scrolling and font metrics as pointer input.
#[allow(clippy::too_many_arguments)]
pub fn paint_line(
    canvas: &mut crate::canvas::Canvas<'_>,
    text: &crate::text::Text,
    field: &Field,
    area: Rect,
    size: f32,
    focused: bool,
    ink: u32,
    selection: u32,
    caret: u32,
) {
    paint_line_inked(
        canvas,
        text,
        field,
        area,
        size,
        focused,
        Inks {
            text: Ink::solid(ink),
            selection: Ink::solid(selection),
            caret: Ink::solid(caret),
        },
    );
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Inks {
    pub text: Ink,
    pub selection: Ink,
    pub caret: Ink,
}

/// [`paint_line`] with caller inks (e.g. zero-strength text ink when zoomed out too small to read
/// while keeping selection and caret visible).
/// Scrolling, selection, and caret geometry match pointer input regardless of inks.
pub fn paint_line_inked(
    canvas: &mut crate::canvas::Canvas<'_>,
    text: &crate::text::Text,
    field: &Field,
    area: Rect,
    size: f32,
    focused: bool,
    inks: Inks,
) {
    // A field selects its own text, and its words may be a secret.
    let _unrecorded = crate::shown_text::unrecorded();
    if area.is_empty() {
        return;
    }
    let (trusted, size) = field_metrics(field, size);
    let inks = if field.is_sensitive() {
        protect_field(canvas, area);
        // A host can draw the line without a shared box. Give that line
        // its own contrasting background even on a custom canvas.
        if trusted.is_some() {
            canvas.fill(area, crate::theme::role_field());
        }
        Inks {
            text: Ink::solid(crate::theme::role_text()),
            selection: Ink::solid(crate::theme::field_selection()),
            caret: Ink::solid(crate::theme::role_caret()),
        }
    } else {
        inks
    };
    let view = crate::text_field_view!(field, text, area, size);
    if field.is_multiline() {
        crate::text_box::paint(canvas, text, &view, focused, inks, canvas.now());
        return;
    }
    let drawing = RetainedDrawing::new(&view, focused, canvas.now());
    let parts = crate::looks::widget()
        .selected(crate::looks::colour(inks.selection.colour))
        .mark(crate::looks::colour(inks.caret.colour));
    canvas.clipped(area, |canvas| {
        for selection in &drawing.selections {
            crate::looks::paint(canvas, inks.selection.alpha, |canvas, theme| {
                seeddesk_ui::appearance::skin::field::selection(
                    canvas,
                    theme,
                    crate::looks::area(*selection),
                    &parts,
                );
            });
        }
        if inks.text.alpha > 0.0 {
            let origin = (
                f64::from(drawing.x),
                f64::from(text.centred_baseline(area, size)),
            );
            if let Some(line) = &drawing.line.geometry {
                // A long line's index names the glyphs whose ink reaches into
                // the field; no other glyph is visited, let alone rasterized.
                match drawing
                    .line
                    .index
                    .as_ref()
                    .filter(|index| Arc::ptr_eq(index.line(), line))
                {
                    Some(index) => {
                        let left = (area.x - drawing.x) as f32;
                        let (glyphs, _) = index.visible(left, left + area.width as f32);
                        #[cfg(test)]
                        PAINTED_GLYPHS.set(PAINTED_GLYPHS.get() + glyphs.len());
                        text.draw_layout_glyphs(canvas, origin, line, &glyphs, size, inks.text);
                    }
                    None => {
                        #[cfg(test)]
                        PAINTED_GLYPHS.set(PAINTED_GLYPHS.get() + line.glyphs.len());
                        text.draw_layout(canvas, origin, line, size, inks.text);
                    }
                }
            } else {
                text.draw_ink(
                    canvas,
                    origin.0,
                    origin.1,
                    drawing.line.painted_text(),
                    size,
                    inks.text,
                );
            }
        }
        for underline in &drawing.underlines {
            canvas.fill_blended(*underline, inks.caret.colour, inks.caret.alpha);
        }
        if let Some(caret) = drawing.caret {
            crate::looks::paint(canvas, inks.caret.alpha, |canvas, theme| {
                seeddesk_ui::appearance::skin::field::caret(
                    canvas,
                    theme,
                    crate::looks::area(caret),
                    &parts,
                );
            });
        }
    });
}

/// Underlines byte range `start..end` of the field's own text inside `area` at `size`, scrolled
/// identically to [`paint_line`].
/// Used to highlight offending words in validation errors, clipped to `area`.
pub fn mark_span(
    canvas: &mut crate::canvas::Canvas<'_>,
    text: &crate::text::Text,
    field: &Field,
    area: Rect,
    size: f32,
    (start, end): (usize, usize),
    colour: u32,
) {
    // While the line is still being laid out, an older placement is painted,
    // which this span's offsets do not belong to.
    let Some((from, to)) = crate::text_field_view!(field, text, area, size).try_span(start, end)
    else {
        return;
    };
    canvas.clipped(area, |canvas| {
        canvas.fill(
            Rect::new(from, area.bottom() - 5, (to - from).max(2), 2),
            colour,
        );
    });
}

#[macro_export]
macro_rules! text_field_view {
    ($field:expr, $text:expr, $area:expr, $size:expr) => {{
        let area = $area;
        $crate::field_input::View {
            field: $field,
            text: $text,
            area: $crate::geom::Rect::new(area.x, area.y, area.width, area.height),
            size: $size,
        }
    }};
}

#[macro_export]
macro_rules! paint_text_field {
    ($canvas:expr, $text:expr, $field:expr, $area:expr, $size:expr, $focused:expr, $colors:expr) => {{
        let canvas = $canvas;
        let text = $text;
        let field: &$crate::field::Field = $field;
        let area = $area;
        let size = $size;
        let focused = $focused;
        let [ink, selection, caret] = $colors;
        if !area.is_empty() {
            let view = $crate::text_field_view!(field, text, area, size);
            let drawing = $crate::field_input::Drawing::new(
                &view,
                focused,
                $crate::field_input::caret_clock(),
            );
            canvas.clipped(area, |canvas| {
                for selection_rect in &drawing.selections {
                    let mut mark = area;
                    mark.x = selection_rect.x;
                    mark.y = selection_rect.y;
                    mark.width = selection_rect.width;
                    mark.height = selection_rect.height;
                    canvas.fill(mark, selection);
                }
                text.draw(
                    canvas,
                    drawing.x,
                    text.centred_baseline(area, size),
                    &drawing.shown,
                    size,
                    ink,
                );
                for underline in &drawing.underlines {
                    let mut mark = area;
                    mark.x = underline.x;
                    mark.y = underline.y;
                    mark.width = underline.width;
                    mark.height = underline.height;
                    canvas.fill(mark, caret);
                }
                if let Some(caret_rect) = drawing.caret {
                    let mut mark = area;
                    mark.x = caret_rect.x;
                    mark.y = caret_rect.y;
                    mark.width = caret_rect.width;
                    mark.height = caret_rect.height;
                    canvas.fill(mark, caret);
                }
            });
        }
    }};
}

impl<H: Host> Host for Option<&mut H> {
    fn text_field(&self) -> Option<View<'_>> {
        self.as_deref()?.text_field()
    }
    fn text_field_mut(&mut self) -> Option<&mut Field> {
        self.as_deref_mut()?.text_field_mut()
    }
    fn text_field_changed(&mut self) {
        if let Some(host) = self.as_deref_mut() {
            host.text_field_changed()
        }
    }
    fn insert_field_text(&mut self, text: &str) -> bool {
        self.as_deref_mut()
            .is_some_and(|host| host.insert_field_text(text))
    }
    fn paste_field_text(&mut self, text: &str) -> bool {
        self.as_deref_mut()
            .is_some_and(|host| host.paste_field_text(text))
    }
    fn text_field_paste_failed(&mut self, failure: PasteFailure) {
        if let Some(host) = self.as_deref_mut() {
            host.text_field_paste_failed(failure)
        }
    }
    fn text_field_layout_failed(&mut self) {
        if let Some(host) = self.as_deref_mut() {
            host.text_field_layout_failed();
        }
    }
    fn copy_field_text(&self) -> Option<String> {
        self.as_deref()?.copy_field_text()
    }
    fn select_cut(&mut self) {
        if let Some(host) = self.as_deref_mut() {
            host.select_cut()
        }
    }
    fn focus_text_field_at(&mut self, x: f64, y: f64) -> bool {
        self.as_deref_mut()
            .is_some_and(|host| host.focus_text_field_at(x, y))
    }
    fn refused_sensitive_copy(&mut self) {
        if let Some(host) = self.as_deref_mut() {
            host.refused_sensitive_copy()
        }
    }
    fn prepare_text_key(&mut self) {
        if let Some(host) = self.as_deref_mut() {
            host.prepare_text_key()
        }
    }
    fn pointer_blocked_at(&self, x: f64, y: f64) -> bool {
        self.as_deref()
            .is_some_and(|host| host.pointer_blocked_at(x, y))
    }
}

/// Geometry for apps whose drawing APIs differ from the shared canvas. Painting
/// and hit testing still use one selection, scrolling and caret calculation.
pub struct Drawing {
    pub shown: String,
    pub x: i32,
    pub selection: Option<Rect>,
    pub selections: Vec<Rect>,
    pub underlines: Vec<Rect>,
    pub caret: Option<Rect>,
}
impl Drawing {
    pub fn new(view: &View<'_>, focused: bool, now: Instant) -> Self {
        let drawing = view.measured(|view| RetainedDrawing::new(view, focused, now));
        Self {
            shown: drawing.line.shown.to_string(),
            x: drawing.x,
            selection: drawing.selections.first().copied(),
            selections: drawing.selections,
            underlines: drawing.underlines,
            caret: drawing.caret,
        }
    }
}

/// Only the active inline display and geometry are owned here. Large lines are
/// retained while active, so their cost is proportional to that line rather
/// than a fixed historical cache budget. Field clones and undo omit this state.
#[derive(Debug, Default)]
pub(crate) struct LineState {
    /// The newest line whose geometry is ready, and the state it is exact for.
    adopted: Option<Adopted>,
    /// An unadopted display, either preparing in the background or failed.
    pending: Option<Pending>,
    /// While a state is pending, the stretch of its line around the caret,
    /// shaped here for display only; input never acts on an excerpt.
    provisional: Option<Provisional>,
    /// Where the line was last placed, reused while caret, selection, width
    /// and scroll stay put, and what a provisional excerpt keeps still.
    placed: Option<Placed>,
}
impl LineState {
    pub(crate) fn selection_changed(&mut self, from: (u64, u64), to: (u64, u64)) {
        let adopted = self.adopted.as_mut().map(|a| &mut a.key.token);
        let pending = self.pending.as_mut().map(|p| &mut p.key.token);
        let provisional = self.provisional.as_mut().map(|p| &mut p.key.token);
        for token in [adopted, pending, provisional].into_iter().flatten() {
            if *token == from {
                *token = to;
            }
        }
    }
    fn adopt(&mut self, key: LineKey, line: RetainedLine) -> RetainedLine {
        self.provisional = None;
        self.adopted = Some(Adopted {
            key,
            line: line.clone(),
        });
        line
    }
}
/// Everything a line's display and geometry are exact for: the field's text
/// and preedit, whether it is masked, the face set and screen scale, and size.
#[derive(Clone, Copy, Debug, PartialEq)]
struct LineKey {
    token: (u64, u64),
    secret: bool,
    geometry: (u64, u32),
}
impl LineKey {
    fn of(view: &View<'_>) -> Self {
        Self {
            token: view.field.display_token(),
            secret: view.field.is_secret(),
            geometry: (view.text.layout_key(), view.size.to_bits()),
        }
    }
    fn same_display(&self, other: &Self) -> bool {
        self.token == other.token && self.secret == other.secret
    }
}
#[derive(Debug)]
struct Adopted {
    key: LineKey,
    line: RetainedLine,
}
#[derive(Debug)]
struct Pending {
    key: LineKey,
    shown: Arc<str>,
    mapping: DisplayMapping,
    shaper: Option<crate::text::LineShaper>,
    preparation: Preparation,
    failure_reported: bool,
}
#[derive(Debug)]
enum Preparation {
    Pending(background::Ticket),
    Failed,
}
#[derive(Debug)]
struct Provisional {
    key: LineKey,
    line: RetainedLine,
    /// How far the excerpt is scrolled, in its own coordinates.
    scroll: i32,
}
/// How far either side of the caret a provisional excerpt reaches: far wider
/// than any field, and still quick to shape while the window waits.
const EXCERPT: usize = 1024;
/// How close the caret may come to an excerpt's cut before it is cut anew.
const EXCERPT_MARGIN: usize = 256;
#[derive(Clone, Debug)]
struct RetainedLine {
    shown: Arc<str>,
    mapping: DisplayMapping,
    geometry: Option<Arc<LineLayout>>,
    /// The provider's exact box measurement, which may round native content
    /// width before transforming it. Never supplied by a display excerpt.
    measured_width: Option<i32>,
    /// Which glyphs of a long line's geometry are where, so a repaint visits
    /// only the visible ones.
    index: Option<Arc<HorizontalIndex>>,
    /// The display range a provisional geometry covers; None for the whole
    /// line. Its offsets are the whole line's, its positions its own.
    excerpt: Option<Range<usize>>,
}
#[derive(Clone, Debug)]
enum DisplayMapping {
    Identity,
    Newlines(Arc<[usize]>),
    Bullets(Arc<[usize]>),
}
impl DisplayMapping {
    fn display(&self, raw: usize, shown: &str) -> usize {
        let mut at = match self {
            Self::Identity => raw.min(shown.len()),
            Self::Newlines(lines) => raw
                .saturating_add(2 * lines.partition_point(|n| *n < raw))
                .min(shown.len()),
            Self::Bullets(boundaries) => boundaries
                .partition_point(|b| *b < raw.min(*boundaries.last().unwrap()))
                .saturating_mul(crate::text::BULLET.len_utf8()),
        };
        while !shown.is_char_boundary(at) {
            at += 1;
        }
        at
    }
    fn source(&self, shown: usize, len: usize) -> usize {
        let shown = shown.min(len);
        match self {
            Self::Identity => shown,
            Self::Bullets(boundaries) => boundaries
                .get(shown / crate::text::BULLET.len_utf8())
                .copied()
                .unwrap_or(*boundaries.last().unwrap()),
            Self::Newlines(lines) => {
                let (mut low, mut high) = (0, lines.len());
                while low < high {
                    let middle = low + (high - low) / 2;
                    if lines[middle] + 2 * middle + 3 <= shown {
                        low = middle + 1;
                    } else {
                        high = middle;
                    }
                }
                let count = low;
                if let Some(raw) = lines.get(count) {
                    if shown >= raw + 2 * count {
                        return *raw;
                    }
                }
                shown - 2 * count
            }
        }
    }
}
/// The text a field's line shows: its own, its bullets, or its line breaks
/// as visible marks, with the way back to source offsets.
fn display(field: &Field, secret: bool) -> (Arc<str>, DisplayMapping) {
    let source = field.layout_text();
    #[cfg(any(test, feature = "test-support"))]
    field
        .inline_display_builds
        .set(field.inline_display_builds.get() + 1);
    if secret {
        let boundaries = seeddesk_ui::text_layout::grapheme_boundaries(&source);
        let shown = crate::text::BULLET
            .to_string()
            .repeat(boundaries.len().saturating_sub(1));
        (
            Arc::<str>::from(shown),
            DisplayMapping::Bullets(boundaries.into()),
        )
    } else {
        let newlines: Vec<_> = source.match_indices('\n').map(|(at, _)| at).collect();
        if newlines.is_empty() {
            (Arc::from(source.as_ref()), DisplayMapping::Identity)
        } else {
            (
                Arc::from(field.display()),
                DisplayMapping::Newlines(newlines.into()),
            )
        }
    }
}
impl RetainedLine {
    /// Returns exact geometry immediately, synchronously shaping and dropping any pending
    /// background request for a long line.
    /// Legacy synchronous geometry queries call this; window input uses `exact` and keeps events
    /// pending.
    fn new(view: &View<'_>) -> Self {
        Self::exact(view).unwrap_or_else(|| Self::complete(view))
    }
    fn complete(view: &View<'_>) -> Self {
        let mut cache = view.field.inline.borrow_mut();
        let state: &mut LineState = cache.as_mut().expect("a pending line");
        let pending = state.pending.take().expect("a pending line");
        let line = Self::shaped(view, pending.shown, pending.mapping);
        state.adopt(pending.key, line)
    }
    /// The field's line with exact geometry for exactly its state now, or
    /// None while preparation is pending or failed. A long line is never
    /// shaped whole here; a short one is.
    fn exact(view: &View<'_>) -> Option<Self> {
        let field = view.field;
        let key = LineKey::of(view);
        let mut cache = field.inline.borrow_mut();
        // Do not retain short revealed sensitive source in LineState or Text's cache; long revealed
        // lines are retained only while shown.
        if field.is_sensitive()
            && !key.secret
            && field.layout_text().len() <= background::BACKGROUND_BYTES
        {
            *cache = None;
            let (shown, mapping) = display(field, key.secret);
            return Some(Self::shaped(view, shown, mapping));
        }
        let state: &mut LineState = cache.get_or_insert_with(Box::default);
        if let Some(adopted) = state
            .adopted
            .as_ref()
            .filter(|a| a.key == key && a.line.geometry.is_some())
        {
            // Anything asked for another state is obsolete now.
            state.pending = None;
            state.provisional = None;
            return Some(adopted.line.clone());
        }
        if state.pending.as_ref().is_some_and(|p| p.key == key) {
            let Some(Preparation::Pending(ticket)) =
                state.pending.as_ref().map(|pending| &pending.preparation)
            else {
                return None;
            };
            let answer = ticket.take()?;
            let Ok(prepared) = answer else {
                state.pending.as_mut().unwrap().preparation = Preparation::Failed;
                return None;
            };
            let pending = state.pending.take().unwrap();
            let line = Self {
                shown: pending.shown,
                mapping: pending.mapping,
                geometry: Some(prepared.geometry),
                measured_width: Some(prepared.measured_width),
                index: prepared.index,
                excerpt: None,
            };
            return Some(state.adopt(key, line));
        }
        // A state not laid out yet. Its display is reused when only the face
        // or size changed; whatever was asked before is obsolete.
        let reused = state
            .pending
            .as_ref()
            .filter(|p| p.key.same_display(&key))
            .map(|p| (p.shown.clone(), p.mapping.clone()))
            .or_else(|| {
                state
                    .adopted
                    .as_ref()
                    .filter(|a| a.key.same_display(&key))
                    .map(|a| (a.line.shown.clone(), a.line.mapping.clone()))
            });
        state.pending = None;
        state.provisional = None;
        let (shown, mapping) = reused.unwrap_or_else(|| display(field, key.secret));
        if shown.len() > background::BACKGROUND_BYTES {
            let shaper = view.text.line_shaper(view.size);
            let preparation = match &shaper {
                Some(shaper) => match background::submit(shown.clone(), shaper.clone()) {
                    Some(ticket) => match ticket.take() {
                        Some(Ok(prepared)) => {
                            let line = Self {
                                shown,
                                mapping,
                                geometry: Some(prepared.geometry),
                                measured_width: Some(prepared.measured_width),
                                index: prepared.index,
                                excerpt: None,
                            };
                            return Some(state.adopt(key, line));
                        }
                        Some(Err(_)) => Preparation::Failed,
                        None => Preparation::Pending(ticket),
                    },
                    None => Preparation::Failed,
                },
                None => Preparation::Failed,
            };
            state.pending = Some(Pending {
                key,
                shown,
                mapping,
                shaper,
                preparation,
                failure_reported: false,
            });
            return None;
        }
        let line = Self::shaped(view, shown, mapping);
        Some(state.adopt(key, line))
    }
    fn shaped(view: &View<'_>, shown: Arc<str>, mapping: DisplayMapping) -> Self {
        // Do not call Text::measure on sensitive revealed source; it copies source into Text's
        // historical layout cache.
        let (geometry, measured_width) = match view.text.line_shaper(view.size) {
            Some(shaper) => {
                let (geometry, width) = shaper.shape_with_width(&shown);
                (Some(Arc::new(geometry)), width)
            }
            None => {
                let geometry = view.text.line_layout(&shown, view.size);
                let width = geometry.as_ref().map_or_else(
                    || view.text.measure(&shown, view.size),
                    |line| crate::text::round_up(line.width),
                );
                (geometry, width)
            }
        };
        #[cfg(any(test, feature = "test-support"))]
        if geometry.is_some() {
            view.field
                .inline_shapes
                .set(view.field.inline_shapes.get() + 1);
        }
        Self {
            shown,
            mapping,
            geometry,
            measured_width: Some(measured_width),
            index: None,
            excerpt: None,
        }
    }
    /// Shapes a bounded excerpt around the caret on this thread when no prior layout exists (new
    /// field or replaced text), re-cut only when the caret nears a non-end boundary.
    /// Display-only: input never acts on it because its bidi analysis sees only the excerpt.
    fn provisional(view: &View<'_>) -> Self {
        let mut cache = view.field.inline.borrow_mut();
        let state: &mut LineState = cache.as_mut().expect("a pending line");
        let pending = state.pending.as_ref().expect("a pending line");
        let shown = &pending.shown;
        let caret = pending.mapping.display(view.field.layout_caret(), shown);
        if let Some(provisional) = state.provisional.as_ref().filter(|p| {
            p.key == pending.key
                && p.line.excerpt.as_ref().is_some_and(|range| {
                    (range.start == 0 || caret >= range.start + EXCERPT_MARGIN)
                        && (range.end == shown.len() || caret + EXCERPT_MARGIN <= range.end)
                })
        }) {
            return provisional.line.clone();
        }
        let start =
            seeddesk_ui::text_layout::floor_grapheme_boundary(shown, caret.saturating_sub(EXCERPT));
        let end =
            seeddesk_ui::text_layout::ceil_grapheme_boundary(shown, caret.saturating_add(EXCERPT));
        #[cfg(test)]
        EXCERPT_BYTES.set(EXCERPT_BYTES.get() + (end - start));
        let geometry = match &pending.shaper {
            Some(shaper) => Some(Arc::new(shaper.shape_excerpt(shown, start..end))),
            // A legacy provider may have no detached shaper. It can still
            // draw a bounded excerpt, with absolute display offsets, but
            // this never supplies geometry to an input action.
            None => view
                .text
                .line_layout(&shown[start..end], view.size)
                .map(|mut line| {
                    Arc::make_mut(&mut line).offset_source(start, shown.len());
                    line
                }),
        };
        let line = Self {
            shown: shown.clone(),
            mapping: pending.mapping.clone(),
            geometry,
            measured_width: None,
            index: None,
            excerpt: Some(start..end),
        };
        // The line's start shows where the field's own scroll puts it; cut
        // further in, the caret stands at the right edge, as after typing.
        let scroll = if start == 0 {
            view.field.horizontal_scroll.get()
        } else {
            line.caret_x(view, line.caret(view.field)) - (view.area.width - 8).max(1)
        };
        state.provisional = Some(Provisional {
            key: pending.key,
            line: line.clone(),
            scroll,
        });
        line
    }
    fn same(&self, other: &Self) -> bool {
        fn both<T: ?Sized>(a: Option<&Arc<T>>, b: Option<&Arc<T>>) -> bool {
            match (a, b) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
        }
        Arc::ptr_eq(&self.shown, &other.shown)
            && both(self.geometry.as_ref(), other.geometry.as_ref())
            && both(self.index.as_ref(), other.index.as_ref())
    }
    fn caret(&self, field: &Field) -> Caret {
        Caret {
            byte: self.mapping.display(field.layout_caret(), &self.shown),
            affinity: field.affinity(),
        }
    }
    fn selection(&self, field: &Field) -> Range<usize> {
        let (start, end) = field.layout_selection();
        self.mapping.display(start, &self.shown)..self.mapping.display(end, &self.shown)
    }
    /// Scalar-only providers also stay within the display-only excerpt.
    fn painted_text(&self) -> &str {
        match &self.excerpt {
            Some(range) => &self.shown[range.clone()],
            None => &self.shown,
        }
    }
    fn local_byte(&self, byte: usize) -> usize {
        byte.saturating_sub(self.excerpt.as_ref().map_or(0, |range| range.start))
            .min(self.painted_text().len())
    }
    fn caret_x(&self, view: &View<'_>, caret: Caret) -> i32 {
        self.geometry.as_ref().map_or_else(
            || {
                view.text.caret_x(
                    self.painted_text(),
                    view.size,
                    Caret {
                        byte: self.local_byte(caret.byte),
                        ..caret
                    },
                )
            },
            |l| l.caret_x(caret).unwrap_or(0.0).round() as i32,
        )
    }
    fn width(&self, view: &View<'_>) -> i32 {
        self.geometry.as_ref().map_or_else(
            || view.text.measure(self.painted_text(), view.size),
            |l| l.width.round() as i32,
        )
    }
    fn rectangles(&self, view: &View<'_>, range: Range<usize>) -> Vec<SelectionRectangle> {
        self.geometry.as_ref().map_or_else(
            || {
                view.text.selection_rectangles(
                    self.painted_text(),
                    view.size,
                    self.local_byte(range.start)..self.local_byte(range.end),
                )
            },
            |l| l.selection_rectangles(range.clone()),
        )
    }
}

/// One line's placement in its field, in line coordinates: how far it is
/// scrolled, and where its caret, selection and preedit stand.
#[derive(Clone, Debug)]
struct Placed {
    line: RetainedLine,
    at: PlacedAt,
    scroll: i32,
    caret: i32,
    selections: Vec<(i32, i32)>,
    underlines: Vec<(i32, i32)>,
}
#[derive(Clone, Debug, PartialEq)]
struct PlacedAt {
    caret: Caret,
    selection: Range<usize>,
    preedit: Option<Range<usize>>,
    metrics: (u64, u32),
    width: i32,
    scroll: i32,
}
impl Placed {
    /// Where the field's line stands for painting. While its newest line is
    /// still being laid out, the last exact placement is painted unchanged;
    /// a field with none paints a provisional excerpt of its text.
    fn of(view: &View<'_>) -> Self {
        let field = view.field;
        let line = match RetainedLine::exact(view) {
            Some(line) => line,
            None => {
                if let Some(placed) = field
                    .inline
                    .borrow()
                    .as_ref()
                    .and_then(|s| s.placed.clone())
                {
                    return placed;
                }
                RetainedLine::provisional(view)
            }
        };
        let at = PlacedAt {
            caret: line.caret(field),
            selection: line.selection(field),
            preedit: field.preedit_range().map(|range| {
                line.mapping.display(range.start, &line.shown)
                    ..line.mapping.display(range.end, &line.shown)
            }),
            metrics: LineKey::of(view).geometry,
            width: view.area.width,
            scroll: field.horizontal_scroll.get(),
        };
        if let Some(placed) = field
            .inline
            .borrow()
            .as_ref()
            .and_then(|state| state.placed.as_ref())
            .filter(|placed| placed.at == at && placed.line.same(&line))
        {
            if line.excerpt.is_none() {
                field.horizontal_scroll.set(placed.scroll);
            }
            return placed.clone();
        }
        #[cfg(test)]
        PLACEMENTS.set(PLACEMENTS.get() + 1);
        let spans = |range: Range<usize>| {
            if range.is_empty() {
                return Vec::new();
            }
            line.rectangles(view, range)
                .into_iter()
                .map(|r| (r.x.round() as i32, r.width.round().max(1.0) as i32))
                .collect::<Vec<_>>()
        };
        let placed = Self {
            scroll: view.scroll_line(&line),
            caret: line.caret_x(view, at.caret),
            selections: spans(at.selection.clone()),
            underlines: at.preedit.clone().map_or_else(Vec::new, spans),
            at,
            line,
        };
        if placed.line.excerpt.is_none() {
            if let Some(state) = field.inline.borrow_mut().as_mut() {
                state.placed = Some(placed.clone());
            }
        }
        placed
    }
}

struct RetainedDrawing {
    line: RetainedLine,
    x: i32,
    selections: Vec<Rect>,
    underlines: Vec<Rect>,
    caret: Option<Rect>,
}
impl RetainedDrawing {
    fn new(view: &View<'_>, focused: bool, now: Instant) -> Self {
        let placed = Placed::of(view);
        let x = view.area.x - placed.scroll;
        let y = view.area.y + 3;
        let height = (view.area.height - 6).max(1);
        let selections = if focused {
            placed
                .selections
                .iter()
                .map(|(left, width)| Rect::new(x + left, y, *width, height))
                .collect()
        } else {
            Vec::new()
        };
        let underlines = placed
            .underlines
            .iter()
            .map(|(left, width)| Rect::new(x + left, view.area.bottom() - 5, (*width).max(2), 2))
            .collect();
        let caret = (focused
            && view.field.caret_visible(now)
            && view.field.preedit().is_none_or(|p| p.cursor_begin >= 0))
        .then(|| Rect::new(x + placed.caret, y, 1, height));
        Self {
            line: placed.line,
            x,
            selections,
            underlines,
            caret,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_harness::{MOD_CTRL as CTRL, MOD_PLAIN as PLAIN, MONO_10};

    struct Form {
        fields: [Field; 2],
        active: Option<usize>,
        changed: usize,
        refused: usize,
    }
    impl Form {
        fn new() -> Self {
            Self {
                fields: [Field::new("aé界 xyz"), Field::secret()],
                active: None,
                changed: 0,
                refused: 0,
            }
        }
    }
    impl Host for Form {
        fn text_field(&self) -> Option<View<'_>> {
            let i = self.active?;
            Some(View {
                field: &self.fields[i],
                text: &MONO_10,
                area: Rect::new(10, 10 + i as i32 * 30, 120, 24),
                size: 14.0,
            })
        }
        fn text_field_mut(&mut self) -> Option<&mut Field> {
            Some(&mut self.fields[self.active?])
        }
        fn focus_text_field_at(&mut self, x: f64, y: f64) -> bool {
            self.active = (0..2).find(|i| Rect::new(10, 10 + *i as i32 * 30, 120, 24).holds(x, y));
            self.active.is_some()
        }
        fn text_field_changed(&mut self) {
            self.changed += 1;
        }
        fn refused_sensitive_copy(&mut self) {
            self.refused += 1;
        }
    }

    struct Address {
        field: Field,
        failures: Vec<PasteFailure>,
    }
    impl Host for Address {
        fn text_field(&self) -> Option<View<'_>> {
            Some(View {
                field: &self.field,
                text: &MONO_10,
                area: Rect::new(10, 10, 300, 24),
                size: 14.0,
            })
        }
        fn text_field_mut(&mut self) -> Option<&mut Field> {
            Some(&mut self.field)
        }
        fn paste_field_text(&mut self, text: &str) -> bool {
            text.lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .is_some_and(|l| self.field.insert(l))
        }
        fn text_field_paste_failed(&mut self, failure: PasteFailure) {
            self.failures.push(failure);
        }
    }

    struct Line(Field);
    impl Host for Line {
        fn text_field(&self) -> Option<View<'_>> {
            Some(View {
                field: &self.0,
                text: &MONO_10,
                area: Rect::new(0, 0, 200, 24),
                size: 14.0,
            })
        }
        fn text_field_mut(&mut self) -> Option<&mut Field> {
            Some(&mut self.0)
        }
        fn select_cut(&mut self) {
            if !self.0.has_selection() {
                self.0.select_all();
            }
        }
    }

    fn mk_view(field: &Field, area: Rect) -> View<'_> {
        View {
            field,
            text: &MONO_10,
            area,
            size: 14.0,
        }
    }
    fn painted_field(
        text: &crate::text::Text,
        paint: impl FnOnce(&mut crate::canvas::Canvas, &crate::text::Text),
    ) -> Vec<u32> {
        let mut bytes = vec![0_u8; 120 * 30 * 4];
        let mut c = crate::canvas::Canvas::new(&mut bytes, 120, 30, 1);
        c.clear(0xff10_1010);
        paint(&mut c, text);
        (0..30)
            .flat_map(|y| (0..120).map(move |x| (x, y)))
            .map(|(x, y)| c.pixel(x, y))
            .collect()
    }

    #[test]
    fn view_scroll_hit_testing_drawing_and_spans() {
        let mut f = Field::new("0123456789abcdefghijkl");
        let a = Rect::new(0, 0, 80, 24);
        let init = mk_view(&f, a).scroll();
        let clicked = mk_view(&f, a).index_at(30.0);
        f.place_caret(clicked, false);
        assert_eq!(
            (mk_view(&f, a).scroll(), mk_view(&f, a).index_at(30.0)),
            (init, clicked)
        );
        f.place_caret(0, false);
        assert_eq!(mk_view(&f, a).scroll(), 0);

        let mut f = Field::new("0123456789é界");
        let now = Instant::now();
        f.place_caret(f.text().len(), false);
        let a = Rect::new(10, 5, 40, 24);
        let v = mk_view(&f, a);
        let d = Drawing::new(&v, true, now);
        assert_eq!(d.x, 10 - v.scroll());
        let caret = d.caret.unwrap();
        assert!(caret.x >= 10 && caret.x < 50 && v.index_at(f64::from(caret.x)) == f.caret());
        f.set_window_focused(false);
        assert!(Drawing::new(&mk_view(&f, a), true, now).caret.is_none());

        let mut f = Field::new("0123456789abcdef");
        f.place_caret(f.text().len(), false);
        let v = mk_view(&f, Rect::new(10, 5, 60, 24));
        let d = Drawing::new(&v, true, now);
        assert!(v.scroll() > 0);
        let (l, r) = v.span(14, 16);
        assert_eq!((l, r, v.index_at(f64::from(l))), (d.x + 140, d.x + 160, 14));
        assert_eq!(v.span(0, 1), (d.x, d.x + 10));

        let mut hidden = Field::secret();
        hidden.insert("ab界");
        assert_eq!(
            mk_view(&hidden, Rect::new(0, 0, 200, 24)).span(2, 5),
            (20, 30)
        );
    }

    #[test]
    fn pointer_drags_lost_mouse_multiclick_and_deferred_replay() {
        let mut inp = Input::new(Clipboard::default());
        let mut form = Form::new();
        inp.focus(&mut form, true);
        assert!(inp.press(&mut form, 10.0, 20.0, false));
        inp.poll(&mut form, Instant::now());
        assert!(
            inp.motion(&mut form, 40.0)
                && form.fields[0].selected() == "aé界"
                && inp.release(&mut form)
        );
        assert!(inp.key(&mut form, 0x51, Some("Q"), PLAIN));
        assert_eq!((form.fields[0].text(), form.changed), ("Q xyz", 1));
        inp.key(&mut form, 0x7a, Some("\u{1a}"), CTRL);
        assert_eq!((form.fields[0].text(), form.changed), ("aé界 xyz", 2));
        inp.key(&mut form, 0x79, None, CTRL);
        assert_eq!(form.fields[0].text(), "Q xyz");

        let mut inp = Input::new(Clipboard::default());
        let (mut first, mut second) = (Form::new(), Form::new());
        inp.focus(&mut first, true);
        assert!(inp.press(&mut first, 10.0, 20.0, false) && inp.motion(&mut first, 40.0));
        let sel = first.fields[0].selected().to_owned();
        crate::field::mouse_lost();
        assert!(!first.fields[0].dragging());
        inp.motion(&mut second, 90.0);
        assert!(!inp.motion(&mut first, 90.0) && !inp.motion(&mut first, 120.0));
        assert_eq!(
            (first.fields[0].selected(), first.fields[0].text()),
            (sel.as_str(), "aé界 xyz")
        );
        assert!(!inp.release(&mut first));
        assert!(
            inp.press(&mut first, 10.0, 20.0, false)
                && inp.motion(&mut first, 40.0)
                && first.fields[0].dragging()
        );

        let mut inp = Input::new(Clipboard::default());
        let mut form = Form::new();
        inp.focus(&mut form, true);
        let now = Instant::now();
        assert!(inp.press_at(&mut form, 62.0, 20.0, false, now) && inp.release(&mut form));
        assert!(inp.press_at(
            &mut form,
            62.0,
            20.0,
            false,
            now + Duration::from_millis(100)
        ));
        assert_eq!(form.fields[0].selected(), "xyz");
        assert!(inp.key(&mut form, 0xff08, None, PLAIN));
        assert_eq!((form.fields[0].text(), form.changed), ("aé界 ", 1));
        assert!(
            !form.fields[0].dragging()
                && !inp.motion(&mut form, 20.0)
                && form.fields[0].selection() == (7, 7)
        );
        assert!(inp.key(&mut form, 0x63, None, CTRL) && form.fields[0].copy_selection().is_none());
        assert!(!inp.release(&mut form));
        assert!(inp.key(&mut form, 0x51, Some("Q"), PLAIN) && form.fields[0].text() == "aé界 Q");

        let mut inp = Input::new(Clipboard::default());
        let mut form = Form::new();
        inp.focus(&mut form, true);
        for (ms, exp) in [
            (0, ""),
            (100, "aé界"),
            (200, "aé界 xyz"),
            (10_000, ""),
            (20_000, ""),
        ] {
            assert!(inp.press_at(
                &mut form,
                15.0,
                20.0,
                false,
                now + Duration::from_millis(ms)
            ));
            inp.release(&mut form);
            assert_eq!(form.fields[0].selected(), exp, "{ms}ms");
        }

        let mut inp = Input::new(Clipboard::default());
        let (mut live, mut replay) = (Form::new(), Form::new());
        inp.focus(&mut live, true);
        for (x, y, sh, ms) in [
            (15.0, 20.0, false, 0),
            (15.0, 20.0, false, 100),
            (15.0, 20.0, false, 200),
            (35.0, 20.0, true, 10_000),
            (15.0, 50.0, false, 20_000),
        ] {
            let at = now + Duration::from_millis(ms);
            assert!(
                inp.press_at(&mut live, x, y, sh, at)
                    && Pointer::press_at(&mut replay, x, y, sh, true, at)
            );
            assert_eq!(live.active, replay.active);
            assert_eq!(
                inp.motion_at(&mut live, x + 20.0, y),
                Pointer::motion_at(&mut replay, x + 20.0, y)
            );
            for (a, b) in live.fields.iter().zip(&replay.fields) {
                assert_eq!(
                    (a.display_selection(), a.dragging(), a.caret_visible(at)),
                    (b.display_selection(), b.dragging(), b.caret_visible(at))
                );
            }
            assert_eq!(inp.release(&mut live), Pointer::release(&mut replay));
            assert!(!replay.text_field().unwrap().field.dragging());
        }
    }

    #[test]
    fn paste_host_filtering_failures_secrets_cut_and_undo() {
        let mut inp = Input::new(Clipboard::default());
        let mut form = Form::new();
        form.active = Some(0);
        inp.focus(&mut form, true);
        inp.poll(&mut form, Instant::now());
        let tok = form.fields[0].token();
        form.fields[0].place_caret(0, false);
        assert!(!inp.apply_paste(&mut form, tok, "late"));
        let tok = form.fields[0].token();
        form.active = Some(1);
        assert!(!inp.apply_paste(&mut form, tok, "wrong field"));
        form.active = Some(0);
        inp.focus(&mut form, false);
        let tok = form.fields[0].token();
        assert!(!inp.apply_paste(&mut form, tok, "unfocused"));
        inp.focus(&mut form, true);
        let tok = form.fields[0].token();
        assert!(inp.apply_paste(&mut form, tok, "on time "));
        assert_eq!(
            (form.fields[0].text(), form.changed),
            ("on time aé界 xyz", 1)
        );

        let mut form = Form::new();
        form.active = Some(0);
        inp.poll(&mut form, Instant::now());
        let tok = form.fields[0].token();
        assert!(inp.received(&mut form, tok, Ok(" field".into())));
        assert_eq!(form.fields[0].text(), "aé界 xyz field");
        assert!(!inp.received(&mut form, tok, Ok("late".into())));
        assert!(!inp.received(&mut form, (u64::MAX, u64::MAX), Ok("stray".into())));
        assert!(!inp.received(&mut form, tok, Err(PasteFailure::TooLong)));
        assert_eq!(form.fields[0].text(), "aé界 xyz field");

        let mut inp = Input::new(Clipboard::default());
        let mut host = Address {
            field: Field::new(""),
            failures: Vec::new(),
        };
        inp.focus(&mut host, true);
        inp.poll(&mut host, Instant::now());
        let tok = host.field.token();
        assert!(inp.apply_paste(&mut host, tok, "\n  https://a.example/  \nsecond"));
        assert_eq!(host.field.text(), "https://a.example/");
        assert!(
            inp.key(&mut host, 0x20, Some(" "), PLAIN)
                && host.field.text() == "https://a.example/ "
        );
        let mut wrapped = Some(&mut host);
        let tok = wrapped.text_field().unwrap().field.token();
        assert!(
            inp.apply_paste(&mut wrapped, tok, "x\ny")
                && host.field.text() == "https://a.example/ x"
        );

        let asked = host.field.token();
        host.field.insert("edited since");
        assert!(
            !Input::report_failure(&mut host, asked, PasteFailure::Unsuitable)
                && host.failures.is_empty()
        );
        let tok = host.field.token();
        assert!(Input::report_failure(&mut host, tok, PasteFailure::TooLong));
        assert!(Input::report_failure(
            &mut Some(&mut host),
            tok,
            PasteFailure::Unreadable
        ));
        assert_eq!(
            host.failures,
            [PasteFailure::TooLong, PasteFailure::Unreadable]
        );

        let mut inp = Input::new(Clipboard::default());
        let mut form = Form::new();
        inp.focus(&mut form, true);
        inp.poll(&mut form, Instant::now());
        assert!(!inp.key(&mut form, 0x76, Some("v"), CTRL));
        form.active = Some(0);
        assert!(
            inp.key(&mut form, 0x76, Some("v"), CTRL)
                && inp.active == Some(form.fields[0].token().0)
        );
        inp.poll(&mut form, Instant::now());
        assert_eq!(inp.active, Some(form.fields[0].token().0));

        let mut inp = Input::new(Clipboard::default());
        let mut form = Form::new();
        form.fields[1].insert("ä界z");
        inp.focus(&mut form, true);
        assert!(inp.press(&mut form, 20.0, 50.0, false) && form.fields[1].caret() == 2);
        inp.motion(&mut form, 40.0);
        inp.release(&mut form);
        assert_eq!(form.fields[1].selected(), "界z");
        form.fields[1].set_secret(false);
        inp.key(&mut form, 0x63, None, CTRL);
        inp.key(&mut form, 0x78, None, CTRL);
        assert_eq!((form.fields[1].text(), form.refused), ("ä界z", 2));
        assert!(form.fields[1].inventory_value().is_none());
        let tok = form.fields[1].token();
        assert!(inp.apply_paste(&mut form, tok, "new") && form.fields[1].text() == "änew");
        inp.key(&mut form, 0x7a, None, CTRL);
        assert_eq!(form.fields[1].text(), "änew");

        let mut inp = Input::new(Clipboard::default());
        let mut line = Line(Field::new("6*7"));
        line.0.place_caret(1, false);
        assert!(
            inp.key(&mut line, 0x78, Some("\u{18}"), CTRL)
                && (line.0.selected(), line.0.text()) == ("6*7", "6*7")
        );

        let mut form = Form::new();
        form.active = Some(0);
        form.fields[0].select_all();
        assert!(inp.key(&mut form, 0x78, Some("\u{18}"), CTRL));
        assert_eq!(
            (form.fields[0].text(), form.changed, form.refused),
            ("aé界 xyz", 0, 0)
        );

        let mut inp = Input::new(Clipboard::default());
        let mut form = Form::new();
        form.active = Some(0);
        inp.focus(&mut form, true);
        assert!(
            !inp.key(&mut form, 0x7a, Some("\u{1a}"), CTRL)
                && !inp.key(&mut form, 0x79, Some("\u{19}"), CTRL)
                && form.changed == 0
        );
        assert!(inp.key(&mut form, 0x51, Some("Q"), PLAIN));
        assert!(
            inp.key(&mut form, 0x7a, Some("\u{1a}"), CTRL) && form.fields[0].text() == "aé界 xyz"
        );
        assert!(
            inp.key(&mut form, 0x79, Some("\u{19}"), CTRL)
                && !inp.key(&mut form, 0x79, Some("\u{19}"), CTRL)
        );
    }

    #[test]
    fn inked_line_painting_and_marked_span_underlining() {
        let text = crate::text::Text::new().expect("compiled-in font");
        let area = Rect::new(4, 3, 110, 24);
        let draw_std = |c: &mut crate::canvas::Canvas, t: &crate::text::Text, f: &Field| {
            paint_line(
                c,
                t,
                f,
                area,
                14.0,
                true,
                0xffe0_e0e0,
                0xff30_5080,
                0xffff_ffff,
            );
        };
        let mut field = Field::new("ink");
        field.select_all();
        field.set_window_focused(false);

        let ordinary = painted_field(&text, |c, t| draw_std(c, t, &field));
        let paint_words = |words: f64| {
            painted_field(&text, |c, t| {
                let inks = Inks {
                    text: Ink::faded(0xffe0_e0e0, words),
                    selection: Ink::solid(0xff30_5080),
                    caret: Ink::solid(0xffff_ffff),
                };
                paint_line_inked(c, t, &field, area, 14.0, true, inks);
            })
        };
        let written = paint_words(1.0);
        assert_eq!(ordinary, written);
        let unwritten = paint_words(0.0);
        let sel = |px: &[u32]| px.iter().filter(|p| **p == 0xff30_5080).count();
        assert!(sel(&unwritten) > 0 && sel(&unwritten) > sel(&written));
        assert!(unwritten
            .iter()
            .all(|p| *p == 0xff30_5080 || *p == 0xff10_1010));

        const MARK: u32 = 0xffff_00ff;
        let mut expr = Field::new("2+foo");
        expr.set_window_focused(false);
        let plain = painted_field(&text, |c, t| draw_std(c, t, &expr));
        let marked = painted_field(&text, |c, t| {
            draw_std(c, t, &expr);
            mark_span(c, t, &expr, area, 14.0, (2, 5), MARK);
        });
        let (from, to) = crate::text_field_view!(&expr, &text, area, 14.0).span(2, 5);
        assert!(from > area.x + 2);
        let pixel = |pic: &[u32], x: i32, y: i32| pic[(y * 120 + x) as usize];
        let mark = area.bottom() - 5;
        assert!((from..to).all(|x| pixel(&marked, x, mark) == MARK));
        assert!((0..30)
            .flat_map(|y| (0..120).map(move |x| (x, y)))
            .filter(|&(x, y)| y < mark || y >= mark + 2 || x < from || x >= to)
            .all(|(x, y)| pixel(&marked, x, y) == pixel(&plain, x, y)));
    }
}

#[cfg(test)]
mod retained_line_tests {
    use super::*;
    use crate::test_harness::FieldHost;
    use crate::{canvas::Canvas, text::Text};

    fn view<'a>(field: &'a Field, text: &'a Text) -> View<'a> {
        View {
            field,
            text,
            area: Rect::new(23, 31, 300, 40),
            size: 20.0,
        }
    }
    fn shape_count(field: &Field) -> u64 {
        field.inline_shapes.get() + u64::try_from(background::counts().0).unwrap()
    }
    fn candidate(field: &mut Field, cursor: i32) {
        use seeddesk_ui::composition::*;
        let ctx = field
            .composition_context(CursorRectangle::default())
            .unwrap();
        let pre = Preedit {
            text: "候補".into(),
            cursor_begin: cursor,
            cursor_end: cursor,
        };
        let tx = Transaction {
            target: ctx.target,
            serial: 1,
            update: Update {
                preedit: Some(pre),
                ..Update::default()
            },
        };
        field.apply_composition(&ctx, &tx).unwrap();
    }

    #[test]
    fn oversized_inline_reuse_and_markers_privacy() {
        let text = Text::new().unwrap();
        let mut f = Field::new("q".repeat(20_000));
        f.place_caret(10, false);
        candidate(&mut f, 0);
        let line = RetainedLine::new(&view(&f, &text));
        let geom = line.geometry.as_ref().unwrap();
        assert!(
            std::mem::size_of_val(geom.glyphs.as_slice())
                + std::mem::size_of_val(geom.clusters.as_slice())
                + std::mem::size_of_val(geom.carets.as_slice())
                > 1024 * 1024
        );
        let (copies, shapes) = (f.inline_display_builds.get(), shape_count(&f));
        let mut px = vec![0; 360 * 100 * 4];
        for _ in 0..3 {
            let v = view(&f, &text);
            paint_line(
                &mut Canvas::new(&mut px, 360, 100, 1),
                &text,
                &f,
                v.area,
                v.size,
                true,
                0xffffffff,
                0xff123456,
                0xffffffff,
            );
            v.cursor_rectangle();
            v.caret_at(73.0);
            v.span(10, 14);
            let reused = RetainedLine::new(&v);
            assert!(
                Arc::ptr_eq(&line.shown, &reused.shown)
                    && Arc::ptr_eq(geom, reused.geometry.as_ref().unwrap())
            );
        }
        candidate(&mut f, "候".len() as i32);
        let moved = RetainedLine::new(&view(&f, &text));
        assert!(
            Arc::ptr_eq(&line.shown, &moved.shown)
                && Arc::ptr_eq(geom, moved.geometry.as_ref().unwrap())
        );
        assert_eq!(
            (f.inline_display_builds.get(), shape_count(&f)),
            (copies, shapes)
        );
        assert!(f.clone().inline.borrow().is_none());
        let other = Text::new().unwrap();
        assert_eq!(text.layout_key(), other.layout_key());
        assert!(Arc::ptr_eq(
            geom,
            RetainedLine::new(&view(&f, &other))
                .geometry
                .as_ref()
                .unwrap()
        ));
        let mut resized = view(&f, &text);
        resized.size += 1.0;
        let new = RetainedLine::new(&resized);
        assert!(!Arc::ptr_eq(geom, new.geometry.as_ref().unwrap()));
        assert_eq!(
            (f.inline_display_builds.get(), shape_count(&f)),
            (copies, shapes + 1)
        );
        f.cancel_composition();
        f.insert("z");
        let edited = RetainedLine::new(&view(&f, &text));
        assert!(&*edited.shown == f.text() && !Arc::ptr_eq(&line.shown, &edited.shown));
        assert_eq!(
            (f.inline_display_builds.get(), shape_count(&f)),
            (copies + 1, shapes + 2)
        );

        let mut f = Field::default().with_line_breaks();
        f.set("a\n界\né");
        let line = RetainedLine::new(&view(&f, &text));
        assert_eq!(&*line.shown, "a↵界↵é");
        for (raw, _) in f.text().char_indices().chain([(f.text().len(), '\0')]) {
            let shown = line.mapping.display(raw, &line.shown);
            assert_eq!(
                (shown, line.mapping.source(shown, line.shown.len())),
                (f.display_offset(raw), raw)
            );
        }
        let mut sec = Field::secret();
        sec.insert("e\u{301}👩‍💻界");
        let masked = RetainedLine::new(&view(&sec, &text));
        assert_eq!(&*masked.shown, "•••");
        for raw in seeddesk_ui::text_layout::grapheme_boundaries(sec.text()) {
            let shown = masked.mapping.display(raw, &masked.shown);
            assert_eq!(
                (shown, masked.mapping.source(shown, masked.shown.len())),
                (sec.display_offset(raw), raw)
            );
        }
        assert!(sec.inline.borrow().is_some());
        let (copies, shapes) = (sec.inline_display_builds.get(), sec.inline_shapes.get());
        let mv = view(&sec, &text);
        mv.cursor_rectangle();
        mv.caret_at(73.0);
        let again = RetainedLine::new(&mv);
        assert!(
            Arc::ptr_eq(&masked.shown, &again.shown)
                && Arc::ptr_eq(
                    masked.geometry.as_ref().unwrap(),
                    again.geometry.as_ref().unwrap()
                )
        );
        assert_eq!(
            (sec.inline_display_builds.get(), sec.inline_shapes.get()),
            (copies, shapes)
        );
        sec.set_secret(false);
        assert!(sec.inline.borrow().is_none());
        let (rev, next) = (
            RetainedLine::new(&view(&sec, &text)),
            RetainedLine::new(&view(&sec, &text)),
        );
        assert!(&*rev.shown == sec.text() && !Arc::ptr_eq(&rev.shown, &next.shown));
        assert!(
            !Arc::ptr_eq(
                rev.geometry.as_ref().unwrap(),
                next.geometry.as_ref().unwrap()
            ) && sec.inline.borrow().is_none()
        );
        sec.set_secret(true);
        assert_eq!(&*RetainedLine::new(&view(&sec, &text)).shown, "•••");
    }

    #[test]
    fn native_bidi_selection_and_inline_painter_shared_geometry() {
        let mut host =
            FieldHost::with_text(Field::new("abc אבג def"), Rect::new(23, 31, 320, 40), 20.0);
        let mut inp = Input::new(Clipboard::default());
        inp.focus(&mut host, true);
        let (start, end) = ("abc ".len(), "abc ".len() + "אב".len());
        let line = host.metrics.layout_line(host.field.text(), 20.0);
        for (key, right) in [(0xff51, false), (0xff53, true)] {
            host.field.place_caret(start, false);
            host.field.place_caret(end, true);
            let exp = line.selection_edge(start..end, right).unwrap();
            assert!(inp.key(&mut host, key, None, TextFieldModifiers::default()));
            assert_eq!(
                (
                    host.field.caret(),
                    host.field.affinity(),
                    host.field.has_selection()
                ),
                (exp.byte, exp.affinity, false)
            );
        }

        let text = Text::new().unwrap();
        let field = Field::new("abc אבג 👩‍💻");
        let v = view(&field, &text);
        let drawing = RetainedDrawing::new(&v, false, Instant::now());
        let (mut actual, mut expected) = (vec![0; 720 * 200 * 4], vec![0; 720 * 200 * 4]);
        paint_line(
            &mut Canvas::new(&mut actual, 720, 200, 2),
            &text,
            &field,
            v.area,
            v.size,
            false,
            0xffffffff,
            0xff123456,
            0xffffffff,
        );
        let mut c = Canvas::new(&mut expected, 720, 200, 2);
        c.clipped(v.area, |c| {
            text.draw_layout(
                c,
                (
                    drawing.x as f64,
                    text.centred_baseline(v.area, v.size) as f64,
                ),
                drawing.line.geometry.as_ref().unwrap(),
                v.size,
                Ink::solid(0xffffffff),
            );
        });
        assert_eq!(actual, expected);
        assert_eq!(
            Drawing::new(&v, false, Instant::now()).shown,
            &*drawing.line.shown
        );
    }
}
