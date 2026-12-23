//! The words being typed onto the picture with the text tool: where their lines stand, how they
//! are drawn, and the shared field that edits them in place.

use super::{App, Drag};
use crate::geom::Rect;
use crate::image::{Coverage, Image};
use crate::inspect::WidgetSource;
use crate::messages::{self, Notice};
use crate::text::Text;
use crate::tool::Settings;
use seeddesk_app_drawing::text::LineShaper;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_widgets::field::Field;
use seeddesk_app_widgets::field_input::{Metrics, View};
use seeddesk_app_widgets::keys::{Key, KeyPress};
use seeddesk_app_widgets::text_box;
use seeddesk_ui::text_layout::{paragraph_ranges, LineLayout, Paragraph};
use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

pub const FRAME_DEFINITION_SOURCE: WidgetSource = widget_source!(Definition);

/// How far above its line the picture's face reaches, as a share of its size: from there to the
/// foot of a descender is one line's height.
const LETTER_ASCENT: f64 = 0.93;
/// How much wider bold letters' strokes are, as a share of their size, to the nearest pixel: the
/// shared text's own bold is made for the desktop's faces and sizes, and letters in the picture
/// stay in theirs.
const BOLD_SMEAR: f32 = 0.055;

/// How far the box behind the words reaches past them, and how far its corners are rounded, as
/// shares of the letters' size.
const BACKING_ACROSS: f64 = 0.4;
const BACKING_DOWN: f64 = 0.15;
const BACKING_ROUNDING: f64 = 0.45; // theme-ratchet: content

/// Room past the end of the longest line for the caret, in logical pixels.
const CARET_ROOM: i32 = 6;
/// How far outside the words their frame stands, and how far outside the frame it can still be
/// taken hold of, in logical pixels.
const FRAME_ROOM: i32 = 6;
const FRAME_REACH: i32 = 4;

/// Positions and lengths beyond this are no picture's, and adding a few of them stays a number.
const FURTHEST: i64 = 1 << 29;

fn held(at: i64) -> i32 {
    at.clamp(-FURTHEST, FURTHEST) as i32
}

fn smear(size: f32) -> i32 {
    (size * BOLD_SMEAR).round().max(1.0) as i32
}

/// Visit the coverage of one line of bold letters, whose line begins at `at`.
pub fn lay_bold(
    text: &Text,
    at: (i32, i32),
    words: &str,
    size: f32,
    mut lay: impl FnMut(i32, i32, u8),
) {
    let smear = smear(size);
    text.lay_content(at.0, at.1, words, size, |x, y, covered| {
        for along in 0..=smear {
            lay(x + along, y, covered);
        }
    });
}

/// Where lettered lines stand, in picture pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Block {
    left: i32,
    /// The line the first row of letters stands on.
    baseline: i32,
    /// From one line to the next.
    advance: i32,
    lines: i32,
    /// How long the longest line is.
    width: i32,
    size: u32,
}

impl Block {
    /// The lines of `words`, the first of them beginning at `at` half way up its capital letters.
    pub fn of(text: &Text, words: &str, at: (i32, i32), size: u32, bold: bool) -> Self {
        let letters = size as f32;
        let widest = paragraph_ranges(words)
            .map(|line| text.content_width(&words[line], letters))
            .max()
            .unwrap_or(0);
        Self {
            left: at.0,
            baseline: held(i64::from(at.1) + (i64::from(size) * 3 + 4) / 8),
            advance: text.content_line_height(letters).max(1),
            lines: held(paragraph_ranges(words).count() as i64).max(1),
            width: if bold && widest > 0 {
                widest.saturating_add(smear(letters))
            } else {
                widest
            },
            size,
        }
    }

    /// The line that row of letters stands on.
    fn baseline(&self, row: i32) -> i32 {
        held(i64::from(self.baseline) + i64::from(row) * i64::from(self.advance))
    }

    fn top(&self, row: i32) -> i32 {
        let ascent = (f64::from(self.size) * LETTER_ASCENT).ceil() as i64;
        held(i64::from(self.baseline(row)) - ascent)
    }

    /// The row a height in the picture falls in, or the nearest one.
    fn row_at(&self, y: f64) -> i32 {
        ((y - f64::from(self.top(0))) / f64::from(self.advance))
            .floor()
            .clamp(0.0, f64::from(self.lines - 1)) as i32
    }

    /// The box the lines themselves stand in.
    pub fn bounds(&self) -> Rect {
        let (top, bottom) = (self.top(0), self.top(self.lines));
        Rect::new(self.left, top, self.width.max(0), bottom - top)
    }

    /// The box laid behind them.
    pub fn backing(&self) -> Rect {
        let room = |share: f64| (f64::from(self.size) * share).ceil() as i32;
        self.bounds()
            .inset_xy(-room(BACKING_ACROSS), -room(BACKING_DOWN))
    }

    /// Everywhere any of their ink may fall, accents and slants and all.
    fn ink(&self) -> Rect {
        let reach = held(i64::from(self.size) * 2);
        self.bounds().inset(-reach)
    }
}

/// Draws the lines of `words` where `block` places them, in one go so that overlapping
/// translucent letters are no darker, and `behind` as the colour of the box they stand on when
/// `settings` ask for one. The letters are in a fixed built-in face whatever the desktop's is.
/// Answers the area it may have changed; on allocation failure the image stays as it was.
pub fn letter(
    image: &mut Image,
    text: &Text,
    block: &Block,
    words: &str,
    settings: Settings,
    behind: u32,
) -> Result<Rect, Notice> {
    if words.is_empty() {
        return Ok(Rect::EMPTY);
    }
    let size = block.size as f32;
    let area = block.ink().intersect(image.bounds());
    let mut letters = Coverage::over(area)?;
    let reach = held(i64::from(block.size) * 2);
    for (row, line) in (0..).zip(paragraph_ranges(words)) {
        let baseline = block.baseline(row);
        // Lines above and below the picture show nothing of themselves in it.
        if baseline.saturating_add(reach) < area.y || baseline - reach > area.bottom() {
            continue;
        }
        let mut laid = Ok(());
        let at = (block.left, baseline);
        let mut cover = |x: i32, y: i32, covered: u8| {
            if laid.is_ok() {
                laid = letters.cover(x, y, covered);
            }
        };
        if settings.bold {
            lay_bold(text, at, &words[line], size, &mut cover);
        } else {
            text.lay_content(at.0, at.1, &words[line], size, &mut cover);
        }
        laid?;
    }
    let ink = settings.ink();
    if !settings.backed || behind >> 24 == 0 {
        return image.cover(&letters, ink, crate::image::Paint::Over);
    }
    let backing = block.backing();
    let mut plate = Coverage::over(backing.intersect(image.bounds()))?;
    plate.lay_box(backing, f64::from(block.size) * BACKING_ROUNDING)?;
    let strength = settings.opacity.min(100) * 255 / 100;
    image.cover_layers(
        &[(&plate, behind), (&letters, settings.colour)],
        strength as u8,
    )
}

/// What the words measured when they were last asked about, and what that was measured from.
struct Measured {
    words: String,
    key: (u64, u32, bool, (i32, i32)),
    block: Block,
}

/// Active text-tool session delegating editing/clipboard to shared `Field` and compositing live
/// over pre-click `base` (Enter commits, Escape reverts).
pub struct Lettering {
    /// The picture as it stood before the click: what the words are laid over
    /// every time they change, and what one undo takes them back to.
    pub(super) base: Image,
    /// Where the words shown now may differ from that.
    drawn: Rect,
    /// The window's box the frame round them was last drawn in.
    framed: Rect,
    /// Where the click was, in picture pixels: the left end of the first line, half way up its
    /// capital letters.
    pub(super) at: (i32, i32),
    pub field: Field,
    /// Whether it was begun with the right button, which letters in the second
    /// colour.
    pub(super) secondary: bool,
    pub(super) measure: OnPicture,
    measured: RefCell<Option<Measured>>,
    /// The row the pointer is at, while it and not the keyboard was used last ([`App::aim_at_words`]).
    aimed: Cell<Option<i32>>,
}

impl Lettering {
    pub(super) fn new(
        base: Image,
        text: &Rc<Text>,
        at: (i32, i32),
        words: &str,
        secondary: bool,
    ) -> Self {
        let mut field = Field::default().with_limit(usize::MAX).with_multiline();
        field.set(words);
        Self {
            base,
            drawn: Rect::EMPTY,
            framed: Rect::EMPTY,
            at,
            field,
            secondary,
            measure: OnPicture {
                text: Rc::clone(text),
                zoom: Cell::new(1.0),
            },
            measured: RefCell::new(None),
            aimed: Cell::new(None),
        }
    }

    /// Where the words stand, measured again only once they or what they are measured with
    /// changed.
    fn block(&self, settings: &Settings) -> Block {
        let key = (
            self.measure.text.content_layout_key(),
            settings.text_size,
            settings.bold,
            self.at,
        );
        let mut measured = self.measured.borrow_mut();
        if let Some(known) = measured
            .as_ref()
            .filter(|known| known.key == key && known.words == self.field.text())
        {
            return known.block;
        }
        let words = self.field.text().to_owned();
        let block = Block::of(
            &self.measure.text,
            &words,
            self.at,
            settings.text_size,
            settings.bold,
        );
        *measured = Some(Measured { words, key, block });
        block
    }

    /// The row the caret is in.
    fn caret_row(&self) -> i32 {
        let before = &self.field.text()[..self.field.caret()];
        held(paragraph_ranges(before).count() as i64 - 1).max(0)
    }
}

/// Measures lettering using the picture's font scaled by zoom so the shared Field places its caret
/// and reads pointer hits on the zoomed canvas letters rather than UI text coordinates. The
/// picture's lines end only where a line break was typed.
pub(super) struct OnPicture {
    pub(super) text: Rc<Text>,
    pub(super) zoom: Cell<f64>,
}

impl Metrics for OnPicture {
    fn line_layout(&self, text: &str, size: f32) -> Option<Arc<LineLayout>> {
        self.line_shaper(size)
            .map(|shaper| Arc::new(shaper.shape(text)))
    }

    fn line_shaper(&self, size: f32) -> Option<LineShaper> {
        self.text.content_line_shaper(size)?.scaled(self.zoom.get())
    }

    fn wrap_paragraph(&self, paragraph: &Paragraph, _: f32, _: i32) -> Vec<Range<usize>> {
        std::iter::once(0..paragraph.text().len()).collect()
    }

    fn paragraph_line(
        &self,
        paragraph: &Paragraph,
        _: Range<usize>,
        size: f32,
    ) -> Option<Arc<LineLayout>> {
        // Every range asked for is the whole of its paragraph, which is never wrapped.
        self.line_layout(paragraph.text(), size)
    }

    fn layout_key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut key = std::collections::hash_map::DefaultHasher::new();
        self.text.content_layout_key().hash(&mut key);
        self.zoom.get().to_bits().hash(&mut key);
        key.finish()
    }

    fn measure(&self, text: &str, size: f32) -> i32 {
        (f64::from(self.text.content_width(text, size)) * self.zoom.get()).round() as i32
    }

    fn line_height(&self, size: f32) -> i32 {
        let height = f64::from(self.text.content_line_height(size)) * self.zoom.get();
        (height.round() as i32).max(1)
    }
}

/// What is drawn over the words while they are typed, in the window's logical pixels.
pub struct Marks {
    pub frame: Rect,
    pub selection: Vec<Rect>,
    pub caret: Option<Rect>,
}

impl App {
    pub const FRAME_ACTION_SOURCE: WidgetSource = widget_source!(Action);

    pub(super) fn begin_lettering(&mut self, at: (i32, i32), secondary: bool) {
        self.finish_lettering();
        if self.lettering.is_some() {
            // The words before these could not be put down, and are still there to be.
            return;
        }
        self.lettering = Some(Lettering::new(
            self.image.clone(),
            &self.text,
            at,
            "",
            secondary,
        ));
        self.draft_changed();
        self.report(messages::plain(
            "Type the words — Shift+Enter starts another line and Enter puts them down. Drag the frame round them to move them.",
        ));
    }

    /// What lays the words being typed onto the picture as they and the settings stand now.
    fn lettered(&self, lettering: &Lettering) -> impl FnOnce(&mut Image) -> Result<Rect, Notice> {
        let settings = self.draw_settings(lettering.secondary);
        let behind = if lettering.secondary {
            self.settings.colour
        } else {
            self.secondary
        };
        let block = lettering.block(&settings);
        let words = lettering.field.text().to_owned();
        let text = Rc::clone(&self.text);
        move |image| letter(image, &text, &block, &words, settings, behind)
    }

    pub(super) fn redraw_lettering(&mut self) {
        let Some(lettering) = self.lettering.as_ref() else {
            return;
        };
        let (base, last) = (lettering.base.clone(), lettering.drawn);
        let draw = self.lettered(lettering);
        let drawn = self.redraw_preview(&base, last, draw);
        // The caret, what is selected and the line showing where they can be taken hold of all
        // stand inside the frame.
        let frame = self.words_frame().unwrap_or_default().inset(-1);
        let Some(lettering) = self.lettering.as_mut() else {
            return;
        };
        lettering.drawn = drawn;
        let before = std::mem::replace(&mut lettering.framed, frame);
        self.repaint
            .changed(before.union(frame).intersect(self.layout().canvas));
    }

    /// Put the words down as they stand, as one step of the history. Nothing typed leaves nothing,
    /// and no step; words there is no memory to put down stay as they are, to be put down later.
    pub(super) fn finish_lettering(&mut self) {
        let Some(mut lettering) = self.lettering.take() else {
            return;
        };
        self.repaint.whole();
        self.let_go_of_words();
        let words = lettering.field.text().to_owned();
        if self
            .image
            .restore_rect(&lettering.base, lettering.drawn)
            .is_err()
        {
            self.image = lettering.base.clone();
        }
        let drawn = if words.trim().is_empty() {
            Rect::EMPTY
        } else {
            let draw = self.lettered(&lettering);
            match draw(&mut self.image) {
                Ok(drawn) => drawn,
                Err(trouble) => {
                    lettering.drawn = Rect::EMPTY;
                    self.lettering = Some(lettering);
                    self.report_trouble(trouble);
                    return;
                }
            }
        };
        if !self.image.differs_in(&lettering.base, drawn) {
            self.image = lettering.base;
            self.draft_cancelled();
            self.report("");
            return;
        }
        self.remember_change(lettering.base, drawn);
        self.touched();
        self.report(messages::detail("lettered.heading", &[], words));
    }

    pub(super) fn cancel_lettering(&mut self) {
        if let Some(lettering) = self.lettering.take() {
            self.let_go_of_words();
            self.image = lettering.base;
            self.report(messages::plain("Took the words back"));
            self.draft_cancelled();
            self.repaint.whole();
        }
    }

    fn let_go_of_words(&mut self) {
        if matches!(self.drag, Some(Drag::Words { .. })) {
            self.drag = None;
        }
    }

    fn words_block(&self) -> Option<(&Lettering, Block)> {
        let lettering = self.lettering.as_ref()?;
        Some((lettering, lettering.block(&self.settings)))
    }

    /// The window's box the words stand in, with room for the caret after the longest line.
    pub fn words_area(&self) -> Option<Rect> {
        let (_, block) = self.words_block()?;
        let shown = self.placement().window_rect(block.bounds());
        Some(Rect::new(
            shown.x,
            shown.y,
            shown.width.saturating_add(CARET_ROOM),
            shown.height.max(1),
        ))
    }

    /// The frame round the words being typed, and round the box behind them, which is what they
    /// are dragged about by.
    pub fn words_frame(&self) -> Option<Rect> {
        let (lettering, block) = self.words_block()?;
        let mut held = self.words_area()?;
        if self.settings.backed && !lettering.field.is_empty() {
            held = held.union(self.placement().window_rect(block.backing()));
        }
        Some(held.inset(-FRAME_ROOM))
    }

    /// Whether a press at a point of the window takes hold of the words rather than going among
    /// them or onto the picture.
    pub fn words_held_at(&self, x: f64, y: f64) -> bool {
        self.words_frame()
            .is_some_and(|frame| frame.inset(-FRAME_REACH).holds(x, y))
            && self.words_area().is_some_and(|area| !area.holds(x, y))
    }

    /// The words being typed as the shared field sees them: where they stand
    /// in the window and how wide each of them is there, which is where its
    /// caret is drawn and where a press inside them puts it.
    ///
    /// The field counts its rows in whole pixels of the window, which at most zooms is not quite
    /// what a line of the picture comes to. The row being looked at stands exactly where it is
    /// shown, so whatever is asked about that row is answered right however long the text is.
    pub fn lettering_view(&self) -> Option<View<'_>> {
        let (lettering, block) = self.words_block()?;
        let placement = self.placement();
        lettering.measure.zoom.set(placement.zoom());
        let size = block.size as f32;
        let row = lettering
            .aimed
            .get()
            .unwrap_or_else(|| lettering.caret_row())
            .min(block.lines - 1);
        let height = lettering.measure.line_height(size);
        let area = self.words_area()?;
        let (_, top) = placement.window_point(0.0, f64::from(block.top(row)));
        let above = held(i64::from(row) * i64::from(height));
        Some(View {
            field: &lettering.field,
            text: &lettering.measure,
            area: Rect::new(
                area.x,
                (top.round() as i32).saturating_sub(above),
                area.width,
                held(i64::from(block.lines) * i64::from(height)),
            ),
            size,
        })
    }

    /// The pointer is at this height of the window, and what it does next is about the row there.
    pub fn aim_at_words(&self, y: f64) {
        if let Some((lettering, block)) = self.words_block() {
            let (_, at) = self.placement().image_point(0.0, y);
            lettering.aimed.set(Some(block.row_at(at)));
        }
    }

    /// The frame, the caret and what is selected, for the words being typed.
    pub fn lettering_marks(&self, now: Instant) -> Option<Marks> {
        let frame = self.words_frame()?;
        let (lettering, block) = self.words_block()?;
        let view = self.lettering_view()?;
        let placement = self.placement();
        let canvas = self.layout().canvas;
        let height = view.text.line_height(view.size);
        let row = |row: i32| {
            let (_, top) = placement.window_point(0.0, f64::from(block.top(row)));
            top.round() as i32
        };
        let field = view.field;
        let composing = field.preedit();
        let caret = (field.caret_visible(now)
            && composing.is_none_or(|preedit| preedit.cursor_begin >= 0))
        .then(|| {
            let x = text_box::Layout::new(&view).cursor_rectangle(&view).x;
            Rect::new(x, row(lettering.caret_row()), 1, height)
        });
        let (from, to) = field.selection();
        let mut selection = Vec::new();
        if from < to && composing.is_none() {
            for (index, line) in (0..).zip(paragraph_ranges(field.text())) {
                let top = row(index);
                if line.start > to || top >= canvas.bottom() {
                    break;
                }
                if line.end < from || top + height <= canvas.y {
                    continue;
                }
                let words = &field.text()[line.clone()];
                let Some(shaped) = view.text.line_layout(words, view.size) else {
                    continue;
                };
                let chosen = from.max(line.start) - line.start..to.min(line.end) - line.start;
                selection.extend(shaped.selection_rectangles(chosen).into_iter().map(|part| {
                    Rect::new(
                        view.area.x + part.x.round() as i32,
                        top,
                        part.width.round().max(1.0) as i32,
                        height,
                    )
                }));
                if to > line.end {
                    // The line break is chosen too, which an empty line has nothing else to show.
                    let end = view.area.x + shaped.width.round() as i32;
                    selection.push(Rect::new(end, top, (height / 4).max(2), height));
                }
            }
        }
        Some(Marks {
            frame,
            selection,
            caret,
        })
    }

    /// Whether the words being typed are what the keyboard and the wheel over them belong to.
    pub fn words_take_keys(&self) -> bool {
        self.lettering.is_some()
            && self.dialog.is_none()
            && self.picking.is_none()
            && !self.standing()
            && !self.qr_open()
            && !self.print.active()
    }

    /// The keys that are the text tool's own rather than the field's: Enter puts the words down,
    /// where Shift with it goes on to another line, and Control with an arrow moves all of them.
    /// Answers whether this was one.
    pub fn lettering_key(&mut self, press: &KeyPress) -> bool {
        if !self.words_take_keys() {
            return false;
        }
        if let Some(lettering) = &self.lettering {
            lettering.aimed.set(None);
        }
        let held = press.modifiers;
        if held.alt || held.logo {
            return false;
        }
        let step = if held.shift { 10 } else { 1 };
        let by = match press.named {
            Some(Key::Enter) if !held.shift => {
                self.finish_lettering();
                return true;
            }
            Some(Key::Left) if held.control => (-step, 0),
            Some(Key::Right) if held.control => (step, 0),
            Some(Key::Up) if held.control => (0, -step),
            Some(Key::Down) if held.control => (0, step),
            _ => return false,
        };
        if let Some(lettering) = &self.lettering {
            let at = lettering.at;
            self.move_words((at.0.saturating_add(by.0), at.1.saturating_add(by.1)));
        }
        true
    }

    /// Take the words being typed to `at`, as they stand. Some of them always stays over the
    /// picture, where they can be seen and taken hold of again.
    pub(super) fn move_words(&mut self, at: (i32, i32)) {
        let Some((lettering, block)) = self.words_block() else {
            return;
        };
        let (from, box_now, bounds) = (lettering.at, block.bounds(), self.image.bounds());
        let within = |to: i32, from: i32, near: i32, length: i32, room: i32| {
            let offset = i64::from(near) - i64::from(from);
            let keep = i64::from(length.clamp(1, room.clamp(1, 8)));
            let least = keep - i64::from(length.max(1)) - offset;
            held(i64::from(to).clamp(least, i64::from(room) - keep - offset))
        };
        let to = (
            within(at.0, from.0, box_now.x, box_now.width, bounds.width),
            within(at.1, from.1, box_now.y, box_now.height, bounds.height),
        );
        if to == from {
            return;
        }
        if let Some(lettering) = self.lettering.as_mut() {
            lettering.at = to;
        }
        self.redraw_lettering();
        self.draft_changed();
    }

    /// Where a press on the frame takes hold of the words, as how far that is from their place.
    pub(super) fn grab_words(&mut self, pixel: (i32, i32)) {
        if let Some(lettering) = &self.lettering {
            self.drag = Some(Drag::Words {
                grab: (
                    pixel.0.saturating_sub(lettering.at.0),
                    pixel.1.saturating_sub(lettering.at.1),
                ),
            });
        }
    }
}
