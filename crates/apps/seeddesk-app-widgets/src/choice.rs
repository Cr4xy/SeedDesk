//! Single-choice control rendered as a joined segmented row (2-4 short options) or a radio group
//! (longer/many options); use `crate::switch` for on/off and `ButtonStyle::choice` for toolbars.
//! Arrows clamp, Space wraps, and callers own the chosen state.

use seeddesk_app_ui::ButtonPalette;
use seeddesk_ui::{hover_tint_argb, ButtonState};

use seeddesk_ui::appearance::skin;

use crate::canvas::Canvas;
use crate::controls;
use crate::geom::Rect;
use crate::keys::Key;
use crate::looks;
use crate::text::{Align, Text};
use crate::theme;
use crate::widget::{WidgetInteractionState, WidgetSource};
use crate::widget_source;

pub const DRAW: WidgetSource = widget_source!(Draw);

pub const ROLE: &str = "radio_button";

pub const GROUP_ROLE: &str = "radio_group";

fn accent() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| t.palette.widgets.choice_accent.argb())
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SegmentedStyle {
    pub plain: ButtonPalette,
    pub chosen: ButtonPalette,
    pub edge: u32,
    pub divider: u32,
    pub radius: i32,
    pub edge_width: i32,
    pub label: u32,
    pub chosen_label: u32,
    pub label_disabled: u32,
    pub label_size: f32,
    pub label_inset: i32,
}

impl SegmentedStyle {
    /// Standard segmented style; the chosen segment uses the same primary face as
    /// `ButtonStyle::choice` so segmented rows match adjacent choice buttons.
    #[must_use]
    pub fn standard() -> Self {
        Self {
            plain: ButtonPalette::new(
                theme::role_button_idle(),
                theme::button_pressed(),
                theme::role_button_disabled(),
            ),
            chosen: ButtonPalette::new(
                theme::button_primary(),
                theme::button_primary_pressed(),
                theme::role_button_disabled(),
            ),
            edge: theme::role_button_edge(),
            divider: theme::role_button_edge(),
            radius: theme::role_radius(),
            edge_width: 1,
            label: theme::role_text(),
            chosen_label: theme::role_text_strong(),
            label_disabled: theme::role_text_muted(),
            label_size: theme::text_size(),
            label_inset: theme::role_padding(),
        }
    }

    #[must_use]
    pub fn focused(mut self, focused: bool) -> Self {
        if focused {
            let focus = theme::field_edge_focused();
            self.edge_width = controls::focus_width(self.edge_width, self.edge, focus);
            self.edge = focus;
        }
        self
    }

    #[must_use]
    pub fn scaled(self, scale: i32) -> Self {
        let scale = scale.max(1);
        Self {
            radius: self.radius * scale,
            edge_width: self.edge_width * scale,
            label_size: self.label_size * scale as f32,
            label_inset: self.label_inset * scale,
            ..self
        }
    }

    /// Ink colour for a segment's label or custom mark, ensuring custom marks dim and highlight
    /// identically to text.
    #[must_use]
    pub fn ink(&self, chosen: bool, state: ButtonState) -> u32 {
        if state == ButtonState::Disabled {
            self.label_disabled
        } else if chosen {
            self.chosen_label
        } else {
            self.label
        }
    }
}

/// Places `count` equal-width segments across `area`, giving any remainder pixels (+1px each) to
/// the first segments; starts at the left in LTR and right in RTL.
#[must_use]
pub fn segments(area: Rect, count: usize) -> Vec<Rect> {
    let Ok(parts) = i32::try_from(count) else {
        return Vec::new();
    };
    if parts == 0 {
        return Vec::new();
    }
    let width = area.width.max(0);
    let (base, extra) = (width / parts, width % parts);
    let mut x = area.x;
    (0..parts)
        .map(|index| {
            let wide = base + i32::from(index < extra);
            let segment = Rect::new(x, area.y, wide, area.height);
            x += wide;
            segment.directed_in(area)
        })
        .collect()
}

/// Places `count` segments in rows of at most `columns` across `area`; each row uses `segments` so
/// a partial last row still spans the full width.
#[must_use]
pub fn segment_grid(area: Rect, count: usize, columns: usize) -> Vec<Rect> {
    let columns = columns.max(1);
    let Ok(lines) = i32::try_from(count.div_ceil(columns)) else {
        return Vec::new();
    };
    if lines == 0 {
        return Vec::new();
    }
    let height = area.height.max(0);
    let (base, extra) = (height / lines, height % lines);
    let mut y = area.y;
    let mut placed = Vec::with_capacity(count);
    for (line, first) in (0..count).step_by(columns).enumerate() {
        let tall = base + i32::from(i32::try_from(line).unwrap_or(i32::MAX) < extra);
        placed.extend(segments(
            Rect::new(area.x, y, area.width, tall),
            (count - first).min(columns),
        ));
        y += tall;
    }
    placed
}

/// Total width of a segmented row when every segment is sized equally to the widest label.
#[must_use]
pub fn segmented_width(text: &Text, labels: &[&str], style: &SegmentedStyle) -> i32 {
    let widest = labels
        .iter()
        .map(|label| text.measure(label, style.label_size))
        .max()
        .unwrap_or(0);
    (widest + style.label_inset * 2) * i32::try_from(labels.len()).unwrap_or(0)
}

pub fn segmented(
    canvas: &mut Canvas,
    text: &Text,
    area: Rect,
    labels: &[&str],
    chosen: Option<usize>,
    state: impl Fn(usize) -> ButtonState,
    style: &SegmentedStyle,
) {
    segmented_in(
        canvas,
        text,
        area,
        &segments(area, labels.len()),
        labels,
        chosen,
        state,
        style,
    );
}

/// A segmented box of `labels` filling `area`, each answer standing where
/// `answers` places it — [`segments`] for one line, [`segment_grid`] for
/// several.
#[allow(clippy::too_many_arguments)]
pub fn segmented_in(
    canvas: &mut Canvas,
    text: &Text,
    area: Rect,
    answers: &[Rect],
    labels: &[&str],
    chosen: Option<usize>,
    state: impl Fn(usize) -> ButtonState,
    style: &SegmentedStyle,
) {
    segmented_with(
        canvas,
        area,
        &answers[..answers.len().min(labels.len())],
        chosen,
        state,
        style,
        |canvas, index, inside, ink| {
            text.draw_in(
                canvas,
                inside,
                Align::Centre,
                labels[index],
                style.label_size,
                ink,
            );
        },
    );
}

/// Draws a segmented box with caller-rendered segment contents; `content` receives each segment's
/// index, inner text-centring rect, and ink colour.
pub fn segmented_with(
    canvas: &mut Canvas,
    area: Rect,
    answers: &[Rect],
    chosen: Option<usize>,
    state: impl Fn(usize) -> ButtonState,
    style: &SegmentedStyle,
    mut content: impl FnMut(&mut Canvas, usize, Rect, u32),
) {
    let _control = canvas.control_area(area);
    if area.is_empty() || answers.is_empty() {
        return;
    }
    let resting = style.plain.face(ButtonState::Idle);
    let box_in = |face: u32| {
        looks::widget()
            .rest(looks::colour(face))
            .edge(style.edge_width, looks::colour(style.edge))
            .corners(looks::rounded(style.radius))
    };
    let face_box = |canvas: &mut Canvas, face: u32| {
        looks::paint(canvas, 1.0, |canvas, theme| {
            let look = box_in(face);
            let state = skin::State::REST.focused(looks::shows_focus(style.edge));
            skin::button(canvas, theme, looks::area(area), &look, state);
            look.button_outline_inset(theme)
        })
    };
    let inset = face_box(canvas, resting);
    // Keep a strip of face between each divider and the outer line. This
    // also leaves the next row free for focus when the row is at rest.
    let separate = controls::emphasize_focus(style.divider, theme::field_edge_focused());
    let inner = area.inset(inset.saturating_add(style.edge_width + i32::from(separate)));
    for (index, answer) in answers.iter().copied().enumerate() {
        let lit = chosen == Some(index);
        let state = state(index);
        let face = if lit { style.chosen } else { style.plain }.face(state);
        if face != resting {
            // Redraws the full rounded box clipped to this segment so outer corners stay rounded
            // while interior edges meet neighbours square.
            canvas.clipped(answer, |canvas| face_box(canvas, face));
        }
        if answer.x > area.x {
            canvas.fill(
                Rect::new(answer.x, answer.y, style.edge_width, answer.height).intersect(inner),
                style.divider,
            );
        }
        if answer.y > area.y {
            canvas.fill(
                Rect::new(answer.x, answer.y, answer.width, style.edge_width).intersect(inner),
                style.divider,
            );
        }
        content(
            canvas,
            index,
            answer.inset_xy(style.label_inset, 0),
            style.ink(lit, state),
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RadioStyle {
    pub size: i32,
    pub ring_width: i32,
    pub ring: u32,
    pub chosen_ring: u32,
    pub dot: u32,
    pub disabled: u32,
    pub face: u32,
    pub label: u32,
    pub label_disabled: u32,
    pub label_size: f32,
    pub gap: i32,
}

impl RadioStyle {
    #[must_use]
    pub fn standard() -> Self {
        let size = seeddesk_ui::appearance::metric(16);
        let ring = theme::role_text_muted();
        // A small ring only has two pixels to spare beside the dot. Keep
        // one of them for focus when a change of ink is hard to see.
        let thin = size < 16 && controls::emphasize_focus(ring, theme::field_edge_focused());
        Self {
            size,
            ring_width: if thin { 1 } else { 2 },
            ring,
            chosen_ring: accent(),
            dot: accent(),
            disabled: theme::role_text_disabled(),
            face: theme::role_field(),
            label: theme::role_text(),
            label_disabled: theme::role_text_muted(),
            label_size: theme::text_size(),
            gap: theme::role_gap(),
        }
    }

    /// Applies the focus edge colour to the ring while keeping `dot` in the chosen colour so a
    /// focused chosen option remains distinguishable.
    #[must_use]
    pub fn focused(mut self, focused: bool) -> Self {
        if focused {
            let focus = theme::field_edge_focused();
            let limit = if self.size < 16 { 2 } else { 3 };
            if self.ring_width == limit - 1 && controls::emphasize_focus(self.ring, focus) {
                self.ring_width = limit;
            }
            self.ring = focus;
            self.chosen_ring = focus;
        }
        self
    }
}

#[must_use]
pub fn ring_in(area: Rect, style: &RadioStyle) -> Rect {
    let side = style.size.min(area.height.max(0)).min(area.width.max(0));
    Rect::new(area.x, area.centre_y() - side / 2, side, side).directed_in(area)
}

#[must_use]
pub fn radio_rows(area: Rect, count: usize, row: i32) -> Vec<Rect> {
    (0..i32::try_from(count).unwrap_or(0))
        .map(|index| Rect::new(area.x, area.y + index * row, area.width, row))
        .collect()
}

#[must_use]
pub fn radio_width(text: &Text, label: &str, style: &RadioStyle) -> i32 {
    let words = if label.is_empty() {
        0
    } else {
        style.gap + text.measure(label, style.label_size)
    };
    style.size + words
}

pub fn radio(
    canvas: &mut Canvas,
    text: &Text,
    area: Rect,
    label: &str,
    chosen: bool,
    state: ButtonState,
    style: &RadioStyle,
) {
    let _control = canvas.control_area(area);
    if area.is_empty() {
        return;
    }
    let ring = ring_in(area, style);
    radio_mark(canvas, ring, chosen, state, style);
    let (_, words) = area.split_start(ring.width + style.gap);
    text.draw_in(
        canvas,
        words,
        Align::Start,
        label,
        style.label_size,
        if state == ButtonState::Disabled {
            style.label_disabled
        } else {
            style.label
        },
    );
}

/// Draws only the radio ring (for callers that wrap or lay out labels themselves); applies the
/// shared button hover tint under the pointer.
pub fn radio_mark(
    canvas: &mut Canvas,
    ring: Rect,
    chosen: bool,
    state: ButtonState,
    style: &RadioStyle,
) {
    if ring.is_empty() {
        return;
    }
    let (edge, dot) = match state {
        ButtonState::Disabled => (style.disabled, style.disabled),
        _ if chosen => (style.chosen_ring, style.dot),
        ButtonState::Hovered | ButtonState::Pressed => (hover_tint_argb(style.ring), style.dot),
        ButtonState::Idle => (style.ring, style.dot),
    };
    let side = ring.width.min(ring.height);
    canvas.fill_outlined(ring, side / 2, style.ring_width, edge, style.face);
    if chosen {
        let inner = side / 2;
        // Use Ink::Edge so high-contrast mode does not darken this dot into a dark face.
        canvas.inked(seeddesk_ui::appearance::Ink::Edge, |canvas| {
            canvas.fill_rounded(
                Rect::new(
                    ring.x + (side - inner) / 2,
                    ring.y + (side - inner) / 2,
                    inner,
                    inner,
                ),
                inner / 2,
                dot,
            );
        });
    }
}

#[must_use]
pub fn hit(answers: &[Rect], x: f64, y: f64) -> Option<usize> {
    answers.iter().position(|answer| answer.holds(x, y))
}

/// Handles keys for `count` choices: arrows clamp at ends (returning `Some(chosen)` even at
/// boundaries; Left/Right follow `Key::logical`), Home/End jump to ends, Space wraps, `None` picks
/// `0`, and Enter returns `None` for the dialog.
#[must_use]
pub fn key(key: Key, typed: Option<&str>, chosen: Option<usize>, count: usize) -> Option<usize> {
    let key = key.logical();
    let last = count.checked_sub(1)?;
    let Some(chosen) = chosen.map(|chosen| chosen.min(last)) else {
        return matches!(
            key,
            Key::Left | Key::Right | Key::Up | Key::Down | Key::Home | Key::End
        )
        .then_some(0)
        .or_else(|| (key == Key::Character && typed == Some(" ")).then_some(0));
    };
    Some(match key {
        Key::Left | Key::Up => chosen.saturating_sub(1),
        Key::Right | Key::Down => (chosen + 1).min(last),
        Key::Home => 0,
        Key::End => last,
        Key::Character if typed == Some(" ") => {
            if chosen == last {
                0
            } else {
                chosen + 1
            }
        }
        _ => return None,
    })
}

#[must_use]
pub fn interaction(chosen: bool, enabled: bool, focused: Option<bool>) -> WidgetInteractionState {
    WidgetInteractionState {
        interactive: true,
        enabled,
        supports_press: enabled,
        focused,
        checked: Some(chosen),
        selected: None,
        expanded: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_harness::TestFrame;

    const WIDTH: i32 = 240;
    const HEIGHT: i32 = 40;

    fn painted(draw: impl FnOnce(&mut Canvas, &Text)) -> TestFrame {
        TestFrame::paint_text(WIDTH, HEIGHT, Some(theme::role_chrome()), draw).keep()
    }

    const ROW: Rect = Rect::new(10, 6, 210, 28);

    #[test]
    fn segments_fill_the_row_exactly_and_side_by_side() {
        let parts = segments(Rect::new(3, 4, 100, 20), 3);
        assert_eq!(
            parts.iter().map(|part| part.width).collect::<Vec<_>>(),
            [34, 33, 33]
        );
        assert_eq!(parts[0].x, 3);
        for pair in parts.windows(2) {
            assert_eq!(pair[0].right(), pair[1].x, "answers meet without a gap");
        }
        assert_eq!(parts[2].right(), 103);
        assert!(parts.iter().all(|part| part.y == 4 && part.height == 20));
        assert!(segments(Rect::new(0, 0, 100, 20), 0).is_empty());
        assert_eq!(hit(&parts, 40.0, 10.0), Some(1));
        assert_eq!(hit(&parts, 2.0, 10.0), None);
    }

    #[test]
    fn a_right_to_left_layout_mirrors_the_answers_and_the_arrows() {
        use crate::regional::{with_layout_direction, LayoutDirection::RightToLeft};
        let area = Rect::new(3, 4, 100, 20);
        let ltr = segments(area, 3);
        with_layout_direction(RightToLeft, || {
            let rtl = segments(area, 3);
            assert_eq!(
                rtl.iter()
                    .map(|part| (part.x, part.width))
                    .collect::<Vec<_>>(),
                [(69, 34), (36, 33), (3, 33)]
            );
            for (mirrored, placed) in rtl.iter().zip(&ltr) {
                assert_eq!(*mirrored, placed.mirrored_in(area));
            }
            assert_eq!(hit(&rtl, 90.0, 10.0), Some(0));
            assert_eq!(key(Key::Left, None, Some(0), 3), Some(1));
            assert_eq!(key(Key::Right, None, Some(1), 3), Some(0));
            assert_eq!(key(Key::Down, None, Some(0), 3), Some(1));
            let grid = segment_grid(Rect::new(0, 10, 90, 41), 5, 3);
            assert_eq!(
                grid.iter().map(|answer| answer.x).collect::<Vec<_>>(),
                [60, 30, 0, 45, 0]
            );
            let style = RadioStyle::standard();
            let row = Rect::new(10, 0, 200, HEIGHT / 2);
            let ring = ring_in(row, &style);
            assert_eq!(ring.right(), row.right());
            let bytes = painted(|canvas, text| {
                radio(canvas, text, row, "Metric", true, ButtonState::Idle, &style);
            });
            assert_eq!(bytes.pixel(ring.centre_x(), ring.centre_y()), style.dot);
            let words = Rect::new(ring.x - style.gap - 60, row.y, 60, row.height);
            assert!(
                bytes.holds(words, style.label),
                "the words stand before the ring"
            );
        });
        assert_eq!(key(Key::Left, None, Some(1), 3), Some(0));
    }

    #[test]
    fn a_grid_stands_its_answers_on_lines_that_each_fill_the_box() {
        let placed = segment_grid(Rect::new(0, 10, 90, 41), 5, 3);
        assert_eq!(placed.len(), 5);
        assert_eq!(
            placed
                .iter()
                .map(|answer| (answer.x, answer.width))
                .collect::<Vec<_>>(),
            [(0, 30), (30, 30), (60, 30), (0, 45), (45, 45)],
            "the last line's two answers share the whole width"
        );
        assert_eq!((placed[0].y, placed[0].height), (10, 21));
        assert_eq!((placed[3].y, placed[3].height), (31, 20));
        assert!(segment_grid(Rect::new(0, 0, 90, 40), 0, 3).is_empty());
        assert_eq!(segment_grid(Rect::new(0, 0, 90, 40), 2, 0).len(), 2);
    }

    #[test]
    fn the_lines_of_a_grid_are_divided_like_its_answers() {
        let style = SegmentedStyle::standard();
        let area = Rect::new(10, 2, 150, 36);
        let answers = segment_grid(area, 5, 3);
        let bytes = painted(|canvas, text| {
            segmented_in(
                canvas,
                text,
                area,
                &answers,
                &["640", "1280", "1920", "2560", "3840"],
                Some(4),
                |_| ButtonState::Idle,
                &style,
            );
        });
        assert_eq!(bytes.pixel(answers[3].x + 20, answers[3].y), style.divider);
        assert_eq!(
            bytes.pixel(answers[4].x, answers[4].centre_y()),
            style.divider
        );
        assert_eq!(
            bytes.pixel(answers[4].x + 1, answers[4].y + 1),
            style.chosen.face(ButtonState::Idle),
            "the chosen answer's inner corner is square"
        );
        assert_eq!(
            bytes.pixel(area.right() - 1, area.bottom() - 1),
            theme::role_chrome()
        );
    }

    #[test]
    fn the_chosen_answer_is_lit_inside_one_joined_box() {
        let style = SegmentedStyle::standard();
        let bytes = painted(|canvas, text| {
            segmented(
                canvas,
                text,
                ROW,
                &["Off", "On"],
                Some(1),
                |_| ButtonState::Idle,
                &style,
            );
        });
        let parts = segments(ROW, 2);
        assert_eq!(
            bytes.pixel(parts[0].x + 4, parts[0].bottom() - 4),
            style.plain.face(ButtonState::Idle)
        );
        assert_eq!(
            bytes.pixel(parts[1].right() - 4, parts[1].bottom() - 4),
            style.chosen.face(ButtonState::Idle)
        );
        assert_eq!(bytes.pixel(parts[1].x, ROW.centre_y()), style.divider);
        assert_eq!(bytes.pixel(ROW.centre_x() - 20, ROW.y), style.edge);
        assert_eq!(bytes.pixel(ROW.centre_x() + 20, ROW.y), style.edge);
        assert!(bytes.holds(parts[0], style.label), "the plain words");
        assert!(
            bytes.holds(parts[1], style.chosen_label),
            "the chosen words"
        );
        // The rounded corners are the row's, not each answer's.
        assert_eq!(bytes.pixel(ROW.x, ROW.y), theme::role_chrome());
        assert_eq!(
            bytes.pixel(parts[1].x + 1, ROW.y + 1),
            style.chosen.face(ButtonState::Idle),
            "the inner corner of the last answer is square"
        );
    }

    #[test]
    fn a_segmented_answer_answers_the_pointer_and_shows_when_it_cannot_be_chosen() {
        let style = SegmentedStyle::standard().focused(true);
        let bytes = painted(|canvas, text| {
            segmented(
                canvas,
                text,
                ROW,
                &["IMAP", "POP", "Exchange"],
                Some(0),
                |index| match index {
                    1 => ButtonState::Hovered,
                    2 => ButtonState::Disabled,
                    _ => ButtonState::Idle,
                },
                &style,
            );
        });
        let parts = segments(ROW, 3);
        assert_eq!(
            bytes.pixel(parts[1].centre_x(), parts[1].bottom() - 3),
            hover_tint_argb(theme::role_button_idle())
        );
        assert_eq!(
            bytes.pixel(parts[2].centre_x(), parts[2].bottom() - 3),
            theme::role_button_disabled()
        );
        assert!(bytes.holds(parts[2], style.label_disabled));
        assert_eq!(
            bytes.pixel(parts[1].centre_x(), ROW.y),
            theme::field_edge_focused(),
            "a row with the keys wears the focus colour round it"
        );
    }

    #[test]
    fn a_row_is_as_wide_as_its_widest_answer_needs_for_every_answer() {
        let text = Text::new().expect("the compiled-in font");
        let style = SegmentedStyle::standard();
        let widest = text.measure("Traditional", style.label_size);
        assert_eq!(
            segmented_width(&text, &["Natural", "Traditional"], &style),
            (widest + style.label_inset * 2) * 2
        );
        assert_eq!(segmented_width(&text, &[], &style), 0);
    }

    #[test]
    fn the_chosen_answer_of_a_radio_group_has_a_dot_in_its_ring() {
        let style = RadioStyle::standard();
        let rows = radio_rows(Rect::new(10, 0, 200, HEIGHT), 2, HEIGHT / 2);
        let bytes = painted(|canvas, text| {
            radio(
                canvas,
                text,
                rows[0],
                "Metric",
                true,
                ButtonState::Idle,
                &style,
            );
            radio(
                canvas,
                text,
                rows[1],
                "Imperial",
                false,
                ButtonState::Idle,
                &style,
            );
        });
        let chosen = ring_in(rows[0], &style);
        let other = ring_in(rows[1], &style);
        assert_eq!(bytes.pixel(chosen.centre_x(), chosen.centre_y()), style.dot);
        assert_eq!(bytes.pixel(other.centre_x(), other.centre_y()), style.face);
        assert_eq!(bytes.pixel(chosen.centre_x(), chosen.y), style.chosen_ring);
        assert_eq!(bytes.pixel(other.centre_x(), other.y), style.ring);
        let words = Rect::new(chosen.right() + style.gap, rows[0].y, 60, rows[0].height);
        assert!(bytes.holds(words, style.label));
        assert_eq!(chosen.x, rows[0].x);
        assert_eq!(chosen.centre_y(), rows[0].centre_y());
    }

    /// Verifies WCAG 1.4.11 3:1 contrast for the chosen dot under high contrast: it is lifted as a
    /// foreground mark like the ring rather than darkened as a background.
    #[test]
    fn the_chosen_dot_stays_clear_of_its_face_under_high_contrast() {
        use seeddesk_ui::appearance::{self, contrast_ratio, Snapshot};
        struct Restore(Snapshot);
        impl Drop for Restore {
            fn drop(&mut self) {
                appearance::adopt(self.0.clone());
            }
        }
        let _restore = Restore(appearance::current());
        let mut snapshot = Snapshot::default();
        snapshot.preferences.high_contrast = true;
        appearance::adopt(snapshot);
        // A dark form: a deep teal accent on a near-black field face, as a
        // dark theme draws it before high contrast moves anything.
        let style = RadioStyle {
            ring: 0xff7f8a99,
            chosen_ring: 0xff089fbc,
            dot: 0xff089fbc,
            face: 0xff0a1018,
            ..RadioStyle::standard()
        };
        let rows = radio_rows(Rect::new(10, 0, 200, HEIGHT), 2, HEIGHT / 2);
        let bytes = painted(|canvas, _| {
            radio_mark(
                canvas,
                ring_in(rows[0], &style),
                true,
                ButtonState::Idle,
                &style,
            );
            radio_mark(
                canvas,
                ring_in(rows[1], &style),
                false,
                ButtonState::Idle,
                &style,
            );
        });
        let rgb = |pixel: u32| {
            let [_, r, g, b] = pixel.to_be_bytes();
            [r, g, b]
        };
        let chosen = ring_in(rows[0], &style);
        let other = ring_in(rows[1], &style);
        let dot = bytes.pixel(chosen.centre_x(), chosen.centre_y());
        let face = bytes.pixel(other.centre_x(), other.centre_y());
        let ring = bytes.pixel(chosen.centre_x(), chosen.y);
        let ratio = contrast_ratio(rgb(dot), rgb(face));
        assert!(
            ratio >= 3.0,
            "the dot {dot:08x} on the face {face:08x} reads at only {ratio:.2}:1"
        );
        assert_eq!(dot, ring, "the dot is lifted exactly as its ring is");
    }

    #[test]
    fn a_ring_answers_the_pointer_the_keys_and_shows_when_it_cannot_be_chosen() {
        let style = RadioStyle::standard();
        let ring = Rect::new(20, 10, 16, 16);
        let bytes = painted(|canvas, _| {
            radio_mark(canvas, ring, false, ButtonState::Hovered, &style);
            radio_mark(
                canvas,
                ring.offset(40, 0),
                true,
                ButtonState::Disabled,
                &style,
            );
            radio_mark(
                canvas,
                ring.offset(80, 0),
                true,
                ButtonState::Idle,
                &style.focused(true),
            );
        });
        assert_eq!(
            bytes.pixel(ring.centre_x(), ring.y),
            hover_tint_argb(style.ring)
        );
        let off = ring.offset(40, 0);
        assert_eq!(bytes.pixel(off.centre_x(), off.y), style.disabled);
        assert_eq!(bytes.pixel(off.centre_x(), off.centre_y()), style.disabled);
        let focused = ring.offset(80, 0);
        assert_eq!(
            bytes.pixel(focused.centre_x(), focused.y),
            theme::field_edge_focused()
        );
        assert_eq!(
            bytes.pixel(focused.centre_x(), focused.centre_y()),
            style.dot,
            "a chosen answer with the keys keeps its dot"
        );
    }

    #[test]
    fn radio_rows_stand_under_each_other_and_a_ring_fits_its_row() {
        let style = RadioStyle::standard();
        let rows = radio_rows(Rect::new(5, 7, 120, 90), 3, 24);
        assert_eq!(
            rows.iter().map(|row| row.y).collect::<Vec<_>>(),
            [7, 31, 55]
        );
        assert!(rows.iter().all(|row| row.x == 5 && row.width == 120));
        let small = ring_in(Rect::new(0, 0, 100, 8), &style);
        assert_eq!(small.height, 8);
        let text = Text::new().expect("the compiled-in font");
        assert_eq!(radio_width(&text, "", &style), style.size);
        assert!(radio_width(&text, "Imperial", &style) > style.size + style.gap);
    }

    #[test]
    fn keys_choose_the_neighbouring_answer_and_stop_at_the_ends() {
        let space = Some(" ");
        assert_eq!(key(Key::Right, None, Some(0), 3), Some(1));
        assert_eq!(key(Key::Down, None, Some(1), 3), Some(2));
        assert_eq!(key(Key::Right, None, Some(2), 3), Some(2));
        assert_eq!(key(Key::Left, None, Some(2), 3), Some(1));
        assert_eq!(key(Key::Up, None, Some(0), 3), Some(0));
        assert_eq!(key(Key::Home, None, Some(2), 3), Some(0));
        assert_eq!(key(Key::End, None, Some(0), 3), Some(2));
        assert_eq!(key(Key::Character, space, Some(1), 3), Some(2));
        assert_eq!(key(Key::Character, space, Some(2), 3), Some(0));
        assert_eq!(key(Key::Character, space, Some(0), 2), Some(1));
        assert_eq!(key(Key::Character, space, Some(1), 2), Some(0));
        assert_eq!(key(Key::Character, Some("x"), Some(1), 3), None);
        assert_eq!(key(Key::Enter, None, Some(1), 3), None);
        assert_eq!(key(Key::Escape, None, Some(1), 3), None);
        assert_eq!(key(Key::Tab, None, Some(1), 3), None);
        // Nothing chosen yet: a key that chooses chooses the first.
        assert_eq!(key(Key::Right, None, None, 3), Some(0));
        assert_eq!(key(Key::End, None, None, 3), Some(0));
        assert_eq!(key(Key::Character, space, None, 3), Some(0));
        assert_eq!(key(Key::Enter, None, None, 3), None);
        // A chosen answer past the end is the last one.
        assert_eq!(key(Key::Left, None, Some(9), 3), Some(1));
        assert_eq!(key(Key::Right, None, Some(0), 0), None);
    }

    #[test]
    fn an_inventory_says_exactly_which_answer_is_chosen() {
        let state = interaction(true, true, Some(true));
        assert!(state.interactive && state.enabled && state.supports_press);
        assert_eq!(state.checked, Some(true));
        assert_eq!(state.focused, Some(true));
        let other = interaction(false, false, None);
        assert_eq!(other.checked, Some(false));
        assert!(!other.enabled && !other.supports_press);
    }
}
