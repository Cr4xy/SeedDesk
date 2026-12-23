//! Shared modal dialog panel with a custom content band (`Spec::content`) and steady-sizing
//! (`Spec::steady`, `Button::room_for`) so answers stay under the pointer across pages.

use seeddesk_ui::ButtonState;

use seeddesk_ui::appearance::skin;

use crate::canvas::Canvas;
use crate::controls::{self, ButtonStyle, Look};
use crate::geom::Rect;
use crate::looks;
use crate::text::{Align, Text};
use crate::theme;
use crate::widget::{Hierarchy, WidgetSource};
use crate::widget_source;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Button<'a> {
    pub label: &'a str,
    /// The answer Enter gives wears [`Look::Primary`], one that destroys
    /// something [`Look::Danger`], and every other one [`Look::Plain`].
    pub look: Look,
    pub enabled: bool,
    /// Longer words it keeps the room for, so an answer whose words change —
    /// **Next** that becomes **Save and connect** on a sheet's last page —
    /// keeps its size, and every answer its place.
    pub room_for: Option<&'a str>,
}

impl<'a> Button<'a> {
    pub const fn new(label: &'a str, look: Look) -> Self {
        Self {
            label,
            look,
            enabled: true,
            room_for: None,
        }
    }

    pub const fn plain(label: &'a str) -> Self {
        Self::new(label, Look::Plain)
    }

    pub const fn primary(label: &'a str) -> Self {
        Self::new(label, Look::Primary)
    }

    pub const fn danger(label: &'a str) -> Self {
        Self::new(label, Look::Danger)
    }

    #[must_use]
    pub const fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    #[must_use]
    pub const fn room_for(mut self, words: &'a str) -> Self {
        self.room_for = Some(words);
        self
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Content {
    pub least: i32,
    pub most: i32,
}

impl Content {
    pub const NONE: Self = Self { least: 0, most: 0 };

    pub const fn exactly(height: i32) -> Self {
        Self {
            least: height,
            most: height,
        }
    }

    pub const fn between(least: i32, most: i32) -> Self {
        Self { least, most }
    }
}

/// Where a question asked page by page stands: the page showing, counted
/// from nought, of how many.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Page {
    pub index: usize,
    pub count: usize,
}

impl Page {
    #[must_use]
    pub fn label(self) -> String {
        crate::localization::format(
            "dialog.step",
            &[
                ("index", &crate::regional::integer(self.index + 1)),
                ("count", &crate::regional::integer(self.count)),
            ],
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spec<'a> {
    pub title: &'a str,
    pub message: &'a str,
    /// The first line of a message too long for the window that is shown.
    pub message_scroll: usize,
    /// Reserve a message scrollbar; the offset then counts logical pixels.
    pub message_scrollbar: bool,
    /// What went wrong with the last answer, standing between the message
    /// and the window's own controls.
    pub complaint: Option<&'a str>,
    /// How the work an answer started is going, or how it ended, standing
    /// where a complaint would and above one, in the quieter ink.
    pub note: Option<&'a str>,
    pub page: Option<Page>,
    /// How many lines of note and complaint the panel keeps room for whether
    /// it has them or not, so a question that changes as it is answered keeps
    /// its size and its answers their places.
    pub steady: usize,
    pub content: Content,
    /// The answers in the order they are drawn, left to right, along the
    /// panel's right-hand end.
    pub buttons: &'a [Button<'a>],
    pub width: i32,
    pub focused: Option<usize>,
    pub memory: Option<&'a WrapMemory>,
    /// Whether every line of the message is one value, which a right click offers to copy.
    pub values: bool,
}

/// Caches wrapped message lines across frames because wrapping long licences costs more than one
/// frame. Invalidated only when the message, width, text size, output scale, or font face changes.
#[derive(Default)]
pub struct WrapMemory(std::cell::RefCell<Option<Remembered>>);

struct Remembered {
    message: String,
    width: i32,
    pixels: u32,
    scale: i32,
    face: seeddesk_ui::appearance::theme::Face,
    face_id: seeddesk_ui::text_layout::FaceId,
    lines: std::rc::Rc<[String]>,
}

impl WrapMemory {
    fn wrap(&self, text: &Text, message: &str, width: i32, pixels: f32) -> std::rc::Rc<[String]> {
        let (scale, face, face_id) = (text.scale(), text.measured_face(), text.measured_face_id());
        let mut remembered = self.0.borrow_mut();
        if let Some(kept) = remembered.as_ref().filter(|kept| {
            kept.width == width
                && kept.pixels == pixels.to_bits()
                && kept.scale == scale
                && kept.face == face
                && kept.face_id == face_id
                && kept.message == message
        }) {
            return kept.lines.clone();
        }
        let lines: std::rc::Rc<[String]> = crate::text::wrap(text, message, width, pixels).into();
        *remembered = Some(Remembered {
            message: message.to_owned(),
            width,
            pixels: pixels.to_bits(),
            scale,
            face,
            face_id,
            lines: lines.clone(),
        });
        lines
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn kept(&self) -> Option<std::rc::Rc<[String]>> {
        self.0.borrow().as_ref().map(|kept| kept.lines.clone())
    }
}

impl std::fmt::Debug for WrapMemory {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("WrapMemory")
    }
}

/// Two specs share a memory only when they name the same one.
impl PartialEq for WrapMemory {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Eq for WrapMemory {}

impl<'a> Spec<'a> {
    pub fn new(title: &'a str, message: &'a str, buttons: &'a [Button<'a>]) -> Self {
        Self {
            title,
            message,
            message_scroll: 0,
            message_scrollbar: false,
            complaint: None,
            note: None,
            page: None,
            steady: 0,
            content: Content::NONE,
            buttons,
            width: standard_width(),
            focused: None,
            memory: None,
            values: false,
        }
    }

    /// Every line of the message is one value to read and copy.
    #[must_use]
    pub const fn of_values(mut self) -> Self {
        self.values = true;
        self
    }

    #[must_use]
    pub const fn focused(mut self, answer: Option<usize>) -> Self {
        self.focused = answer;
        self
    }

    #[must_use]
    pub const fn content(mut self, content: Content) -> Self {
        self.content = content;
        self
    }

    #[must_use]
    pub const fn complaint(mut self, complaint: Option<&'a str>) -> Self {
        self.complaint = complaint;
        self
    }

    #[must_use]
    pub const fn note(mut self, note: Option<&'a str>) -> Self {
        self.note = note;
        self
    }

    #[must_use]
    pub const fn page(mut self, index: usize, count: usize) -> Self {
        self.page = Some(Page { index, count });
        self
    }

    #[must_use]
    pub const fn steady(mut self, lines: usize) -> Self {
        self.steady = lines;
        self
    }

    #[must_use]
    pub const fn width(mut self, width: i32) -> Self {
        self.width = width;
        self
    }

    #[must_use]
    pub const fn remembered(mut self, memory: &'a WrapMemory) -> Self {
        self.memory = Some(memory);
        self
    }

    /// Opt in to pixel scrolling and a reserved scrollbar gutter.
    #[must_use]
    pub const fn scrollable(mut self) -> Self {
        self.message_scrollbar = true;
        self
    }

    /// Set the first line, or the pixel offset for a scrollable message.
    #[must_use]
    pub const fn scrolled(mut self, offset: usize) -> Self {
        self.message_scroll = offset;
        self
    }
}

pub fn standard_width() -> i32 {
    seeddesk_ui::appearance::metric(460)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Panel {
    Outlined {
        radius: i32,
        face: u32,
        edge: u32,
    },
    /// A square panel standing out of the window on two bevels, one inside
    /// the other: the one thing on the screen that has to look as if it is
    /// standing in front of everything else.
    Bevelled {
        face: u32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DialogStyle {
    pub panel: Panel,
    pub scrim: u32,
    pub scrim_alpha: f64,
    pub margin: i32,
    pub padding: i32,
    pub gap: i32,
    pub title_height: i32,
    pub title_size: f32,
    pub title_ink: u32,
    pub text_size: f32,
    pub line_height: i32,
    pub ink: u32,
    pub complaint_ink: u32,
    /// A note's lines and the page readout.
    pub note_ink: u32,
    pub button_row: i32,
    pub button_height: i32,
    pub button_least: i32,
    pub button_padding: i32,
    pub buttons: Buttons,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Buttons {
    Standard,
    Bevelled,
}

impl Buttons {
    #[must_use]
    pub fn style(self, look: Look) -> ButtonStyle {
        match self {
            Self::Standard => ButtonStyle::standard(look),
            Self::Bevelled => ButtonStyle::bevelled(look),
        }
    }
}

impl DialogStyle {
    #[must_use]
    pub fn standard() -> Self {
        Self {
            panel: Panel::Outlined {
                radius: theme::role_dialog_radius(),
                face: theme::role_dialog(),
                edge: theme::role_dialog_edge(),
            },
            scrim: theme::role_scrim(),
            scrim_alpha: theme::role_scrim_alpha(),
            margin: 24,
            padding: theme::role_padding() * 2,
            gap: theme::role_gap(),
            title_height: seeddesk_ui::appearance::metric(26),
            title_size: theme::heading_text_size(),
            title_ink: theme::role_text_strong(),
            text_size: theme::text_size(),
            line_height: theme::text_size().ceil() as i32 + 5,
            ink: theme::role_text(),
            complaint_ink: theme::role_text_error(),
            note_ink: theme::role_text_muted(),
            button_row: seeddesk_ui::appearance::metric(34),
            button_height: theme::button_height(),
            button_least: 84,
            button_padding: 16,
            buttons: Buttons::Standard,
        }
    }

    #[must_use]
    pub fn bevelled() -> Self {
        Self {
            panel: Panel::Bevelled {
                face: theme::role_dialog(),
            },
            padding: theme::bevel_depth() + theme::role_padding() * 2,
            buttons: Buttons::Bevelled,
            ..Self::standard()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placed {
    pub scrim: Rect,
    pub panel: Rect,
    pub title: Rect,
    /// The readout of which page is showing, at the title's far end. Empty
    /// for a question of one page.
    pub page: Rect,
    pub message: Rect,
    pub message_extent: crate::scroll_view::Extent,
    pub message_bar: crate::scrollbar::Scrollbar,
    pub message_first: usize,
    pub message_max_scroll: usize,
    pub message_line_height: usize,
    /// The lines of the message that are shown, already broken to fit, and a
    /// last line saying how to see the rest when they do not all fit.
    pub lines: Vec<(Rect, String)>,
    /// For a message of values, whether each of `lines` begins one rather than carrying on the
    /// one above.
    pub value_starts: Vec<bool>,
    pub note: Rect,
    pub note_lines: Vec<(Rect, String)>,
    pub complaint: Rect,
    pub complaint_lines: Vec<(Rect, String)>,
    pub content: Rect,
    /// One box for every answer, in [`Spec::buttons`]'s order.
    pub buttons: Vec<Rect>,
}

impl Default for Placed {
    fn default() -> Self {
        Self {
            scrim: Rect::EMPTY,
            panel: Rect::EMPTY,
            title: Rect::EMPTY,
            page: Rect::EMPTY,
            message: Rect::EMPTY,
            message_extent: crate::scroll_view::Extent::default(),
            message_bar: crate::scrollbar::Scrollbar::NONE,
            message_first: 0,
            message_max_scroll: 0,
            message_line_height: 1,
            lines: Vec::new(),
            value_starts: Vec::new(),
            note: Rect::EMPTY,
            note_lines: Vec::new(),
            complaint: Rect::EMPTY,
            complaint_lines: Vec::new(),
            content: Rect::EMPTY,
            buttons: Vec::new(),
        }
    }
}

pub const MORE_HINT: &str = "Scroll or use Page Up / Page Down for more";

impl Placed {
    /// Whether a point is on the panel rather than behind it.
    pub fn holds(&self, x: f64, y: f64) -> bool {
        self.panel.holds(x, y)
    }

    pub fn button_at(&self, x: f64, y: f64) -> Option<usize> {
        self.buttons.iter().position(|button| button.holds(x, y))
    }

    /// The same question in a window laid out in buffer pixels, `scale` of
    /// them to the logical pixel.
    #[must_use]
    pub fn scaled(&self, scale: i32) -> Self {
        let scale = scale.max(1);
        let up = |rect: Rect| {
            Rect::new(
                rect.x * scale,
                rect.y * scale,
                rect.width * scale,
                rect.height * scale,
            )
        };
        let lines = |lines: &[(Rect, String)]| {
            lines
                .iter()
                .map(|(rect, line)| (up(*rect), line.clone()))
                .collect()
        };
        Self {
            scrim: up(self.scrim),
            panel: up(self.panel),
            title: up(self.title),
            page: up(self.page),
            message: up(self.message),
            message_extent: self.message_extent,
            message_bar: {
                let mut bar = self.message_bar;
                bar.track = up(bar.track);
                bar.thumb = up(bar.thumb);
                bar
            },
            message_first: self.message_first,
            message_max_scroll: self.message_max_scroll,
            message_line_height: self.message_line_height,
            lines: lines(&self.lines),
            value_starts: self.value_starts.clone(),
            note: up(self.note),
            note_lines: lines(&self.note_lines),
            complaint: up(self.complaint),
            complaint_lines: lines(&self.complaint_lines),
            content: up(self.content),
            buttons: self.buttons.iter().copied().map(up).collect(),
        }
    }

    /// Every box **Point at...** can be asked about, the panel first.
    pub fn areas(&self) -> impl Iterator<Item = Rect> + '_ {
        [
            self.panel,
            self.title,
            self.page,
            self.message,
            self.note,
            self.complaint,
        ]
        .into_iter()
        .filter(|rect| !rect.is_empty())
        .chain(
            [self.message_bar.track, self.message_bar.thumb]
                .into_iter()
                .filter(|r| !self.message_bar.thumb.is_empty() && !r.is_empty()),
        )
        .chain(self.lines.iter().map(|(rect, _)| *rect))
        .chain(self.note_lines.iter().map(|(rect, _)| *rect))
        .chain(self.buttons.iter().copied())
    }
}

fn panel_width(window: Rect, width: i32, style: &DialogStyle) -> i32 {
    width
        .min(window.width - style.margin * 2)
        .max(200.min(window.width))
}

#[must_use]
pub fn content_width(window: Rect, width: i32, style: &DialogStyle) -> i32 {
    panel_width(window, width, style) - style.padding * 2
}

// Rows are planned from the primary end; stored order remains the spec order.
fn answer_rows(
    text: &Text,
    spec: &Spec,
    style: &DialogStyle,
    room: i32,
) -> Vec<Vec<(usize, i32, i32)>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut used = 0;
    for (index, button) in spec.buttons.iter().enumerate().rev() {
        let reserve = button
            .room_for
            .map_or(0, |words| text.measure(words, style.text_size));
        let natural =
            text.measure(button.label, style.text_size).max(reserve) + style.button_padding * 2;
        let width = natural.clamp(style.button_least.min(room), room.max(0));
        let height = if natural > room {
            let mut button_style = style.buttons.style(button.look);
            button_style.label_size = style.text_size;
            let wrap = controls::WrappedLabel {
                top: 4,
                line_height: style.line_height,
                lead: 0,
            };
            let lines = wrap
                .lines(text, button.label, width, &button_style)
                .len()
                .max(button.room_for.map_or(0, |words| {
                    wrap.lines(text, words, width, &button_style).len()
                }));
            style
                .button_height
                .max(lines as i32 * style.line_height + 8)
        } else {
            style.button_height
        };
        if !row.is_empty() && used + style.gap + width > room {
            rows.push(std::mem::take(&mut row));
            used = 0;
        }
        used += if row.is_empty() {
            width
        } else {
            style.gap + width
        };
        row.push((index, width, height));
    }
    if !row.is_empty() {
        rows.push(row);
    }
    rows
}

/// Lays out the dialog clamped to `window`, reserving at least `Spec::steady` lines for note and
/// complaint. When height is tight, buttons keep priority, then `Spec::content`, and `message`
/// takes the remainder and scrolls.
pub fn layout(window: Rect, text: &Text, spec: &Spec, style: &DialogStyle) -> Placed {
    let width = panel_width(window, spec.width, style);
    let text_width = content_width(window, spec.width, style);
    let answer_rows = answer_rows(text, spec, style, text_width);
    let row_height = |row: &Vec<(usize, i32, i32)>| {
        row.iter()
            .map(|(_, _, height)| *height)
            .max()
            .unwrap_or(0)
            .max(style.button_row)
    };
    let answer_height = answer_rows.iter().map(row_height).sum::<i32>()
        + answer_rows.len().saturating_sub(1) as i32 * style.gap;
    let lines: std::rc::Rc<[String]> = if spec.message.is_empty() {
        std::rc::Rc::from([])
    } else {
        let width = (text_width - if spec.message_scrollbar { 16 } else { 0 }).max(1);
        match spec.memory {
            Some(memory) => memory.wrap(text, spec.message, width, style.text_size),
            None => crate::text::wrap(text, spec.message, width, style.text_size).into(),
        }
    };
    let wrapped = |words: Option<&str>| {
        words.map_or_else(Vec::new, |words| {
            crate::text::wrap(text, words, text_width, style.text_size)
        })
    };
    let note_lines = wrapped(spec.note);
    let complaint_lines = wrapped(spec.complaint);
    let count = |lines: &[String]| i32::try_from(lines.len()).unwrap_or(i32::MAX / 2);
    let remarks = (note_lines.len() + complaint_lines.len()).max(spec.steady);
    let remark_height = if remarks == 0 {
        0
    } else {
        i32::try_from(remarks).unwrap_or(i32::MAX / 2) * style.line_height + 4
    };
    let content_band = |height: i32| if height > 0 { height + style.gap } else { 0 };

    let wanted = style.padding * 2
        + style.title_height
        + count(&lines[..]) * style.line_height
        + remark_height
        + content_band(spec.content.most)
        + answer_height
        + style.gap;
    let height = wanted
        .min(window.height - style.margin * 2)
        .max(120.min(window.height));
    let panel = Rect::centred_in(window, width, height);

    let rest = panel.inset(style.padding);
    let (title, rest) = rest.split_top(style.title_height);
    let (title, page) = match spec.page {
        Some(page) => {
            let (title, readout) = title.split_end(
                (text.measure(&page.label(), style.text_size) + style.gap).min(title.width),
            );
            (title, readout)
        }
        None => (title, Rect::EMPTY),
    };
    let (rest, buttons_area) = rest.split_bottom(answer_height);
    let words = count(&lines[..]) * style.line_height + remark_height;
    let content_height = (rest.height - words - style.gap)
        .clamp(
            spec.content.least,
            spec.content.most.max(spec.content.least),
        )
        .min(rest.height)
        .max(0);
    let (rest, content) = if content_height > 0 {
        let (above, band) = rest.split_bottom(content_band(content_height).min(rest.height));
        (above, band.split_top(content_height).0)
    } else {
        (rest, Rect::EMPTY)
    };
    let (rest, remarks) = rest.split_bottom(remark_height.min(rest.height));
    let (note, complaint) = remarks.split_top(count(&note_lines) * style.line_height);
    let placed_note = place_lines(note, note_lines, style.line_height);
    let complaint = Rect {
        height: (count(&complaint_lines) * style.line_height).min(complaint.height),
        ..complaint
    };
    let placed_complaint = place_lines(complaint, complaint_lines, style.line_height);

    let line_height = style.line_height.max(1) as usize;
    let capacity = usize::try_from((rest.height / style.line_height.max(1)).max(1)).unwrap_or(1);
    let scrolling = lines.len() > capacity;
    let capacity = capacity
        .saturating_sub(usize::from(scrolling && !spec.message_scrollbar))
        .max(1);
    let message_max_scroll = lines.len().saturating_sub(capacity);
    let first = (if spec.message_scrollbar {
        spec.message_scroll / line_height
    } else {
        spec.message_scroll
    })
    .min(message_max_scroll);
    let message_extent = crate::scroll_view::Extent::new(
        lines.len().saturating_mul(line_height),
        capacity.saturating_mul(line_height),
    );
    let (message, gutter) = if spec.message_scrollbar {
        rest.split_end(16.min(rest.width))
    } else {
        (rest, Rect::EMPTY)
    };
    let message_bar = if spec.message_scrollbar {
        crate::scroll_view::ScrollView::at(first.saturating_mul(line_height))
            .bar(gutter.inset_xy(3, 0), message_extent)
    } else {
        crate::scrollbar::Scrollbar::NONE
    };
    let mut shown: Vec<String> = lines.iter().skip(first).take(capacity).cloned().collect();
    let value_starts = if spec.values {
        begins_line(spec.message, &lines)
            .into_iter()
            .skip(first)
            .take(capacity)
            .collect()
    } else {
        Vec::new()
    };
    if scrolling && !spec.message_scrollbar {
        shown.push(crate::localization::text(MORE_HINT).to_owned());
    }
    let placed_lines = place_lines(message, shown, style.line_height);

    let mut buttons = vec![Rect::EMPTY; spec.buttons.len()];
    let mut bottom = buttons_area.bottom();
    for row in &answer_rows {
        let row_height = row_height(row);
        let top = bottom - row_height;
        let mut right = buttons_area.right();
        for &(index, width, height) in row {
            let rect = Rect::new(
                right - width,
                top + (row_height - height) / 2,
                width,
                height,
            );
            buttons[index] = rect.directed_in(buttons_area);
            right = rect.x - style.gap;
        }
        bottom = top - style.gap;
    }

    Placed {
        scrim: window,
        panel,
        title,
        page,
        message,
        message_extent,
        message_bar,
        message_first: first,
        message_max_scroll,
        message_line_height: line_height,
        lines: placed_lines,
        value_starts,
        note,
        note_lines: placed_note,
        complaint,
        complaint_lines: placed_complaint,
        content,
        buttons,
    }
}

/// Whether each row `source` was wrapped into begins one of its lines.
fn begins_line(source: &str, rows: &[String]) -> Vec<bool> {
    let mut cursor = 0;
    rows.iter()
        .enumerate()
        .map(|(index, row)| {
            let Some(gap) = source[cursor..].find(row.as_str()) else {
                return true;
            };
            // An empty row is found where the last one ended, in front of its own break.
            let begins =
                index == 0 || row.is_empty() || source[cursor..cursor + gap].contains('\n');
            cursor += gap + row.len();
            if row.is_empty() && index > 0 {
                let rest = &source[cursor..];
                cursor += rest.find('\n').map_or(rest.len(), |at| at + 1);
            }
            begins
        })
        .collect()
}

fn place_lines(area: Rect, lines: Vec<String>, line_height: i32) -> Vec<(Rect, String)> {
    let mut rest = area;
    lines
        .into_iter()
        .map(|line| {
            let (row, below) = rest.split_top(line_height);
            rest = below;
            (row, line)
        })
        .collect()
}

pub const DIALOG_DRAW: WidgetSource = widget_source!(Draw);

pub const DIALOG_DEFINITION: WidgetSource = widget_source!(Definition);

/// The question: the wash over the window, the panel, its words, and each
/// answer in the state `state` gives it. The window draws its own controls
/// into [`Placed::content`] afterwards.
pub fn paint(
    canvas: &mut Canvas,
    text: &Text,
    placed: &Placed,
    spec: &Spec,
    style: &DialogStyle,
    state: impl Fn(usize) -> ButtonState,
) {
    canvas.fill_blended(placed.scrim, style.scrim, style.scrim_alpha);
    // The question stands over the whole window: a press on the wash is the
    // question's, never a selection of the words dimmed under it.
    canvas.cover(placed.scrim);
    paint_panel(canvas, placed.panel, style);
    text.heading().draw_in(
        canvas,
        placed.title,
        Align::Start,
        spec.title,
        style.title_size,
        style.title_ink,
    );
    if let Some(page) = spec.page {
        text.draw_in(
            canvas,
            placed.page,
            Align::End,
            &page.label(),
            style.text_size,
            style.note_ink,
        );
    }
    placed
        .message_bar
        .paint(canvas, crate::scrollbar::Look::STANDARD);
    let mut value = None;
    for (index, (rect, line)) in placed.lines.iter().enumerate() {
        if placed.value_starts.get(index) == Some(&true) || index == 0 && spec.values {
            // The one before ends first: scopes give back what stood when they began.
            drop(value.take());
            value = Some(crate::shown_text::value());
        }
        text.draw_in(
            canvas,
            *rect,
            Align::Start,
            line,
            style.text_size,
            style.ink,
        );
    }
    drop(value);
    for (rect, line) in &placed.note_lines {
        text.draw_in(
            canvas,
            *rect,
            Align::Start,
            line,
            style.text_size,
            style.note_ink,
        );
    }
    for (rect, line) in &placed.complaint_lines {
        text.draw_in(
            canvas,
            *rect,
            Align::Start,
            line,
            style.text_size,
            style.complaint_ink,
        );
    }
    for (index, (rect, button)) in placed.buttons.iter().zip(spec.buttons).enumerate() {
        let mut button_style = style
            .buttons
            .style(button.look)
            .focused(spec.focused == Some(index));
        button_style.label_size = style.text_size;
        if text.measure(button.label, style.text_size) + style.button_padding * 2 > rect.width {
            let lines = controls::WrappedLabel {
                top: 0,
                line_height: style.line_height,
                lead: 0,
            }
            .lines(text, button.label, rect.width, &button_style)
            .len() as i32;
            controls::wrapped_button(
                canvas,
                text,
                *rect,
                button.label,
                &button_style,
                state(index),
                controls::WrappedLabel {
                    top: ((rect.height - lines * style.line_height) / 2).max(0),
                    line_height: style.line_height,
                    lead: 0,
                },
            );
        } else {
            controls::button(
                canvas,
                text,
                *rect,
                button.label,
                &button_style,
                state(index),
            );
        }
    }
}

pub fn paint_panel(canvas: &mut Canvas, panel: Rect, style: &DialogStyle) {
    canvas.cover(panel);
    let look = match style.panel {
        Panel::Outlined { radius, face, edge } => looks::widget()
            .rest(looks::colour(face))
            .edge(1, looks::colour(edge))
            .corners(looks::rounded(radius)),
        Panel::Bevelled { face } => {
            looks::bevelled(looks::widget().rest(looks::colour(face)), theme::bevel())
        }
    };
    looks::paint(canvas, 1.0, |canvas, theme| {
        skin::dialog(canvas, theme, looks::area(panel), &look);
    });
}

/// Populates the accessibility/Point-at hierarchy for dialog chrome; returns `false` when the point
/// lands in custom `content` for the caller to inspect. `sources` locates dialog construction while
/// `button_sources` locates button handlers.
pub fn inspect(
    hierarchy: &mut Hierarchy,
    placed: &Placed,
    spec: &Spec,
    x: f64,
    y: f64,
    sources: &[WidgetSource],
    button_sources: &[WidgetSource],
) -> bool {
    if !placed.holds(x, y) {
        hierarchy.push_rect(
            crate::localization::text("Behind the dialog"),
            "overlay",
            false,
            placed.scrim,
            sources,
        );
        return true;
    }
    hierarchy.push_rect(spec.title, "dialog", false, placed.panel, sources);
    if let Some(index) = placed.button_at(x, y) {
        if let Some(button) = spec.buttons.get(index) {
            hierarchy.push_rect(
                button.label,
                "button",
                button.enabled,
                placed.buttons[index],
                button_sources,
            );
        }
        return true;
    }
    if !placed.message_bar.thumb.is_empty() && placed.message_bar.track.holds(x, y) {
        hierarchy.push_rect(
            crate::localization::text("Message scrollbar"),
            "scrollbar",
            true,
            placed.message_bar.track,
            sources,
        );
        if placed.message_bar.thumb.holds(x, y) {
            hierarchy.push_rect(
                crate::localization::text("Message scroll thumb"),
                "scrollbar-thumb",
                true,
                placed.message_bar.thumb,
                sources,
            );
        }
        return true;
    }
    if placed.content.holds(x, y) {
        return false;
    }
    if placed.title.holds(x, y) {
        hierarchy.push_rect(spec.title, "heading", false, placed.title, sources);
        return true;
    }
    if let Some(page) = spec.page.filter(|_| placed.page.holds(x, y)) {
        hierarchy.push_rect(page.label(), "text", false, placed.page, sources);
        return true;
    }
    if let Some(complaint) = spec.complaint.filter(|_| placed.complaint.holds(x, y)) {
        // The rendered paragraph remains one readable slot as wrapping changes.
        hierarchy.push_rect(complaint, "text", false, placed.complaint, sources);
        return true;
    }
    for (rect, line) in &placed.note_lines {
        if rect.holds(x, y) && !line.is_empty() {
            hierarchy.push_rect(line.clone(), "status", false, *rect, sources);
            return true;
        }
    }
    for (rect, line) in placed.lines.iter().chain(&placed.complaint_lines) {
        if rect.holds(x, y) && !line.is_empty() {
            hierarchy.push_rect(line.clone(), "text", false, *rect, sources);
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    #[test]
    fn device_preference_answers_wrap_from_the_primary_end_inside_the_panel() {
        let text = Text::new().unwrap();
        let answers = [
            Button::plain("Close"),
            Button::plain("Open Windows Automatically"),
            Button::primary("Stop Mounting Automatically"),
        ];
        for mut style in [DialogStyle::standard(), DialogStyle::bevelled()] {
            for size in [style.text_size, style.text_size * 1.3] {
                style.text_size = size;
                let spec = Spec::new(
                    "Device preferences",
                    "When this drive is connected",
                    &answers,
                )
                .content(Content::exactly(20));
                let placed = layout(Rect::new(0, 0, 480, 320), &text, &spec, &style);
                let inside = placed.panel.inset(style.padding);
                for (index, answer) in placed.buttons.iter().enumerate() {
                    assert_eq!(answer.intersect(inside), *answer);
                    assert!(answer.intersect(placed.title).is_empty());
                    assert!(answer.intersect(placed.message).is_empty());
                    assert!(answer.intersect(placed.content).is_empty());
                    assert_eq!(
                        placed.button_at(
                            f64::from(answer.x + answer.width / 2),
                            f64::from(answer.y + answer.height / 2)
                        ),
                        Some(index)
                    );
                    for other in placed.buttons.iter().skip(index + 1) {
                        assert!(answer.intersect(*other).is_empty());
                    }
                }
                assert_eq!(placed.buttons.last().unwrap().right(), inside.right());
                assert!(placed.buttons[0].y < placed.buttons[2].y);
            }
        }
    }

    use super::{
        inspect, layout, paint, Button, Content, DialogStyle, Page, Placed, Spec, WrapMemory,
        MORE_HINT,
    };
    use crate::canvas::Canvas;
    use crate::geom::Rect;
    use crate::text::Text;
    use crate::theme;
    use crate::widget::Hierarchy;
    use seeddesk_ui::ButtonState;

    #[test]
    fn each_line_of_values_is_copied_whole_however_it_wraps() {
        let source = "Name: a\u{3000}\n\nPath: /one/two three/four\nEnd: é";
        let rows = ["Name: a", "", "Path: /one/two", "three/four", "End: é"].map(String::from);
        assert_eq!(
            super::begins_line(source, &rows),
            [true, true, true, false, true]
        );

        let text = Text::new().unwrap();
        let style = DialogStyle::standard();
        let long = format!("Path: {}", "folder/".repeat(40));
        let message = format!("Name: plain\n{long}");
        let spec = Spec::new("Properties", &message, &ANSWERS)
            .scrollable()
            .of_values();
        let placed = layout(WINDOW, &text, &spec, &style);
        assert!(placed.lines.len() > 2, "the path wraps");
        let mut bytes = vec![0; (WINDOW.width * WINDOW.height * 4) as usize];
        let ((), shown) =
            crate::shown_text::recording(Vec::new(), (1, (WINDOW.width, WINDOW.height)), || {
                let mut canvas = Canvas::new(&mut bytes, WINDOW.width, WINDOW.height, 1);
                paint(&mut canvas, &text, &placed, &spec, &style, |_| {
                    ButtonState::Idle
                });
            });
        let copied = |index: usize| {
            let row = placed.lines[index].0;
            shown.control_text_at(row.x as f32 + 4.0, row.centre_y() as f32)
        };
        assert_eq!(copied(0).as_deref(), Some("Name: plain"));
        for row in 1..placed.lines.len() {
            assert_eq!(copied(row).as_deref(), Some(long.as_str()));
        }
    }

    const WINDOW: Rect = Rect::new(0, 0, 900, 640);
    const ANSWERS: [Button<'static>; 3] = [
        Button::plain("Cancel"),
        Button::plain("Don't save"),
        Button::primary("Save"),
    ];

    fn text() -> Text {
        Text::new().expect("the compiled-in font parses")
    }

    fn spec() -> Spec<'static> {
        Spec::new("Save changes?", "The document has changes.", &ANSWERS)
    }

    #[test]
    fn answers_that_fit_keep_the_original_single_row_rectangles() {
        let text = text();
        let spec = spec();
        let style = DialogStyle::standard();
        let placed = layout(WINDOW, &text, &spec, &style);
        let inner = placed.panel.inset(style.padding);
        let top = inner.bottom() - style.button_row + (style.button_row - style.button_height) / 2;
        let mut right = inner.right();
        for (index, button) in spec.buttons.iter().enumerate().rev() {
            let words = button
                .room_for
                .map_or(0, |s| text.measure(s, style.text_size));
            let width = (text.measure(button.label, style.text_size).max(words)
                + 2 * style.button_padding)
                .max(style.button_least);
            assert_eq!(
                placed.buttons[index],
                Rect::new(right - width, top, width, style.button_height)
            );
            right -= width + style.gap;
        }
    }

    #[test]
    fn a_question_stands_in_the_middle_with_its_answers_along_the_bottom_right() {
        let style = DialogStyle::standard();
        let placed = layout(WINDOW, &text(), &spec(), &style);
        assert_eq!(placed.scrim, WINDOW);
        assert_eq!(placed.panel.centre_x(), WINDOW.centre_x());
        assert_eq!(placed.panel.centre_y(), WINDOW.centre_y());
        assert_eq!(placed.buttons.len(), 3);
        let inner = placed.panel.inset(style.padding);
        assert_eq!(
            placed.buttons[2].right(),
            inner.right(),
            "Enter's on the right"
        );
        for pair in placed.buttons.windows(2) {
            assert_eq!(pair[0].right() + style.gap, pair[1].x, "in order");
        }
        assert!(placed
            .buttons
            .iter()
            .all(|button| button.bottom() <= inner.bottom()));
        assert!(placed.content.is_empty(), "nothing of the window's own");
        assert_eq!(placed.lines.len(), 1);
        assert!(placed.title.bottom() <= placed.lines[0].0.y);
    }

    #[test]
    fn a_right_to_left_question_mirrors_its_answers() {
        use crate::regional::{with_layout_direction, LayoutDirection::RightToLeft};
        let style = DialogStyle::standard();
        let ltr = layout(WINDOW, &text(), &spec(), &style);
        let rtl = with_layout_direction(RightToLeft, || layout(WINDOW, &text(), &spec(), &style));
        let inner = rtl.panel.inset(style.padding);
        assert_eq!(rtl.panel, ltr.panel);
        assert_eq!(rtl.buttons[2].x, inner.x, "Enter's on the left");
        for (mirrored, placed) in rtl.buttons.iter().zip(&ltr.buttons) {
            assert_eq!(*mirrored, placed.mirrored_in(inner));
            let (x, y) = mirrored.middle();
            assert_eq!(
                rtl.button_at(x, y),
                ltr.button_at(placed.middle().0, placed.middle().1)
            );
        }
    }

    #[test]
    fn an_answer_is_as_wide_as_its_words_and_never_narrower_than_the_rest() {
        let style = DialogStyle::standard();
        let long = [Button::primary("Replace every one of the files")];
        let short = [Button::primary("OK")];
        let text = text();
        let wide = layout(WINDOW, &text, &Spec::new("Replace?", "", &long), &style);
        let narrow = layout(WINDOW, &text, &Spec::new("Replace?", "", &short), &style);
        assert_eq!(narrow.buttons[0].width, style.button_least);
        assert!(wide.buttons[0].width > narrow.buttons[0].width);
        let roomy = [Button::primary("OK").room_for("Replace every one of the files")];
        let roomy = layout(WINDOW, &text, &Spec::new("Replace?", "", &roomy), &style);
        assert_eq!(
            roomy.buttons[0], wide.buttons[0],
            "an answer keeps the room for the longer words it can change to"
        );
    }

    #[test]
    fn the_windows_own_controls_take_what_the_window_leaves_within_their_bounds() {
        let style = DialogStyle::standard();
        let text = text();
        let roomy = layout(
            WINDOW,
            &text,
            &spec().content(Content::between(100, 300)),
            &style,
        );
        assert_eq!(roomy.content.height, 300);
        let short_window = Rect::new(0, 0, 900, 360);
        let short = layout(
            short_window,
            &text,
            &spec().content(Content::between(100, 300)),
            &style,
        );
        assert!((100..300).contains(&short.content.height));
        assert!(short.content.bottom() <= short.buttons[0].y);
        assert!(short.lines.last().expect("a line").0.bottom() <= short.content.y);
        let exact = layout(WINDOW, &text, &spec().content(Content::exactly(30)), &style);
        assert_eq!(exact.content.height, 30);
        assert_eq!(exact.content.width, exact.panel.width - style.padding * 2);
        assert_eq!(
            exact.content.width,
            super::content_width(WINDOW, spec().width, &style)
        );
    }

    #[test]
    fn a_message_too_long_for_its_window_scrolls_and_the_answers_stay() {
        let style = DialogStyle::standard();
        let long = "A line that says something. ".repeat(80);
        let window = Rect::new(0, 0, 600, 300);
        let spec = Spec::new("Delete?", &long, &ANSWERS);
        let text = text();
        let placed = layout(window, &text, &spec, &style);
        assert!(window.intersect(placed.panel) == placed.panel);
        assert!(placed
            .buttons
            .iter()
            .all(|button| button.bottom() <= placed.panel.bottom()));
        assert_eq!(placed.lines.last().expect("a hint").1, MORE_HINT);
        let scrolled = layout(window, &text, &spec.scrolled(3), &style);
        assert_ne!(scrolled.lines[0].1, placed.lines[0].1);
        let far = layout(window, &text, &spec.scrolled(10_000), &style);
        assert!(
            !far.lines[0].1.is_empty(),
            "scrolling stops at the last page"
        );
    }

    #[test]
    fn a_remembered_message_is_wrapped_once_until_its_width_or_words_change() {
        let style = DialogStyle::standard();
        let long = "A line that says something. ".repeat(80);
        let window = Rect::new(0, 0, 600, 300);
        let text = text();
        let memory = WrapMemory::default();
        let remembered = |message: &str, window: Rect| {
            let spec = Spec::new("Delete?", message, &ANSWERS)
                .scrollable()
                .remembered(&memory);
            layout(window, &text, &spec, &style)
        };
        let kept = |memory: &WrapMemory| memory.kept().unwrap();
        let first = remembered(&long, window);
        assert_eq!(
            first,
            layout(
                window,
                &text,
                &Spec::new("Delete?", &long, &ANSWERS).scrollable(),
                &style
            ),
            "remembering changes nothing a layout places"
        );
        let lines = kept(&memory);
        assert_eq!(remembered(&long, window), first);
        assert!(
            std::rc::Rc::ptr_eq(&lines, &kept(&memory)),
            "the same message at the same width is not wrapped again"
        );
        remembered(&long, Rect::new(0, 0, 500, 300));
        assert!(!std::rc::Rc::ptr_eq(&lines, &kept(&memory)));
        let lines = kept(&memory);
        remembered("Another message.", Rect::new(0, 0, 500, 300));
        assert_eq!(&*kept(&memory), ["Another message.".to_owned()]);
        assert!(!std::rc::Rc::ptr_eq(&lines, &kept(&memory)));
    }

    #[test]
    fn a_complaint_stands_between_the_message_and_the_windows_controls() {
        let style = DialogStyle::standard();
        let placed = layout(
            WINDOW,
            &text(),
            &spec()
                .complaint(Some("That name is taken."))
                .content(Content::exactly(30)),
            &style,
        );
        assert_eq!(placed.complaint_lines.len(), 1);
        assert!(placed.lines[0].0.bottom() <= placed.complaint.y);
        assert!(placed.complaint.bottom() <= placed.content.y);
    }

    #[test]
    fn a_painted_question_dims_the_window_and_answers_in_the_shared_looks() {
        let style = DialogStyle::standard();
        let text = text();
        let spec = spec();
        let placed = layout(WINDOW, &text, &spec, &style);
        let mut bytes = vec![0xff; 900 * 640 * 4];
        let mut canvas = Canvas::new(&mut bytes, 900, 640, 1);
        canvas.clear(0xff_ffffff);
        paint(&mut canvas, &text, &placed, &spec, &style, |index| {
            if index == 0 {
                ButtonState::Hovered
            } else {
                ButtonState::Idle
            }
        });
        let corner = canvas.pixel(2, 2);
        assert!(
            corner != 0xff_ffffff && corner >> 24 == 0xff,
            "the window is dimmed"
        );
        assert_eq!(
            canvas.pixel(placed.panel.x + 4, placed.panel.centre_y()),
            theme::role_dialog()
        );
        let save = placed.buttons[2];
        assert_eq!(
            canvas.pixel(save.x + 3, save.y + 3),
            theme::button_primary(),
            "Enter's answer wears the primary face"
        );
        assert_ne!(
            canvas.pixel(save.x, save.centre_y()),
            theme::field_edge_focused(),
            "and only an answer with the keys wears the focus colour"
        );
        paint(
            &mut canvas,
            &text,
            &placed,
            &spec.focused(Some(2)),
            &style,
            |_| ButtonState::Idle,
        );
        assert_eq!(
            canvas.pixel(save.x, save.centre_y()),
            theme::field_edge_focused()
        );
        crate::frame_png::keep(&bytes, 900, 640, 1);
    }

    #[test]
    fn a_bevelled_question_is_square_and_still_stands_in_the_middle() {
        let style = DialogStyle::bevelled();
        let placed = layout(WINDOW, &text(), &spec(), &style);
        assert_eq!(placed.panel.centre_x(), WINDOW.centre_x());
        let mut bytes = vec![0; 900 * 640 * 4];
        let mut canvas = Canvas::new(&mut bytes, 900, 640, 1);
        paint(&mut canvas, &text(), &placed, &spec(), &style, |_| {
            ButtonState::Idle
        });
        assert_eq!(
            canvas.pixel(placed.panel.x, placed.panel.y),
            theme::role_bevel_light(),
            "lit from the top left, square to its corner"
        );
    }

    #[test]
    fn point_at_answers_the_wash_the_question_and_its_answers() {
        let style = DialogStyle::standard();
        let spec = spec().content(Content::exactly(30));
        let placed = layout(WINDOW, &text(), &spec, &style);
        let answer = |x: f64, y: f64| {
            let mut hierarchy = Hierarchy::new();
            let whole = inspect(
                &mut hierarchy,
                &placed,
                &spec,
                x,
                y,
                &[super::DIALOG_DRAW],
                &[super::DIALOG_DRAW],
            );
            let nodes = hierarchy
                .finish(x, y)
                .map(|payload| {
                    payload
                        .nodes
                        .iter()
                        .map(|node| (node.label.clone(), node.role))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            (whole, nodes)
        };
        let (whole, nodes) = answer(2.0, 2.0);
        assert!(whole);
        assert_eq!(nodes[0].1, "overlay");
        let save = placed.buttons[2];
        let (whole, nodes) = answer(f64::from(save.centre_x()), f64::from(save.centre_y()));
        assert!(whole);
        assert_eq!(nodes[1], ("Save".to_owned(), "button"));
        let content = placed.content;
        let (whole, nodes) = answer(f64::from(content.centre_x()), f64::from(content.centre_y()));
        assert!(
            !whole,
            "the window's own controls are the window's to answer"
        );
        assert_eq!(nodes, vec![("Save changes?".to_owned(), "dialog")]);
    }

    fn pointed_at(placed: &Placed, spec: &Spec, x: f64, y: f64) -> Vec<(String, &'static str)> {
        let mut hierarchy = Hierarchy::new();
        inspect(
            &mut hierarchy,
            placed,
            spec,
            x,
            y,
            &[super::DIALOG_DRAW],
            &[super::DIALOG_DRAW],
        );
        hierarchy
            .finish(x, y)
            .map(|payload| {
                payload
                    .nodes
                    .iter()
                    .map(|node| (node.label.clone(), node.role))
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn a_wrapped_complaint_is_inspected_as_one_bounded_logical_text_slot() {
        let complaint = "This filesystem cannot safely move or rename without replacing another name. Nothing was changed. Copy the item instead, then choose what to keep.";
        for width in [320, 480] {
            let mut spec = spec()
                .complaint(Some(complaint))
                .content(Content::exactly(30));
            spec.width = width;
            let placed = layout(WINDOW, &text(), &spec, &DialogStyle::standard());
            assert!(placed.complaint_lines.len() > 1);
            let expected = crate::widget::label_of(complaint);
            for (line, _) in &placed.complaint_lines {
                let nodes = pointed_at(
                    &placed,
                    &spec,
                    f64::from(line.centre_x()),
                    f64::from(line.centre_y()),
                );
                assert_eq!(nodes.last(), Some(&(expected.clone(), "text")));
            }
        }
    }

    #[test]
    fn a_question_asked_page_by_page_reads_out_its_page_beside_its_title() {
        let style = DialogStyle::standard();
        let text = text();
        let spec = spec().page(1, 3);
        let placed = layout(WINDOW, &text, &spec, &style);
        let alone = layout(WINDOW, &text, &self::spec(), &style);
        assert_eq!(Page { index: 1, count: 3 }.label(), "Step 2 of 3");
        assert!(
            alone.page.is_empty(),
            "a question of one page reads out none"
        );
        assert_eq!(placed.page.right(), alone.title.right(), "at the far end");
        assert_eq!(placed.title.right(), placed.page.x, "the title gives way");
        assert_eq!(placed.page.y, placed.title.y);
        let (x, y) = placed.page.middle();
        assert_eq!(
            pointed_at(&placed, &spec, x, y)[1],
            ("Step 2 of 3".to_owned(), "text")
        );
        let mut bytes = vec![0; 900 * 640 * 4];
        let mut canvas = Canvas::new(&mut bytes, 900, 640, 1);
        canvas.clear(0xff_000000);
        paint(&mut canvas, &text, &placed, &spec, &style, |_| {
            ButtonState::Idle
        });
        let face = canvas.pixel(placed.page.x + 1, placed.page.y + 1);
        assert!(
            (placed.page.x..placed.page.right()).any(|x| {
                (placed.page.y..placed.page.bottom()).any(|y| canvas.pixel(x, y) != face)
            }),
            "the readout is painted"
        );
    }

    #[test]
    fn a_note_says_how_the_work_goes_above_a_complaint_in_the_quieter_ink() {
        let style = DialogStyle::standard();
        let text = text();
        let spec = spec()
            .note(Some("Connecting…"))
            .complaint(Some("That did not work."))
            .content(Content::exactly(30));
        let placed = layout(WINDOW, &text, &spec, &style);
        assert_eq!(placed.note_lines.len(), 1);
        assert_eq!(placed.note_lines[0].1, "Connecting…");
        assert!(placed.lines[0].0.bottom() <= placed.note.y);
        assert!(
            placed.note.bottom() <= placed.complaint.y,
            "above the complaint"
        );
        assert!(placed.complaint.bottom() <= placed.content.y);
        let (x, y) = placed.note_lines[0].0.middle();
        assert_eq!(
            pointed_at(&placed, &spec, x, y)[1],
            ("Connecting…".to_owned(), "status")
        );
        let mut bytes = vec![0; 900 * 640 * 4];
        let mut canvas = Canvas::new(&mut bytes, 900, 640, 1);
        paint(&mut canvas, &text, &placed, &spec, &style, |_| {
            ButtonState::Idle
        });
        let inks = |rect: crate::geom::Rect| {
            let mut inks = std::collections::BTreeSet::new();
            for x in rect.x..rect.right() {
                for y in rect.y..rect.bottom() {
                    inks.insert(canvas.pixel(x, y));
                }
            }
            inks
        };
        assert!(inks(placed.note).contains(&theme::role_text_muted()));
        assert!(inks(placed.complaint_lines[0].0).contains(&theme::role_text_error()));
        assert!(!inks(placed.note).contains(&theme::role_text_error()));
        crate::frame_png::keep(&bytes, 900, 640, 1);
    }

    #[test]
    fn a_steady_question_keeps_its_size_and_its_answers_whatever_its_note_says() {
        let style = DialogStyle::standard();
        let text = text();
        let long = "Saving the profile and asking the network manager to connect, \
                    which can take a little while."
            .repeat(2);
        let asked = |note: Option<&str>, complaint: Option<&str>| {
            layout(
                WINDOW,
                &text,
                &spec()
                    .page(0, 3)
                    .steady(3)
                    .note(note)
                    .complaint(complaint)
                    .content(Content::exactly(120)),
                &style,
            )
        };
        let quiet = asked(None, None);
        for placed in [
            asked(Some("Connecting…"), None),
            asked(None, Some("That did not work.")),
            asked(Some(&long), None),
        ] {
            assert!(placed.note_lines.len() + placed.complaint_lines.len() <= 3);
            assert_eq!(placed.panel, quiet.panel);
            assert_eq!(placed.buttons, quiet.buttons);
            assert_eq!(placed.content, quiet.content);
        }
        let unsteady = layout(
            WINDOW,
            &text,
            &spec().complaint(Some("That did not work.")),
            &style,
        );
        assert_ne!(
            unsteady.panel,
            layout(WINDOW, &text, &spec(), &style).panel,
            "without it, a complaint makes room for itself"
        );
    }

    #[test]
    fn a_question_in_buffer_pixels_is_every_box_multiplied_out() {
        let placed = layout(WINDOW, &text(), &spec(), &DialogStyle::standard());
        let doubled = placed.scaled(2);
        assert_eq!(doubled.panel.x, placed.panel.x * 2);
        assert_eq!(doubled.buttons[1].width, placed.buttons[1].width * 2);
        assert_eq!(doubled.lines[0].1, placed.lines[0].1);
        assert_eq!(Placed::default().button_at(0.0, 0.0), None);
    }
}
