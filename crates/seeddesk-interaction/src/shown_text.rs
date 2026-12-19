//! Selecting and copying any text a surface shows, whatever drew it.
//!
//! Every visible line of text can be selected with the pointer and copied
//! (“Visible text is copyable” in `docs/agents/reference/DESIGN_PHILOSOPHY.md`). A surface
//! does not wire this up per view: its one text-drawing function records
//! each line it lays down into a [`ShownText`], and one [`TextSelection`]
//! per surface turns pointer input over that record into a selection, a
//! highlight and the text a copy puts on the clipboard.
//!
//! Positions are the surface's own buffer pixels, so a record made on a
//! scaled canvas and a pointer position in logical pixels meet once the
//! caller multiplies the pointer by the surface scale.
//!
//! A line drawn inside an interactive control is recorded as a control line.
//! A plain press on one belongs to the control; a press with the override
//! modifier (Alt) selects it like any other text, and
//! [`ShownText::control_text_at`] answers the whole text of the control under
//! a point for a Copy text command. Text a surface must not retain, such as a
//! passphrase or an editable field with its own selection, is never recorded.
//!
//! A finished selection keeps the lines it chose. Each new record is handed
//! to [`TextSelection::follow`], which carries the selection along when its
//! lines scroll, keeps lines scrolled out of view, and drops it only when its
//! text is no longer shown.

use crate::text_layout::{LineLayout, SelectionRectangle};
use std::borrow::Cow;
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;

/// Successive presses this close together in time and place select a word,
/// then a whole line.
pub const MULTI_CLICK_INTERVAL: Duration = Duration::from_millis(400);

/// A rectangle in buffer pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Area {
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub const fn right(self) -> i32 {
        self.x + self.width
    }

    pub const fn bottom(self) -> i32 {
        self.y + self.height
    }

    pub const fn is_empty(self) -> bool {
        self.width <= 0 || self.height <= 0
    }

    pub fn intersect(self, other: Self) -> Self {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        Self::new(x, y, (right - x).max(0), (bottom - y).max(0))
    }

    pub fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Self::new(
            x,
            y,
            self.right().max(other.right()) - x,
            self.bottom().max(other.bottom()) - y,
        )
    }

    pub fn overlaps(self, other: Self) -> bool {
        !self.intersect(other).is_empty()
    }

    fn holds(self, x: f32, y: f32) -> bool {
        x >= self.x as f32
            && x < self.right() as f32
            && y >= self.y as f32
            && y < self.bottom() as f32
    }
}

#[derive(Clone, Debug)]
pub struct ShownLine {
    /// The shaped line, in layout units from its left edge and baseline.
    pub layout: Arc<LineLayout>,
    /// The text that was shaped: the source of the layout's byte ranges.
    pub text: Arc<str>,
    /// The complete value when the line shows it shortened, which a copy
    /// touching this line takes whole.
    pub whole: Option<Arc<str>>,
    /// The left edge and the baseline, in buffer pixels.
    pub left: f32,
    pub baseline: f32,
    /// Buffer pixels per layout unit.
    pub scale: f32,
    /// Visibility clip in buffer pixels, excluding partial-repaint damage bounds.
    pub clip: Area,
    /// Drawn inside an interactive control.
    pub control: bool,
    /// Nonzero control ID; painters must assign unique IDs across merged records.
    pub group: u64,
}

impl ShownLine {
    /// The identity a later frame drawing the same text in the same place
    /// shares, which keeps a selection across repaints.
    pub fn key(&self) -> u64 {
        line_key(
            &self.text,
            self.left,
            self.baseline,
            self.scale,
            &self.layout,
        )
    }

    /// Where the line's ink can be, before clipping.
    pub fn extent(&self) -> Area {
        let top = (self.baseline - self.layout.ascent * self.scale).floor();
        let bottom = (self.baseline + self.layout.descent * self.scale).ceil();
        let left = self.left.floor();
        let right = (self.left + self.layout.width * self.scale).ceil();
        Area::new(
            left as i32,
            top as i32,
            (right - left) as i32,
            (bottom - top) as i32,
        )
    }

    pub fn bounds(&self) -> Area {
        self.extent().intersect(self.clip)
    }

    pub fn byte_at(&self, x: f32) -> usize {
        self.layout.hit_test((x - self.left) / self.scale).byte
    }

    /// The source bytes this line shows: a wrapped paragraph's row shows
    /// part of its paragraph's text.
    pub fn span(&self) -> Range<usize> {
        let start = self.layout.carets.iter().map(|c| c.caret.byte).min();
        let end = self.layout.carets.iter().map(|c| c.caret.byte).max();
        match (start, end) {
            (Some(start), Some(end)) => start.min(self.text.len())..end.min(self.text.len()),
            _ => 0..0,
        }
    }

    /// The highlight for `range` of this line, in buffer pixels.
    pub fn rectangles(&self, range: Range<usize>) -> Vec<Area> {
        self.layout
            .selection_rectangles(range)
            .into_iter()
            .map(|r| self.area_of(r))
            .map(|area| area.intersect(self.clip))
            .filter(|area| !area.is_empty())
            .collect()
    }

    fn area_of(&self, r: SelectionRectangle) -> Area {
        let left = (self.left + r.x * self.scale).floor();
        let right = (self.left + (r.x + r.width) * self.scale).ceil();
        let top = (self.baseline + r.y * self.scale).floor();
        let bottom = (self.baseline + (r.y + r.height) * self.scale).ceil();
        Area::new(
            left as i32,
            top as i32,
            (right - left) as i32,
            (bottom - top) as i32,
        )
    }

    fn moved(&self, (dx, dy): (i32, i32)) -> Self {
        Self {
            left: self.left + dx as f32,
            baseline: self.baseline + dy as f32,
            ..self.clone()
        }
    }

    /// The word, or run of spaces or punctuation, holding `byte`; at the end
    /// of the line, the last one.
    fn word_at(&self, byte: usize) -> Range<usize> {
        let span = self.span();
        let mut words = self.text[span.clone()]
            .split_word_bound_indices()
            .map(|(start, word)| span.start + start..span.start + start + word.len());
        let mut last = None;
        for word in words.by_ref() {
            if byte < word.end {
                return word;
            }
            last = Some(word);
        }
        last.unwrap_or(span)
    }
}

pub fn line_key(text: &str, left: f32, baseline: f32, scale: f32, layout: &LineLayout) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    left.round().to_bits().hash(&mut hasher);
    baseline.round().to_bits().hash(&mut hasher);
    scale.to_bits().hash(&mut hasher);
    layout.width.to_bits().hash(&mut hasher);
    hasher.finish()
}

/// Surface lines (in reading order once `finish` runs) and painter-drawn covers (scrollbars,
/// popovers, menus, dialogs). A cover blocks hits and text drawn before it, while text drawn on top
/// of the cover remains reachable.
#[derive(Clone, Debug, Default)]
pub struct ShownText {
    lines: Vec<ShownLine>,
    rows: Vec<usize>,
    /// When each line was drawn, counted with the covers.
    drawn: Vec<u64>,
    covers: Vec<(Area, u64)>,
    /// Each control's whole area, its group and when it was drawn.
    controls: Vec<(Area, u64, u64)>,
    /// What joins a row of a wrapped paragraph to the row after it, by the
    /// two rows' texts ([`ShownText::soft_wraps`]).
    wraps: HashMap<(u64, u64), Arc<str>>,
    /// Each line a cover drawn after it hides whole, which a selection
    /// passes over: what cannot be seen is not copied.
    hidden: Vec<bool>,
    next: u64,
}

impl ShownText {
    pub fn record(&mut self, line: ShownLine) {
        if !line.bounds().is_empty() && !line.text.is_empty() {
            self.lines.push(line);
            self.drawn.push(self.next);
            self.next += 1;
        }
    }

    pub fn cover(&mut self, area: Area) {
        if !area.is_empty() {
            self.covers.push((area, self.next));
            self.next += 1;
        }
    }

    /// Record the whole area of the control numbered `group`, drawn now: a
    /// Copy text command anywhere on it copies the text drawn in it, even
    /// where the pointer is not on that text.
    pub fn control_area(&mut self, area: Area, group: u64) {
        if !area.is_empty() && group != 0 {
            self.controls.push((area, group, self.next));
            self.next += 1;
        }
    }

    /// Register soft-wrapped paragraph rows after `ShownText::finish`: `joined(row, next)` returns
    /// the separator elided at the wrap (usually a space) so copy rejoins them without a line
    /// break.
    pub fn soft_wraps(&mut self, mut joined: impl FnMut(&str, &str) -> Option<String>) {
        let mut wraps = Vec::new();
        for (i, line) in self.lines.iter().enumerate() {
            let row = self.rows[i];
            for (j, next) in self.lines.iter().enumerate().skip(i + 1) {
                match self.rows[j] {
                    r if r == row => continue,
                    r if r == row + 1 => {
                        if let Some(joiner) = joined(&line.text, &next.text) {
                            wraps.push(((text_hash(&line.text), text_hash(&next.text)), joiner));
                        }
                    }
                    _ => break,
                }
            }
        }
        self.wraps
            .extend(wraps.into_iter().map(|(key, joiner)| (key, joiner.into())));
    }

    pub fn extend_over(&mut self, above: Self) {
        let base = self.next;
        self.lines.extend(above.lines);
        self.drawn.extend(above.drawn.iter().map(|at| base + at));
        self.covers
            .extend(above.covers.iter().map(|&(area, at)| (area, base + at)));
        self.controls.extend(
            above
                .controls
                .iter()
                .map(|&(area, group, at)| (area, group, base + at)),
        );
        self.wraps.extend(above.wraps);
        self.next = base + above.next;
        self.finish();
    }

    /// Assign control groups post-hoc when the surface's hit test rather than painter knows:
    /// `group_of(line)` returns a nonzero control group id, or `None` outside controls.
    pub fn mark_controls(&mut self, mut group_of: impl FnMut(&ShownLine) -> Option<u64>) {
        for line in &mut self.lines {
            let group = group_of(line);
            line.control = group.is_some();
            line.group = group.unwrap_or(0);
        }
    }

    pub fn lines(&self) -> &[ShownLine] {
        &self.lines
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// Put the lines in reading order: rows from top to bottom, each from
    /// left to right. Lines whose ink shares most of its height share a row.
    pub fn finish(&mut self) {
        // Every line keeps when it was drawn as the lines are put in order,
        // so the order is worked out on indices and applied to both at once.
        let mut by_place: Vec<usize> = (0..self.lines.len()).collect();
        by_place.sort_by(|&a, &b| {
            let (a, b) = (&self.lines[a], &self.lines[b]);
            a.baseline
                .total_cmp(&b.baseline)
                .then(a.left.total_cmp(&b.left))
        });
        let mut rows = vec![0; self.lines.len()];
        let mut row = 0;
        let mut band: Option<Area> = None;
        for &i in &by_place {
            let extent = self.lines[i].extent();
            match band {
                Some(current) if shares_row(current, extent) => {}
                Some(_) => {
                    row += 1;
                    band = Some(extent);
                }
                None => band = Some(extent),
            }
            rows[i] = row;
        }
        let mut order = by_place;
        order.sort_by(|&a, &b| {
            rows[a]
                .cmp(&rows[b])
                .then(self.lines[a].left.total_cmp(&self.lines[b].left))
        });
        let lines = std::mem::take(&mut self.lines);
        let mut slots: Vec<Option<ShownLine>> = lines.into_iter().map(Some).collect();
        self.lines = order.iter().filter_map(|&i| slots[i].take()).collect();
        self.rows = order.iter().map(|&i| rows[i]).collect();
        self.drawn = order.iter().map(|&i| self.drawn[i]).collect();
        self.hidden = self
            .lines
            .iter()
            .zip(&self.drawn)
            .map(|(line, &at)| {
                let bounds = line.bounds();
                self.covers
                    .iter()
                    .any(|&(area, cover)| cover > at && area.intersect(bounds) == bounds)
            })
            .collect();
    }

    fn is_hidden(&self, index: usize) -> bool {
        self.hidden.get(index).copied().unwrap_or(false)
    }

    /// Merge a partial-damage repaint: `drawn` replaces the damaged region and sits above retained
    /// earlier lines and covers, which keep their relative z-order.
    pub fn repainted(&self, damage: Area, drawn: Self) -> Self {
        // What this frame drew it drew in its own order, which stands. Of the
        // earlier record only what this frame neither repainted nor drew
        // again is kept, below all of it.
        let mut merged = Self::default();
        let redrawn: std::collections::HashSet<u64> =
            drawn.lines.iter().map(ShownLine::key).collect();
        for (line, &at) in self.lines.iter().zip(&self.drawn) {
            if !line.bounds().overlaps(damage) && !redrawn.contains(&line.key()) {
                merged.lines.push(line.clone());
                merged.drawn.push(at);
            }
        }
        merged.covers = self
            .covers
            .iter()
            .copied()
            .filter(|(area, _)| {
                !area.overlaps(damage) && !drawn.covers.iter().any(|(again, _)| again == area)
            })
            .collect();
        merged.controls = self
            .controls
            .iter()
            .copied()
            .filter(|(area, _, _)| {
                !area.overlaps(damage) && !drawn.controls.iter().any(|(again, _, _)| again == area)
            })
            .collect();
        merged.lines.extend(drawn.lines);
        merged
            .drawn
            .extend(drawn.drawn.iter().map(|&at| self.next + at));
        merged.covers.extend(
            drawn
                .covers
                .iter()
                .map(|&(area, at)| (area, self.next + at)),
        );
        merged.controls.extend(
            drawn
                .controls
                .iter()
                .map(|&(area, group, at)| (area, group, self.next + at)),
        );
        merged.wraps.clone_from(&self.wraps);
        merged.wraps.extend(drawn.wraps);
        merged.next = self.next + drawn.next;
        merged.finish();
        merged
    }

    /// What stands at `(x, y)`, in the order it was drawn: each line's text
    /// and each cover, with when it was drawn, for a test or a diagnosis to
    /// say what it found.
    pub fn stack_at(&self, x: f32, y: f32) -> Vec<String> {
        let mut stack: Vec<(u64, String)> = self
            .lines
            .iter()
            .zip(&self.drawn)
            .filter(|(line, _)| line.bounds().holds(x, y))
            .map(|(line, &at)| {
                let control = if line.control { " (control)" } else { "" };
                (at, format!("line {:?}{control}", &line.text[line.span()]))
            })
            .chain(
                self.covers
                    .iter()
                    .filter(|(area, _)| area.holds(x, y))
                    .map(|&(area, at)| (at, format!("cover {area:?}"))),
            )
            .collect();
        stack.sort_by_key(|(at, _)| *at);
        stack
            .into_iter()
            .map(|(at, what)| format!("{at}: {what}"))
            .collect()
    }

    /// The line under `(x, y)`: the one drawn last there, unless a cover was
    /// drawn over it.
    pub fn line_at(&self, x: f32, y: f32) -> Option<usize> {
        let covered = self
            .covers
            .iter()
            .filter(|(area, _)| area.holds(x, y))
            .map(|&(_, at)| at)
            .max();
        self.lines
            .iter()
            .enumerate()
            .filter(|(i, line)| {
                line.bounds().holds(x, y) && covered.is_none_or(|cover| self.drawn[*i] > cover)
            })
            .max_by_key(|(i, _)| self.drawn[*i])
            .map(|(i, _)| i)
    }

    /// Return the full text of the control at `(x, y)` for Copy text (lines in reading order,
    /// joined like a copy, using `whole` when shortened), or `None` if empty or covered.
    pub fn control_text_at(&self, x: f32, y: f32) -> Option<String> {
        let covered = self
            .covers
            .iter()
            .filter(|(area, _)| area.holds(x, y))
            .map(|&(_, at)| at)
            .max();
        let line = self
            .lines
            .iter()
            .enumerate()
            .filter(|(_, line)| line.bounds().holds(x, y))
            .map(|(i, line)| (self.drawn[i], Some(i), line.group));
        let area = self
            .controls
            .iter()
            .filter(|(area, _, _)| area.holds(x, y))
            .map(|&(_, group, at)| (at, None, group));
        let (at, index, group) = line.chain(area).max_by_key(|&(at, _, _)| at)?;
        if covered.is_some_and(|cover| cover > at) {
            return None;
        }
        let chosen: Vec<usize> = match (index, group) {
            (_, group) if group != 0 => (0..self.lines.len())
                .filter(|&i| self.lines[i].group == group)
                .collect(),
            (Some(i), _) if self.lines[i].control => vec![i],
            _ => return None,
        };
        let mut copied = String::new();
        for (n, &i) in chosen.iter().enumerate() {
            if n > 0 {
                copied.push_str(&separator(self, chosen[n - 1], i));
            }
            let line = &self.lines[i];
            copied.push_str(line.whole.as_deref().unwrap_or(&line.text[line.span()]));
        }
        (!copied.is_empty()).then_some(copied)
    }

    fn index_of(&self, key: u64) -> Option<usize> {
        self.lines.iter().position(|line| line.key() == key)
    }

    /// Candidate `(dx, dy)` scroll shifts between `self` and `after`, ordered commonest first,
    /// inferred from lines appearing once in both records within `clip`.
    fn shifts(&self, after: &Self, clip: Area) -> Vec<(i32, i32)> {
        fn unique(record: &ShownText, clip: Area) -> HashMap<(&str, u32, u32), Option<usize>> {
            let mut seen: HashMap<(&str, u32, u32), Option<usize>> = HashMap::new();
            for (i, line) in record.lines.iter().enumerate() {
                if line.clip == clip {
                    seen.entry((
                        &*line.text,
                        line.scale.to_bits(),
                        line.layout.width.to_bits(),
                    ))
                    .and_modify(|found| *found = None)
                    .or_insert(Some(i));
                }
            }
            seen
        }
        let before = unique(self, clip);
        let later = unique(after, clip);
        let mut votes: HashMap<(i32, i32), usize> = HashMap::new();
        for (key, found) in &before {
            if let (Some(i), Some(Some(j))) = (found, later.get(key)) {
                let (a, b) = (&self.lines[*i], &after.lines[*j]);
                let shift = (
                    (b.left - a.left).round() as i32,
                    (b.baseline - a.baseline).round() as i32,
                );
                *votes.entry(shift).or_default() += 1;
            }
        }
        let mut shifts: Vec<((i32, i32), usize)> = votes.into_iter().collect();
        shifts.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        shifts.into_iter().map(|(shift, _)| shift).collect()
    }

    /// Where a drag at `(x, y)` reaches, in reading order: the line under
    /// it, else the nearest line on its row, else the end of the last row
    /// above it or the start of the first.
    fn reach(&self, x: f32, y: f32, controls: bool) -> Option<(usize, usize)> {
        let candidates = || {
            self.lines
                .iter()
                .enumerate()
                .filter(move |(index, line)| (controls || !line.control) && !self.is_hidden(*index))
        };
        if let Some((index, line)) = candidates().find(|(_, line)| line.bounds().holds(x, y)) {
            return Some((index, line.byte_at(x)));
        }
        let on_row = candidates()
            .filter(|(_, line)| {
                let bounds = line.bounds();
                y >= bounds.y as f32 && y < bounds.bottom() as f32
            })
            .min_by(|(_, a), (_, b)| {
                distance_across(a.bounds(), x).total_cmp(&distance_across(b.bounds(), x))
            });
        if let Some((index, line)) = on_row {
            return Some((index, line.byte_at(x)));
        }
        if let Some((index, line)) =
            candidates().rfind(|(_, line)| (line.bounds().bottom() as f32) <= y)
        {
            return Some((index, line.span().end));
        }
        candidates()
            .next()
            .map(|(index, line)| (index, line.span().start))
    }
}

fn text_hash(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

fn shares_row(band: Area, extent: Area) -> bool {
    let overlap = band.bottom().min(extent.bottom()) - band.y.max(extent.y);
    overlap * 2 > band.height.min(extent.height)
}

fn distance_across(bounds: Area, x: f32) -> f32 {
    if x < bounds.x as f32 {
        bounds.x as f32 - x
    } else if x > bounds.right() as f32 {
        x - bounds.right() as f32
    } else {
        0.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grain {
    Character,
    Word,
    Line,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Spot {
    key: u64,
    byte: usize,
}

#[derive(Clone, Debug)]
struct Selected {
    /// The grain-sized piece the selection started from.
    anchor: (Spot, Spot),
    focus: Spot,
    grain: Grain,
    /// Started with the override modifier: control lines take part.
    controls: bool,
}

#[derive(Clone, Copy, Debug)]
struct Click {
    at: Instant,
    x: f32,
    y: f32,
    count: u8,
}

#[derive(Clone, Copy, Debug)]
struct Held {
    x: f32,
    y: f32,
    moved: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Released {
    NotHeld,
    /// A click that selected nothing: the surface hands it on as an ordinary
    /// click, so a label inside a clickable area still clicks it.
    Click,
    /// A drag, or a double or triple click, chose text. A double or triple
    /// click is still handed on as a click as well.
    Chose {
        clicks: u8,
    },
}

/// A line a finished selection chose, as it was last seen.
#[derive(Clone, Debug)]
struct Chosen {
    line: ShownLine,
    range: Range<usize>,
    /// What a copy puts between the line chosen before this one and this.
    joiner: String,
}

/// Surface text selection: while the press is held, selection resolves against the surface's
/// `ShownText` (which the surface must keep stable); on release it retains chosen lines so
/// selection survives scrolling (`follow`).
#[derive(Clone, Debug, Default)]
pub struct TextSelection {
    selected: Option<Selected>,
    chosen: Vec<Chosen>,
    held: Option<Held>,
    last_click: Option<Click>,
}

impl TextSelection {
    pub fn takes_press(shown: &ShownText, x: f32, y: f32, override_controls: bool) -> bool {
        shown
            .line_at(x, y)
            .is_some_and(|i| override_controls || !shown.lines[i].control)
    }

    /// Whether the pointer over `(x, y)` shows the text cursor.
    pub fn over_text(shown: &ShownText, x: f32, y: f32, override_controls: bool) -> bool {
        Self::takes_press(shown, x, y, override_controls)
    }

    /// Handle a press, returning whether selection took it (an untaken press clears any selection
    /// so later copies aren't stale). `slack` is the buffer-pixel wander threshold for same-place
    /// clicks.
    pub fn press(
        &mut self,
        shown: &ShownText,
        (x, y): (f32, f32),
        override_controls: bool,
        now: Instant,
        slack: f32,
    ) -> bool {
        let Some(index) = shown
            .line_at(x, y)
            .filter(|&i| override_controls || !shown.lines[i].control)
        else {
            self.clear();
            self.last_click = None;
            return false;
        };
        self.chosen.clear();
        let count = match self.last_click {
            Some(last)
                if now.saturating_duration_since(last.at) <= MULTI_CLICK_INTERVAL
                    && (last.x - x).abs() <= slack
                    && (last.y - y).abs() <= slack =>
            {
                last.count % 3 + 1
            }
            _ => 1,
        };
        self.last_click = Some(Click {
            at: now,
            x,
            y,
            count,
        });
        let line = &shown.lines[index];
        let key = line.key();
        let byte = line.byte_at(x);
        let (grain, piece) = match count {
            1 => (Grain::Character, byte..byte),
            2 => (Grain::Word, line.word_at(byte)),
            _ => (Grain::Line, line.span()),
        };
        let start = Spot {
            key,
            byte: piece.start,
        };
        let end = Spot {
            key,
            byte: piece.end,
        };
        self.selected = Some(Selected {
            anchor: (start, end),
            focus: end,
            grain,
            controls: override_controls,
        });
        self.held = Some(Held { x, y, moved: false });
        true
    }

    pub fn drag(&mut self, shown: &ShownText, (x, y): (f32, f32), slack: f32) -> bool {
        let Some(held) = self.held.as_mut() else {
            return false;
        };
        if !held.moved && (held.x - x).abs() <= slack && (held.y - y).abs() <= slack {
            return false;
        }
        held.moved = true;
        let Some(selected) = self.selected.as_mut() else {
            return false;
        };
        let Some((index, byte)) = shown.reach(x, y, selected.controls) else {
            return false;
        };
        let line = &shown.lines[index];
        let byte = match selected.grain {
            Grain::Character => byte,
            Grain::Word => {
                let word = line.word_at(byte);
                if before(shown, (index, byte), selected.anchor.0) {
                    word.start
                } else {
                    word.end
                }
            }
            Grain::Line => {
                let span = line.span();
                if before(shown, (index, byte), selected.anchor.0) {
                    span.start
                } else {
                    span.end
                }
            }
        };
        let focus = Spot {
            key: line.key(),
            byte,
        };
        let changed = selected.focus != focus;
        selected.focus = focus;
        changed
    }

    pub fn release(&mut self, shown: &ShownText) -> Released {
        let Some(held) = self.held.take() else {
            return Released::NotHeld;
        };
        let clicks = self.last_click.map_or(1, |click| click.count);
        let chosen = if held.moved || clicks > 1 {
            self.live(shown)
        } else {
            Vec::new()
        };
        self.selected = None;
        if chosen.is_empty() {
            return Released::Click;
        }
        self.chosen = chosen;
        Released::Chose { clicks }
    }

    pub const fn is_held(&self) -> bool {
        self.held.is_some()
    }

    pub fn clear(&mut self) -> bool {
        self.held = None;
        let chose = !self.chosen.is_empty();
        self.chosen.clear();
        self.selected.take().is_some() || chose
    }

    pub fn forget_vanished(&mut self, shown: &ShownText) -> bool {
        let vanished = match &self.selected {
            Some(selected) => {
                shown.index_of(selected.anchor.0.key).is_none()
                    || shown.index_of(selected.focus.key).is_none()
            }
            None => self
                .chosen
                .iter()
                .any(|chosen| shown.index_of(chosen.line.key()).is_none()),
        };
        if vanished {
            self.clear();
        }
        vanished
    }

    /// Update selection from `before` to `after`, returning whether it was forgotten: follows
    /// scrolled lines, keeps ones scrolled offscreen, and forgets if a line expected to stay
    /// visible disappeared.
    pub fn follow(&mut self, before: &ShownText, after: &ShownText) -> bool {
        if self.selected.is_some() || self.chosen.is_empty() {
            return self.forget_vanished(after);
        }
        let mut clips: Vec<Area> = Vec::new();
        for chosen in &self.chosen {
            if !clips.contains(&chosen.line.clip) {
                clips.push(chosen.line.clip);
            }
        }
        for clip in clips {
            let lines: Vec<usize> = (0..self.chosen.len())
                .filter(|&i| self.chosen[i].line.clip == clip)
                .collect();
            if lines
                .iter()
                .all(|&i| after.index_of(self.chosen[i].line.key()).is_some())
            {
                continue;
            }
            let mut shifts = before.shifts(after, clip);
            if !shifts.contains(&(0, 0)) {
                shifts.push((0, 0));
            }
            // The shift that finds the most of the chosen lines, as long as
            // each one it does not find would be out of sight.
            let followed = shifts
                .into_iter()
                .filter_map(|shift| {
                    let mut found = 0;
                    let mut moved = Vec::with_capacity(lines.len());
                    for &i in &lines {
                        let line = self.chosen[i].line.moved(shift);
                        if let Some(j) = after.index_of(line.key()) {
                            found += 1;
                            moved.push(after.lines[j].clone());
                        } else if line.bounds().is_empty() {
                            moved.push(line);
                        } else {
                            return None;
                        }
                    }
                    Some((found, moved))
                })
                .fold(
                    None,
                    |best: Option<(usize, Vec<ShownLine>)>, next| match best {
                        Some(best) if best.0 >= next.0 => Some(best),
                        _ => Some(next),
                    },
                );
            let Some((_, moved)) = followed else {
                self.clear();
                return true;
            };
            for (&i, line) in lines.iter().zip(moved) {
                self.chosen[i].line = line;
            }
        }
        false
    }

    /// The selected part of each line it shows, in reading order.
    pub fn ranges(&self, shown: &ShownText) -> Vec<(usize, Range<usize>)> {
        let Some(selected) = &self.selected else {
            return self
                .chosen
                .iter()
                .filter_map(|chosen| {
                    shown
                        .index_of(chosen.line.key())
                        .map(|i| (i, chosen.range.clone()))
                })
                .collect();
        };
        let (Some(anchor_start), Some(anchor_end), Some(focus)) = (
            shown.index_of(selected.anchor.0.key),
            shown.index_of(selected.anchor.1.key),
            shown.index_of(selected.focus.key),
        ) else {
            return Vec::new();
        };
        let anchor_start = (anchor_start, selected.anchor.0.byte);
        let anchor_end = (anchor_end, selected.anchor.1.byte);
        let focus = (focus, selected.focus.byte);
        let (from, to) = if focus < anchor_start {
            (focus, anchor_end)
        } else {
            (anchor_start, focus.max(anchor_end))
        };
        (from.0..=to.0)
            .filter(|&i| {
                i == from.0
                    || i == to.0
                    || ((selected.controls || !shown.lines[i].control) && !shown.is_hidden(i))
            })
            .filter_map(|i| {
                let span = shown.lines[i].span();
                let start = if i == from.0 { from.1 } else { span.start };
                let end = if i == to.0 { to.1 } else { span.end };
                (start < end).then_some((i, start..end))
            })
            .collect()
    }

    fn live(&self, shown: &ShownText) -> Vec<Chosen> {
        let ranges = self.ranges(shown);
        let mut chosen: Vec<Chosen> = Vec::with_capacity(ranges.len());
        let mut previous: Option<usize> = None;
        for (i, range) in ranges {
            let joiner = previous.map_or(String::new(), |before| {
                separator(shown, before, i).into_owned()
            });
            previous = Some(i);
            chosen.push(Chosen {
                line: shown.lines[i].clone(),
                range,
                joiner,
            });
        }
        chosen
    }

    /// The highlight of every selected line, by line identity, for a painter
    /// to lay down behind that line's glyphs when it draws it again.
    pub fn highlights(&self, shown: &ShownText) -> Vec<(u64, Range<usize>)> {
        self.ranges(shown)
            .into_iter()
            .map(|(i, range)| (shown.lines[i].key(), range))
            .collect()
    }

    /// The area a change of selection repaints: every line it touches.
    pub fn area(&self, shown: &ShownText) -> Area {
        self.ranges(shown)
            .into_iter()
            .fold(Area::default(), |area, (i, _)| {
                area.union(shown.lines[i].bounds())
            })
    }

    /// Clipboard text in reading order (including `whole` for shortened lines and offscreen chosen
    /// lines): touching same-row spans concatenate, ~space gaps insert a space, wider gaps insert a
    /// tab, and rows break with newlines except soft-wrapped paragraph rows.
    pub fn text(&self, shown: &ShownText) -> Option<String> {
        let live;
        let chosen = if self.selected.is_some() {
            live = self.live(shown);
            &live
        } else {
            &self.chosen
        };
        let mut copied = String::new();
        for chosen in chosen {
            copied.push_str(&chosen.joiner);
            match &chosen.line.whole {
                Some(whole) => copied.push_str(whole),
                None => copied.push_str(&chosen.line.text[chosen.range.clone()]),
            }
        }
        (!copied.is_empty()).then_some(copied)
    }

    pub fn is_empty(&self, shown: &ShownText) -> bool {
        match self.selected {
            Some(_) => self.ranges(shown).is_empty(),
            None => self.chosen.is_empty(),
        }
    }
}

fn separator(shown: &ShownText, before: usize, after: usize) -> Cow<'_, str> {
    let (a, b) = (&shown.lines[before], &shown.lines[after]);
    let (row_a, row_b) = (shown.rows.get(before), shown.rows.get(after));
    if row_a != row_b {
        if row_a.zip(row_b).is_some_and(|(a, b)| a + 1 == *b) {
            // The next row of the same paragraph: what lay between them.
            let (span_a, span_b) = (a.span(), b.span());
            if (Arc::ptr_eq(&a.text, &b.text) || a.text == b.text)
                && span_a.end < a.text.len()
                && span_a.end <= span_b.start
            {
                return Cow::Borrowed(&a.text[span_a.end..span_b.start]);
            }
            if let Some(joiner) = shown.wraps.get(&(text_hash(&a.text), text_hash(&b.text))) {
                return Cow::Borrowed(joiner);
            }
        }
        return Cow::Borrowed("\n");
    }
    let (left, right) = (a.extent(), b.extent());
    let gap = right.x - left.right();
    let height = left.height.min(right.height).max(1);
    Cow::Borrowed(if gap * 8 <= height {
        ""
    } else if gap * 5 <= height * 3 {
        " "
    } else {
        "\t"
    })
}

fn before(shown: &ShownText, (index, byte): (usize, usize), spot: Spot) -> bool {
    shown
        .index_of(spot.key)
        .is_some_and(|anchor| (index, byte) < (anchor, spot.byte))
}

#[cfg(test)]
#[path = "shown_text_tests.rs"]
mod tests;
