//! Popover colour picker (saturation/value square, hue strip, 6-digit hex field). Clicking outside
//! dismisses the picker and passes the press through to the target, whereas clicking the opening
//! swatch only closes it.

use crate::canvas::Canvas;
use crate::controls::{self, FieldStyle};
use crate::field::Field;
use crate::geom::Rect;
use crate::popover::{self, Outside, PopoverStyle, Side};
use crate::text::Text;
use crate::theme;
use crate::widget::{Hierarchy, WidgetSource};

use super::Picker;

/// What **Point at...** calls the square, the strip and the digits.
pub const SQUARE: &str = "How strong and how bright the colour is";
pub const STRIP: &str = "Which colour it is, out of every hue";
pub const DIGITS: &str = "The colour's six hexadecimal digits";

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PanelStyle {
    pub square: (i32, i32),
    pub strip: i32,
    pub digits: i32,
    pub gap: i32,
    pub field: FieldStyle,
    /// The line round the square and the strip.
    pub edge: u32,
    pub popover: PopoverStyle,
}

impl PanelStyle {
    #[must_use]
    pub fn standard() -> Self {
        Self {
            square: (
                seeddesk_ui::appearance::metric(168),
                seeddesk_ui::appearance::metric(120),
            ),
            strip: seeddesk_ui::appearance::metric(18),
            digits: theme::small_field_height(),
            gap: theme::role_gap(),
            field: FieldStyle {
                size: theme::small_text_size(),
                ..FieldStyle::standard()
            },
            edge: theme::role_button_edge(),
            popover: PopoverStyle::standard(),
        }
    }

    #[must_use]
    pub fn large() -> Self {
        Self {
            square: (
                seeddesk_ui::appearance::metric(216),
                seeddesk_ui::appearance::metric(160),
            ),
            strip: seeddesk_ui::appearance::metric(20),
            digits: theme::field_height(),
            field: FieldStyle::standard(),
            ..Self::standard()
        }
    }

    #[must_use]
    pub const fn size(&self) -> (i32, i32) {
        let padding = self.popover.padding;
        (
            padding * 2 + self.square.0 + self.gap + self.strip,
            padding * 2 + self.square.1 + self.gap + self.digits,
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Square,
    Strip,
    Digits,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placed {
    pub frame: popover::Placed,
    pub square: Rect,
    pub strip: Rect,
    pub digits: Rect,
    pub digits_text: Rect,
}

impl Placed {
    #[must_use]
    pub fn holds(&self, x: f64, y: f64) -> bool {
        self.frame.holds(x, y)
    }

    #[must_use]
    pub fn part_at(&self, x: f64, y: f64) -> Option<Part> {
        [
            (self.square, Part::Square),
            (self.strip, Part::Strip),
            (self.digits, Part::Digits),
        ]
        .into_iter()
        .find_map(|(area, part)| area.holds(x, y).then_some(part))
    }

    /// The panel and every part of it, for **Point at...** to be asked about.
    pub fn areas(&self) -> impl Iterator<Item = Rect> {
        [self.frame.panel, self.square, self.strip, self.digits].into_iter()
    }
}

/// Where the picker opened from `swatch` stands in `window`: on `side` of
/// it, lined up with its start, or across it where that side has no room.
/// Nothing while the window cannot hold it whole.
#[must_use]
pub fn place(swatch: Rect, side: Side, window: Rect, style: &PanelStyle) -> Option<Placed> {
    let (width, height) = style.size();
    let frame = popover::place(
        &popover::Spec::below(swatch, width, height)
            .side(side)
            .outside(Outside::Lands),
        window,
        &style.popover,
    );
    if frame.panel.width < width || frame.panel.height < height {
        return None;
    }
    let content = frame.content;
    let square = Rect::new(content.x, content.y, style.square.0, style.square.1);
    let strip = Rect::new(
        square.right() + style.gap,
        square.y,
        style.strip,
        style.square.1,
    );
    let digits = Rect::new(
        square.x,
        square.bottom() + style.gap,
        strip.right() - square.x,
        style.digits,
    );
    Some(Placed {
        frame,
        square,
        strip,
        digits,
        digits_text: controls::field_text_area(digits),
    })
}

/// The picker: its pop-over, the square and the strip as `picker` stands, and
/// `digits` in their field, which has the keys while the picker is open.
pub fn paint(
    canvas: &mut Canvas,
    text: &Text,
    placed: &Placed,
    picker: Picker,
    digits: &Field,
    style: &PanelStyle,
) {
    let _control = crate::shown_text::control();
    popover::paint(canvas, &placed.frame, &style.popover);
    super::paint(canvas, picker, placed.square, placed.strip, style.edge);
    controls::styled_field_box(
        canvas,
        text,
        placed.digits,
        placed.digits_text,
        digits,
        true,
        "",
        &style.field,
    );
}

/// Reports the picker and hovered part to Point at... and returns whether (x, y) hit the picker.
/// sources tracks placement/drawing; part_sources adds press-handling sources.
pub fn inspect(
    hierarchy: &mut Hierarchy,
    placed: &Placed,
    name: impl Into<String>,
    x: f64,
    y: f64,
    sources: &[WidgetSource],
    part_sources: &[WidgetSource],
) -> bool {
    if !popover::inspect(hierarchy, &placed.frame, name, x, y, sources) {
        return false;
    }
    let (label, role, area) = match placed.part_at(x, y) {
        Some(Part::Square) => (crate::localization::text(SQUARE), "slider", placed.square),
        Some(Part::Strip) => (crate::localization::text(STRIP), "slider", placed.strip),
        Some(Part::Digits) => (
            crate::localization::text(DIGITS),
            "text-field",
            placed.digits,
        ),
        None => return true,
    };
    hierarchy.push_rect(label, role, true, area, part_sources);
    true
}

#[cfg(test)]
mod tests {
    use super::{inspect, paint, place, PanelStyle, Part, DIGITS, SQUARE};
    use crate::canvas::Canvas;
    use crate::field::Field;
    use crate::geom::Rect;
    use crate::popover::{press, Press, Side};
    use crate::text::Text;
    use crate::theme;
    use crate::widget::Hierarchy;

    const WINDOW: Rect = Rect::new(0, 0, 800, 600);
    const SWATCH: Rect = Rect::new(60, 40, 22, 22);

    #[test]
    fn it_hangs_from_its_swatch_with_its_parts_side_by_side_on_it() {
        let style = PanelStyle::standard();
        let placed = place(SWATCH, Side::Below, WINDOW, &style).expect("room for it");
        assert_eq!(placed.frame.anchor, SWATCH);
        assert_eq!(placed.frame.panel.x, SWATCH.x);
        assert!(placed.frame.panel.y > SWATCH.bottom());
        assert_eq!(placed.frame.panel.width, style.size().0);
        for part in [placed.square, placed.strip, placed.digits] {
            assert_eq!(placed.frame.content.intersect(part), part);
        }
        for (one, other) in [
            (placed.square, placed.strip),
            (placed.square, placed.digits),
            (placed.strip, placed.digits),
        ] {
            assert!(one.intersect(other).is_empty(), "{one:?} and {other:?}");
        }
        assert_eq!(placed.square.y, placed.strip.y);
        assert_eq!(placed.digits.right(), placed.strip.right());
        let (x, y) = placed.strip.middle();
        assert_eq!(placed.part_at(x, y), Some(Part::Strip));
        let large = PanelStyle::large();
        assert!(large.size().0 > style.size().0 && large.size().1 > style.size().1);
        let low = Rect::new(60, 560, 22, 22);
        let above = place(low, Side::Below, WINDOW, &style).expect("room above it");
        assert!(above.frame.panel.bottom() < low.y, "across its swatch");
        assert!(
            place(SWATCH, Side::Below, Rect::new(0, 0, 160, 600), &style).is_none(),
            "a window too small to hold it whole shows none"
        );
    }

    #[test]
    fn a_press_off_it_lands_except_on_its_own_swatch() {
        let placed = place(SWATCH, Side::Below, WINDOW, &PanelStyle::standard()).unwrap();
        let (x, y) = placed.square.middle();
        assert_eq!(press(&placed.frame, x, y), Press::On);
        let (x, y) = SWATCH.middle();
        assert_eq!(press(&placed.frame, x, y), Press::Away);
        assert_eq!(press(&placed.frame, 700.0, 500.0), Press::Lands);
    }

    #[test]
    fn it_is_drawn_on_its_popover_and_named_part_by_part() {
        let style = PanelStyle::standard();
        let placed = place(SWATCH, Side::Below, WINDOW, &style).unwrap();
        let text = Text::new().expect("the compiled-in font parses");
        let mut bytes = vec![0; 800 * 600 * 4];
        let mut canvas = Canvas::new(&mut bytes, 800, 600, 1);
        let mut digits = Field::default();
        digits.set("#f4a6bb");
        paint(
            &mut canvas,
            &text,
            &placed,
            super::Picker::new([0xf4, 0xa6, 0xbb]),
            &digits,
            &style,
        );
        let panel = placed.frame.panel;
        assert_eq!(
            canvas.pixel(panel.x + 3, placed.digits.bottom() + 3),
            theme::role_dialog()
        );
        assert_ne!(
            canvas.pixel(placed.square.right() - 3, placed.square.y + 3),
            theme::role_dialog(),
            "the square is painted"
        );
        crate::frame_png::keep(&bytes, 800, 600, 1);
        let answer = |x: f64, y: f64| {
            let mut hierarchy = Hierarchy::new();
            let sources = [crate::popover::POPOVER_DRAW];
            let on = inspect(
                &mut hierarchy,
                &placed,
                "Colour picker",
                x,
                y,
                &sources,
                &sources,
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
            (on, nodes)
        };
        let (x, y) = placed.square.middle();
        let (on, nodes) = answer(x, y);
        assert!(on);
        assert_eq!(nodes[0], ("Colour picker".to_owned(), "popover"));
        assert_eq!(nodes[1], (SQUARE.to_owned(), "slider"));
        let (x, y) = placed.digits.middle();
        assert_eq!(answer(x, y).1[1], (DIGITS.to_owned(), "text-field"));
        assert!(!answer(700.0, 500.0).0);
    }
}
