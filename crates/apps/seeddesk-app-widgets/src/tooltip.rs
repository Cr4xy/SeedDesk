//! Shared hover-help timing (`Hover`), placement (`lay_out`), and rendering/inspection (`Tooltip`).
//! Shows after `DELAY` on the window's clock, hides on leave or `Hover::dismiss` (requiring pointer
//! motion and rest to return), and flips above anchor or clamps inside the window.

use std::time::{Duration, Instant};

use seeddesk_ui::appearance::skin;

use crate::canvas::Canvas;
use crate::controls::{Bevel, ButtonEdge};
use crate::geom::Rect;
use crate::looks;
use crate::text::{wrap_lines, Align, Text};
use crate::theme;
use crate::widget::{Hierarchy, WidgetRegion, WidgetSource};
use crate::widget_source;

pub const DRAW: WidgetSource = widget_source!(Draw);

/// How long the pointer has to rest on something before its help appears:
/// long enough that a pointer passing over a row of buttons says nothing, and
/// short enough that one which stopped to ask is answered.
pub const DELAY: Duration = Duration::from_millis(500);

/// One moment on the clock a window keeps: an [`Instant`], or a [`Duration`]
/// counted from whenever the window started counting.
pub trait Moment: Copy {
    /// How long ago `earlier` was, and nothing for a moment still to come.
    fn since(self, earlier: Self) -> Duration;
}

impl Moment for Instant {
    fn since(self, earlier: Self) -> Duration {
        self.saturating_duration_since(earlier)
    }
}

impl Moment for Duration {
    fn since(self, earlier: Self) -> Duration {
        self.saturating_sub(earlier)
    }
}

/// Tracks hover-help state (target `T`, rest start, shown flag) without reading any clock
/// internally.
/// Callers pass `now: M` on target/time changes so tests stay deterministic.
#[derive(Clone, Debug)]
pub struct Hover<T, M = Instant> {
    resting: Option<(T, M)>,
    shown: bool,
}

impl<T, M> Default for Hover<T, M> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T, M> Hover<T, M> {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            resting: None,
            shown: false,
        }
    }
}

impl<T: PartialEq, M: Moment> Hover<T, M> {
    /// Updates the hovered target: moving within the same target keeps rest/shown state while
    /// switching restarts the timer.
    /// Returns `true` only if previously shown help was hidden (requiring a repaint).
    pub fn pointer_over(&mut self, target: Option<T>, now: M) -> bool {
        if let (Some((resting, _)), Some(target)) = (&self.resting, &target) {
            if resting == target {
                return false;
            }
        }
        self.resting = target.map(|target| (target, now));
        std::mem::take(&mut self.shown)
    }

    /// Put the help away, and forget the rest that brought it: it comes back
    /// once the pointer has moved and rested again. Answers whether help was
    /// showing.
    pub fn dismiss(&mut self) -> bool {
        self.resting = None;
        std::mem::take(&mut self.shown)
    }

    /// Time has passed. Answers whether the help appeared just now, which
    /// is once for every rest rather than on every turn of the window's loop.
    pub fn tick(&mut self, now: M) -> bool {
        let Some((_, since)) = &self.resting else {
            return false;
        };
        if self.shown || now.since(*since) < DELAY {
            return false;
        }
        self.shown = true;
        true
    }

    /// How long the window may wait before [`Hover::tick`] has something to
    /// do, or nothing while no help is on its way.
    #[must_use]
    pub fn wait(&self, now: M) -> Option<Duration> {
        match &self.resting {
            Some((_, since)) if !self.shown => Some(DELAY.saturating_sub(now.since(*since))),
            _ => None,
        }
    }

    #[must_use]
    pub fn shown(&self) -> Option<&T> {
        self.resting
            .as_ref()
            .filter(|_| self.shown)
            .map(|(target, _)| target)
    }
}

/// What one tooltip says: a name on a line of its own, when the thing has
/// one the window does not already show, and the words that say what it is
/// for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tip {
    pub heading: Option<String>,
    pub words: String,
}

impl Tip {
    #[must_use]
    pub fn words(words: impl Into<String>) -> Self {
        Self {
            heading: None,
            words: words.into(),
        }
    }

    #[must_use]
    pub fn headed(heading: impl Into<String>, words: impl Into<String>) -> Self {
        Self {
            heading: Some(heading.into()),
            words: words.into(),
        }
    }
}

/// How a tooltip is drawn: face, edge, text inks, size, padding, and wrap width.
/// Use `Style::standard` for normal repository windows, or `Style::bevelled` in bevel-based windows
/// to match button edges.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    pub face: u32,
    pub edge: ButtonEdge,
    pub heading: u32,
    pub words: u32,
    /// The size both are written at, in pixels of height.
    pub size: f32,
    pub padding: i32,
    /// How wide the box may grow before its words wrap.
    pub width: i32,
}

impl Style {
    #[must_use]
    pub fn standard() -> Self {
        Self {
            face: theme::role_dialog(),
            edge: ButtonEdge::Outlined {
                radius: theme::role_radius(),
                width: 1,
                colour: theme::role_dialog_edge(),
            },
            heading: theme::role_text_strong(),
            words: theme::role_text(),
            size: theme::text_size(),
            padding: seeddesk_ui::appearance::metric(8),
            width: seeddesk_ui::appearance::metric(480),
        }
    }

    /// The help of a window built the way Windows built its own: a square
    /// face standing out of the window on the shared bevel.
    #[must_use]
    pub fn bevelled() -> Self {
        let bevel = theme::bevel();
        Self {
            edge: ButtonEdge::Bevelled {
                thickness: bevel.thickness,
                light: bevel.light,
                shadow: bevel.shadow,
            },
            ..Self::standard()
        }
    }

    fn line(&self, text: &Text) -> i32 {
        text.line_height(self.size) + seeddesk_ui::appearance::metric(3)
    }
}

/// How far a tooltip stands from what it is about.
fn offset() -> i32 {
    seeddesk_ui::appearance::metric(6)
}

/// The box a pointer's own picture covers with its tip at `(x, y)`, for help
/// about something too large to stand under — a long row, a whole panel —
/// which then stands under the pointer instead, clear of its arrow.
#[must_use]
pub fn under_pointer(x: i32, y: i32) -> Rect {
    Rect::new(x, y, 1, seeddesk_ui::appearance::metric(18))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tooltip {
    /// The whole box, in the window's logical pixels.
    pub area: Rect,
    pub heading: Option<String>,
    /// The words, wrapped to the box. The last line of a box that ran out of
    /// window holds everything left, which drawing shortens with an
    /// ellipsis.
    pub lines: Vec<String>,
    /// What **Point at...** calls it: its name, or else its words as they
    /// were given rather than as they were wrapped.
    label: String,
    style: Style,
}

/// Places `tip` below `anchor` (left-aligned) or above if out of room, inset by a margin when the
/// window permits so text isn't clipped off-edge.
/// Wraps at `Style::width` (or narrower window width) and caps lines to window height.
#[must_use]
pub fn lay_out(text: &Text, tip: &Tip, anchor: Rect, window: Rect, style: Style) -> Tooltip {
    let padding = style.padding.max(0);
    let line = style.line(text).max(1);
    let widest = style
        .width
        .min(window.width - theme::role_gap() * 2)
        .max(padding * 2 + 1)
        .min(window.width)
        .max(1);
    let room = (widest - padding * 2).max(1);
    let headings = usize::from(tip.heading.is_some());
    let tallest = (window.height - theme::role_gap() * 2).max(line + padding * 2);
    let fitting = usize::try_from((tallest - padding * 2) / line).unwrap_or(0);
    let lines = if tip.words.is_empty() {
        Vec::new()
    } else {
        wrap_lines(
            text,
            &tip.words,
            room,
            style.size,
            fitting.saturating_sub(headings).max(1),
        )
    };
    let measured = tip
        .heading
        .iter()
        .chain(&lines)
        .map(|line| text.measure(line, style.size))
        .max()
        .unwrap_or(0);
    let width = (measured + padding * 2).clamp(1, widest);
    let count = i32::try_from(headings + lines.len()).unwrap_or(i32::MAX);
    let height = count
        .saturating_mul(line)
        .saturating_add(padding * 2)
        .clamp(1, window.height.max(1));
    let inset_x = theme::role_gap().min((window.width - width).max(0) / 2);
    let inset_y = theme::role_gap().min((window.height - height).max(0) / 2);
    let left = window.x + inset_x;
    let x = anchor
        .x
        .clamp(left, (window.right() - inset_x - width).max(left));
    let top = window.y + inset_y;
    let lowest = (window.bottom() - inset_y - height).max(top);
    let below = anchor.bottom() + offset();
    let y = if below <= lowest {
        below.max(top)
    } else {
        (anchor.y - offset() - height).clamp(top, lowest)
    };
    Tooltip {
        area: Rect::new(x, y, width, height),
        heading: tip.heading.clone(),
        lines,
        label: tip.heading.clone().unwrap_or_else(|| tip.words.clone()),
        style,
    }
}

impl Tooltip {
    /// Draw the box and its words. Help stands in front of everything else in
    /// its window, so a window paints it last.
    pub fn paint(&self, canvas: &mut Canvas, text: &Text) {
        let style = &self.style;
        let area = self.area;
        canvas.cover(area);
        let face = looks::widget().rest(looks::colour(style.face));
        let look = match style.edge {
            ButtonEdge::Outlined {
                radius,
                width,
                colour,
            } => face
                .edge(width, looks::colour(colour))
                .corners(looks::rounded(radius)),
            ButtonEdge::Bevelled {
                thickness,
                light,
                shadow,
            } => looks::bevelled(
                face,
                Bevel {
                    thickness,
                    light,
                    shadow,
                },
            ),
            ButtonEdge::Flat { radius } => face.corners(looks::rounded(radius)),
        };
        looks::paint(canvas, 1.0, |canvas, theme| {
            skin::tooltip(canvas, theme, looks::area(area), &look);
        });
        let line = style.line(text);
        let inside = area.inset(style.padding.max(0));
        canvas.clipped(inside, |canvas| {
            let mut row = Rect::new(inside.x, inside.y, inside.width, line);
            if let Some(heading) = &self.heading {
                text.draw_in(canvas, row, Align::Left, heading, style.size, style.heading);
                row = row.offset(0, line);
            }
            for words in &self.lines {
                text.draw_in(canvas, row, Align::Left, words, style.size, style.words);
                row = row.offset(0, line);
            }
        });
    }

    /// Reports a single non-interactive node for **Point at...** at window logical `(x, y)` using
    /// `definition`.
    /// Returns whether the point hit `area`.
    pub fn inspect(&self, nodes: &mut Hierarchy, x: f64, y: f64, definition: WidgetSource) -> bool {
        if !self.area.holds(x, y) {
            return false;
        }
        nodes.push(
            self.label.as_str(),
            "tooltip",
            false,
            WidgetRegion::logical(self.area),
            &[definition, DRAW],
        );
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text() -> Text {
        Text::new().expect("the compiled-in font parses")
    }

    #[test]
    fn help_appears_once_after_the_pointer_has_rested_and_not_before() {
        let mut hover = Hover::<u8, Duration>::new();
        let start = Duration::from_secs(10);
        assert!(!hover.pointer_over(Some(1), start));
        assert_eq!(hover.wait(start), Some(DELAY));
        assert!(!hover.tick(start + DELAY - Duration::from_millis(1)));
        assert_eq!(hover.shown(), None);
        assert_eq!(
            hover.wait(start + DELAY - Duration::from_millis(1)),
            Some(Duration::from_millis(1))
        );
        assert!(!hover.pointer_over(Some(1), start + DELAY / 2));
        assert!(hover.tick(start + DELAY));
        assert_eq!(hover.shown(), Some(&1));
        assert_eq!(hover.wait(start + DELAY), None, "nothing more to wait for");
        assert!(!hover.tick(start + DELAY * 4), "it appears once");
        assert_eq!(hover.shown(), Some(&1));
    }

    #[test]
    fn help_goes_when_the_pointer_leaves_and_starts_again_on_the_next_thing() {
        let start = Instant::now();
        let mut hover = Hover::<&str>::default();
        hover.pointer_over(Some("save"), start);
        assert!(hover.tick(start + DELAY));
        assert!(hover.pointer_over(Some("open"), start + DELAY), "it went");
        assert_eq!(hover.shown(), None);
        assert!(!hover.tick(start + DELAY * 2 - Duration::from_millis(1)));
        assert!(hover.tick(start + DELAY * 2), "the next rest is timed anew");
        assert_eq!(hover.shown(), Some(&"open"));
        assert!(hover.pointer_over(None, start + DELAY * 3));
        assert!(!hover.tick(start + DELAY * 9), "nothing there has help");
        assert_eq!(hover.wait(start + DELAY * 9), None);
    }

    #[test]
    fn put_away_help_comes_back_only_after_the_pointer_has_moved_and_rested_again() {
        let mut hover = Hover::<u8, Duration>::new();
        hover.pointer_over(Some(3), Duration::ZERO);
        assert!(hover.tick(DELAY));
        assert!(hover.dismiss(), "it was showing");
        assert!(!hover.dismiss(), "and is no longer");
        assert!(!hover.tick(DELAY * 5), "a key or a press is not a rest");
        assert_eq!(hover.wait(DELAY * 5), None);
        hover.pointer_over(Some(3), DELAY * 6);
        assert!(!hover.tick(DELAY * 7 - Duration::from_millis(1)));
        assert!(hover.tick(DELAY * 7));
        hover.pointer_over(Some(4), DELAY * 8);
        assert!(!hover.dismiss());
        assert!(!hover.tick(DELAY * 20));
    }

    #[test]
    fn a_tooltip_stands_under_what_it_is_about_and_over_it_where_there_is_no_room() {
        let text = text();
        let window = Rect::new(0, 0, 800, 500);
        let tip = Tip::headed("Undo", "Take back the last change");
        let anchor = Rect::new(100, 40, 30, 30);
        let under = lay_out(&text, &tip, anchor, window, Style::standard());
        assert_eq!(under.area.x, anchor.x, "lined up with it");
        assert!(under.area.y >= anchor.bottom(), "under it");
        assert!(under.area.intersect(anchor).is_empty());
        assert_eq!(under.lines, ["Take back the last change"]);
        let low = Rect::new(100, 460, 30, 30);
        let over = lay_out(&text, &tip, low, window, Style::standard());
        assert!(over.area.bottom() <= low.y, "over it: {:?}", over.area);
        assert_eq!(over.area.intersect(window), over.area);
        let right = Rect::new(790, 40, 10, 30);
        let pulled = lay_out(&text, &tip, right, window, Style::standard());
        assert!(pulled.area.right() <= window.right() - theme::role_gap());
        assert!(pulled.area.x < right.x, "pulled back from the edge");
    }

    #[test]
    fn a_tooltip_stays_inside_a_window_of_any_size_with_its_words_wrapped() {
        let text = text();
        let long = format!("{} {}", "word ".repeat(80), "測".repeat(60));
        for scale in [1, 2] {
            text.set_scale(scale);
            for (width, height) in [(1100, 760), (600, 380), (320, 200), (160, 120), (60, 40)] {
                let window = Rect::new(0, 0, width, height);
                for style in [Style::standard(), Style::bevelled()] {
                    for anchor in [
                        Rect::new(0, 0, 20, 20),
                        Rect::new(width - 20, 0, 20, 20),
                        Rect::new(0, height - 20, 20, 20),
                        Rect::new(width - 20, height - 20, 20, 20),
                        under_pointer(width / 2, height / 2),
                    ] {
                        let tip = Tip::headed("Temperature", &long);
                        let laid = lay_out(&text, &tip, anchor, window, style);
                        assert!(!laid.area.is_empty());
                        assert_eq!(
                            laid.area.intersect(window),
                            laid.area,
                            "at {width}x{height} the help for {anchor:?} left the window"
                        );
                        assert!(!laid.lines.is_empty());
                        let room = laid.area.width - style.padding * 2;
                        // Every line but a last that ran out of window fits.
                        for line in &laid.lines[..laid.lines.len() - 1] {
                            assert!(text.measure(line, style.size) <= room.max(1), "{line}");
                        }
                    }
                }
            }
        }
        text.set_scale(1);
        let laid = lay_out(
            &text,
            &Tip::words(&long),
            Rect::new(0, 0, 10, 10),
            Rect::new(0, 0, 1100, 760),
            Style::standard(),
        );
        assert_eq!(laid.lines.concat().replace(' ', ""), long.replace(' ', ""));
        assert!(laid.lines.len() > 2, "long words wrap");
        assert!(laid.area.width <= Style::standard().width);
    }

    #[test]
    fn a_short_tip_is_as_wide_as_its_words() {
        let text = text();
        let style = Style::standard();
        let laid = lay_out(
            &text,
            &Tip::words("Save"),
            Rect::new(10, 10, 20, 20),
            Rect::new(0, 0, 800, 500),
            style,
        );
        assert_eq!(
            laid.area.width,
            text.measure("Save", style.size) + style.padding * 2
        );
        assert_eq!(laid.area.height, style.line(&text) + style.padding * 2);
    }

    #[test]
    fn a_tooltip_is_drawn_as_a_box_with_its_words_and_answers_point_at() {
        let text = text();
        let window = Rect::new(0, 0, 400, 200);
        for style in [Style::standard(), Style::bevelled()] {
            let laid = lay_out(
                &text,
                &Tip::headed("Brush (B)", "Paint freehand with the chosen colour"),
                Rect::new(20, 20, 24, 24),
                window,
                style,
            );
            let mut bytes = vec![0_u8; 400 * 200 * 4];
            let mut canvas = Canvas::new(&mut bytes, 400, 200, 1);
            canvas.clear(theme::role_background());
            laid.paint(&mut canvas, &text);
            let area = laid.area;
            assert_eq!(
                canvas.pixel(area.x + area.width / 2, area.y + style.padding / 2),
                style.face
            );
            assert_eq!(canvas.pixel(area.x - 1, area.y), theme::role_background());
            assert_eq!(
                canvas.pixel(area.right(), area.bottom()),
                theme::role_background()
            );
            let inked = (area.y..area.bottom())
                .flat_map(|y| (area.x..area.right()).map(move |x| (x, y)))
                .filter(|&(x, y)| {
                    let drawn = canvas.pixel(x, y);
                    ![
                        style.face,
                        theme::role_dialog_edge(),
                        theme::role_bevel_light(),
                        theme::role_bevel_shadow(),
                    ]
                    .contains(&drawn)
                })
                .count();
            assert!(inked > 200, "the box says nothing: {inked} pixels of ink");
            crate::frame_png::keep(&bytes, 400, 200, 1);

            let mut nodes = Hierarchy::new();
            assert!(!laid.inspect(&mut nodes, 1.0, 1.0, DRAW), "not on it");
            let (x, y) = (f64::from(area.x + 2), f64::from(area.y + 2));
            assert!(laid.inspect(&mut nodes, x, y, DRAW));
            let answer = nodes.finish(x, y).expect("an answer");
            let node = answer.nodes.last().expect("a node");
            assert_eq!(node.role, "tooltip");
            assert_eq!(node.label, "Brush (B)");
            assert!(!node.interactive);
        }
        // Help without a name is named by its words, as they were given
        // rather than as they were wrapped to fit.
        let path = "/home/somebody/projects/a-folder-with-a-long-name/notes.txt";
        let laid = lay_out(
            &text,
            &Tip::words(path),
            Rect::new(20, 20, 24, 24),
            Rect::new(0, 0, 160, 200),
            Style::standard(),
        );
        assert!(
            laid.lines.len() > 1,
            "the path is wrapped: {:?}",
            laid.lines
        );
        let mut nodes = Hierarchy::new();
        let (x, y) = (f64::from(laid.area.x + 1), f64::from(laid.area.y + 1));
        assert!(laid.inspect(&mut nodes, x, y, DRAW));
        assert_eq!(nodes.finish(x, y).expect("an answer").nodes[0].label, path);
    }
}
