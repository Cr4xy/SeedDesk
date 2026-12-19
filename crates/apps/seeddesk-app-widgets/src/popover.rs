//! Anchored pop-over panel (between blocking dialogs and short menus) with opposite-side fallback,
//! Escape dismissal, and Point-at inspection. Outside clicks are consumed by default so one press
//! never dismisses and activates underneath, unless Outside::Lands is set.

use seeddesk_ui::appearance::skin;

use crate::canvas::Canvas;
use crate::geom::Rect;
use crate::keys::Key;
use crate::looks;
use crate::theme;
use crate::widget::{Hierarchy, WidgetSource};
use crate::widget_source;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Below,
    Above,
    Right,
    Left,
}

impl Side {
    #[must_use]
    pub const fn opposite(self) -> Self {
        match self {
            Self::Below => Self::Above,
            Self::Above => Self::Below,
            Self::Right => Self::Left,
            Self::Left => Self::Right,
        }
    }

    const fn across(self) -> bool {
        matches!(self, Self::Below | Self::Above)
    }
}

/// Which of its anchor's edges a pop-over lines up with along that side: for
/// one below or above, its left edge, its right edge or its middle; for one
/// to the right or left, its top, its bottom or its middle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Align {
    #[default]
    Start,
    End,
    Centre,
}

/// What a press off a pop-over, away from its anchor, does besides putting
/// it away.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Outside {
    #[default]
    Stops,
    /// It goes on to whatever it was pressed on, which decides whether it
    /// works beside the pop-over and leaves it up — a lesson's Play button
    /// beside its settings — or puts it away as it acts.
    Lands,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spec {
    pub anchor: Rect,
    pub side: Side,
    pub align: Align,
    /// The whole panel, its padding included. A window too small for it
    /// gives it less, and the window lays out what fits.
    pub width: i32,
    pub height: i32,
    pub outside: Outside,
}

impl Spec {
    #[must_use]
    pub const fn below(anchor: Rect, width: i32, height: i32) -> Self {
        Self {
            anchor,
            side: Side::Below,
            align: Align::Start,
            width,
            height,
            outside: Outside::Stops,
        }
    }

    #[must_use]
    pub const fn side(mut self, side: Side) -> Self {
        self.side = side;
        self
    }

    #[must_use]
    pub const fn align(mut self, align: Align) -> Self {
        self.align = align;
        self
    }

    #[must_use]
    pub const fn outside(mut self, outside: Outside) -> Self {
        self.outside = outside;
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PopoverStyle {
    pub radius: i32,
    pub face: u32,
    pub edge: u32,
    pub shadow: bool,
    /// The room between the anchor and the panel.
    pub gap: i32,
    /// The room the panel keeps from the window's edges where it can.
    pub margin: i32,
    pub padding: i32,
}

impl PopoverStyle {
    #[must_use]
    pub fn standard() -> Self {
        Self {
            radius: theme::role_radius() * 2,
            face: theme::role_dialog(),
            edge: theme::role_dialog_edge(),
            shadow: true,
            gap: 4,
            margin: theme::role_gap(),
            padding: theme::role_padding() + 4,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Placed {
    pub anchor: Rect,
    pub side: Option<Side>,
    pub panel: Rect,
    pub content: Rect,
    pub outside: Outside,
}

impl Placed {
    #[must_use]
    pub fn holds(&self, x: f64, y: f64) -> bool {
        self.panel.holds(x, y)
    }

    /// Everything the pop-over draws over, its shadow included: what has to
    /// be drawn again when it opens, changes or goes away.
    #[must_use]
    pub fn painted(&self) -> Rect {
        if self.panel.is_empty() {
            return Rect::EMPTY;
        }
        Rect::new(
            self.panel.x
                - seeddesk_ui::appearance::theme::with(|t| t.elevation.widgets.popover_spread),
            self.panel.y,
            self.panel.width
                + seeddesk_ui::appearance::theme::with(|t| t.elevation.widgets.popover_spread) * 2,
            self.panel.height
                + seeddesk_ui::appearance::theme::with(|t| t.elevation.widgets.popover_drop)
                + seeddesk_ui::appearance::theme::with(|t| t.elevation.widgets.popover_spread),
        )
    }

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
        Self {
            anchor: up(self.anchor),
            side: self.side,
            panel: up(self.panel),
            content: up(self.content),
            outside: self.outside,
        }
    }

    /// Every box **Point at...** can be asked about.
    pub fn areas(&self) -> impl Iterator<Item = Rect> {
        [self.panel, self.content]
            .into_iter()
            .filter(|rect| !rect.is_empty())
    }
}

/// Places the panel on the requested side if it fits, else the opposite side if it fits, else
/// whichever side has more room (shrunk to fit). Aligns along the anchor and clamps inside the
/// window with margin where space allows, keeping the panel inside even if the anchor is scrolled
/// out.
#[must_use]
pub fn place(spec: &Spec, window: Rect, style: &PopoverStyle) -> Placed {
    let anchor = spec.anchor;
    let vertical = spec.side.across();
    // Everything along two axes: the one the panel stands off its anchor on,
    // and the one it lines up with the anchor along.
    let span = |rect: Rect, off: bool| {
        if vertical == off {
            (rect.y, rect.bottom())
        } else {
            (rect.x, rect.right())
        }
    };
    let (off_window, along_window) = (span(window, true), span(window, false));
    let (off_anchor, along_anchor) = (span(anchor, true), span(anchor, false));
    let (off_size, along_size) = if vertical {
        (spec.height, spec.width)
    } else {
        (spec.width, spec.height)
    };
    let margin =
        |(low, high): (i32, i32), size: i32| style.margin.min(((high - low) - size).max(0) / 2);
    let off_margin = margin(off_window, off_size);
    let room = |side: Side| match side {
        Side::Below | Side::Right => off_window.1 - off_margin - (off_anchor.1 + style.gap),
        Side::Above | Side::Left => off_anchor.0 - style.gap - (off_window.0 + off_margin),
    };
    let opposite = spec.side.opposite();
    let side = if room(spec.side) >= off_size || room(spec.side) >= room(opposite) {
        spec.side
    } else {
        opposite
    };
    let off_size = off_size.min(room(side)).max(0);
    let off_from = match side {
        Side::Below | Side::Right => off_anchor.1 + style.gap,
        Side::Above | Side::Left => off_anchor.0 - style.gap - off_size,
    }
    .clamp(off_window.0, (off_window.1 - off_size).max(off_window.0));
    let along_size = along_size.min(along_window.1 - along_window.0).max(0);
    let along_margin = margin(along_window, along_size);
    let lined_up = match spec.align {
        Align::Start => along_anchor.0,
        Align::End => along_anchor.1 - along_size,
        Align::Centre => (along_anchor.0 + along_anchor.1 - along_size) / 2,
    };
    let first = along_window.0 + along_margin;
    let along_from = lined_up.clamp(
        first,
        (along_window.1 - along_margin - along_size).max(first),
    );
    let panel = if vertical {
        Rect::new(along_from, off_from, along_size, off_size)
    } else {
        Rect::new(off_from, along_from, off_size, along_size)
    };
    Placed {
        anchor,
        side: Some(side),
        panel,
        content: panel.inset(style.padding),
        outside: spec.outside,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Press {
    On,
    Away,
    Lands,
}

#[must_use]
pub fn press(placed: &Placed, x: f64, y: f64) -> Press {
    if placed.holds(x, y) {
        Press::On
    } else if placed.anchor.holds(x, y) || placed.outside == Outside::Stops {
        Press::Away
    } else {
        Press::Lands
    }
}

#[must_use]
pub fn closed_by(key: Key) -> bool {
    key == Key::Escape
}

pub const POPOVER_DRAW: WidgetSource = widget_source!(Draw);

pub const POPOVER_DEFINITION: WidgetSource = widget_source!(Definition);

/// The pop-over's shadow and panel. The window draws what stands on it into
/// [`Placed::content`] afterwards.
pub fn paint(canvas: &mut Canvas, placed: &Placed, style: &PopoverStyle) {
    if placed.panel.is_empty() {
        return;
    }
    canvas.cover(placed.panel);
    if style.shadow {
        shadow(canvas, placed.panel, style.radius);
    }
    let look = looks::widget()
        .rest(looks::colour(style.face))
        .edge(1, looks::colour(style.edge))
        .corners(looks::rounded(style.radius));
    looks::paint(canvas, 1.0, |canvas, theme| {
        skin::popup(canvas, theme, looks::area(placed.panel), &look);
    });
}

pub fn shadow(canvas: &mut Canvas, panel: Rect, radius: i32) {
    for spread in
        (1..=seeddesk_ui::appearance::theme::with(|t| t.elevation.widgets.popover_spread)).rev()
    {
        canvas.fill_rounded_faded(
            Rect::new(
                panel.x - spread,
                panel.y
                    + seeddesk_ui::appearance::theme::with(|t| t.elevation.widgets.popover_drop),
                panel.width + spread * 2,
                panel.height + spread,
            ),
            radius + spread,
            theme::role_scrim(),
            f64::from(seeddesk_ui::appearance::theme::with(|t| {
                t.elevation.widgets.popover_opacity
            })) / 1000.0,
        );
    }
}

/// Registers the pop-over for Point-at inspection when the point hits it and returns whether it
/// hit. The caller inspects child controls afterwards; points off the panel fall through to the
/// window.
pub fn inspect(
    hierarchy: &mut Hierarchy,
    placed: &Placed,
    name: impl Into<String>,
    x: f64,
    y: f64,
    sources: &[WidgetSource],
) -> bool {
    if !placed.holds(x, y) {
        return false;
    }
    hierarchy.push_rect(name, "popover", false, placed.panel, sources);
    true
}

#[cfg(test)]
mod tests {
    use super::{
        closed_by, inspect, paint, place, press, Align, Outside, Placed, PopoverStyle, Press, Side,
        Spec,
    };
    use crate::canvas::Canvas;
    use crate::geom::Rect;
    use crate::keys::Key;
    use crate::theme;
    use crate::widget::Hierarchy;

    const WINDOW: Rect = Rect::new(0, 0, 800, 600);

    fn placed(spec: Spec) -> Placed {
        place(&spec, WINDOW, &PopoverStyle::standard())
    }

    #[test]
    fn it_hangs_under_its_anchor_lined_up_with_it() {
        let style = PopoverStyle::standard();
        let anchor = Rect::new(100, 40, 120, 28);
        let under = placed(Spec::below(anchor, 300, 200));
        assert_eq!(under.side, Some(Side::Below));
        assert_eq!(under.panel, Rect::new(100, 68 + style.gap, 300, 200));
        assert_eq!(under.content, under.panel.inset(style.padding));
        let end = placed(Spec::below(anchor, 300, 200).align(Align::End));
        assert_eq!(end.panel.right(), anchor.right().max(300 + style.margin));
        let centred =
            placed(Spec::below(Rect::new(300, 40, 100, 28), 200, 100).align(Align::Centre));
        assert_eq!(centred.panel.centre_x(), 350);
    }

    #[test]
    fn it_goes_to_the_other_side_where_it_does_not_fit_and_stays_in_the_window() {
        let style = PopoverStyle::standard();
        let low = Rect::new(40, 500, 80, 30);
        let above = placed(Spec::below(low, 260, 300));
        assert_eq!(above.side, Some(Side::Above));
        assert_eq!(above.panel.bottom(), low.y - style.gap);
        assert_eq!(above.panel.height, 300);
        let middle = Rect::new(40, 320, 80, 30);
        let squeezed = placed(Spec::below(middle, 260, 500));
        assert_eq!(squeezed.side, Some(Side::Above), "more room above");
        assert_eq!(squeezed.panel.y, style.margin);
        assert!(squeezed.panel.height < 500);
        let near_the_right = placed(Spec::below(Rect::new(760, 40, 30, 30), 260, 100));
        assert_eq!(near_the_right.panel.right(), WINDOW.right() - style.margin);
        let beside = placed(Spec::below(Rect::new(700, 100, 40, 40), 200, 100).side(Side::Right));
        assert_eq!(beside.side, Some(Side::Left));
        assert_eq!(beside.panel.right(), 700 - style.gap);
        assert_eq!(beside.panel.y, 100, "level with its anchor's top");
        for anchor in [
            Rect::new(100, -400, 80, 30),
            Rect::new(100, 900, 80, 30),
            Rect::new(-500, 100, 80, 30),
        ] {
            for side in [Side::Below, Side::Above, Side::Right, Side::Left] {
                let placed = placed(Spec::below(anchor, 200, 150).side(side));
                assert_eq!(
                    WINDOW.intersect(placed.panel),
                    placed.panel,
                    "{anchor:?} {side:?}"
                );
            }
        }
        let tiny = place(
            &Spec::below(Rect::new(10, 10, 20, 20), 900, 900),
            Rect::new(0, 0, 120, 90),
            &style,
        );
        assert_eq!(
            Rect::new(0, 0, 120, 90).intersect(tiny.panel),
            tiny.panel,
            "a window smaller than it gets a smaller one"
        );
    }

    #[test]
    fn a_press_off_it_puts_it_away_and_lands_only_where_the_window_lets_it() {
        let anchor = Rect::new(100, 40, 120, 28);
        let stops = placed(Spec::below(anchor, 300, 200));
        let (x, y) = stops.panel.middle();
        assert_eq!(press(&stops, x, y), Press::On);
        let (x, y) = anchor.middle();
        assert_eq!(press(&stops, x, y), Press::Away, "the anchor closes it");
        assert_eq!(press(&stops, 700.0, 500.0), Press::Away);
        let lands = placed(Spec::below(anchor, 300, 200).outside(Outside::Lands));
        assert_eq!(press(&lands, 700.0, 500.0), Press::Lands);
        assert_eq!(
            press(&lands, x, y),
            Press::Away,
            "its anchor is never pressed again by the press that closes it"
        );
        assert!(closed_by(Key::Escape));
        assert!(!closed_by(Key::Enter) && !closed_by(Key::Character));
    }

    #[test]
    fn it_stands_on_the_dialog_face_with_a_shadow_below_and_beside_it() {
        let placed = placed(Spec::below(Rect::new(100, 40, 120, 28), 300, 200));
        let mut bytes = vec![0; 800 * 600 * 4];
        let mut canvas = Canvas::new(&mut bytes, 800, 600, 1);
        canvas.clear(0xff_ffffff);
        paint(&mut canvas, &placed, &PopoverStyle::standard());
        let panel = placed.panel;
        assert_eq!(
            canvas.pixel(panel.centre_x(), panel.centre_y()),
            theme::role_dialog()
        );
        assert_eq!(
            canvas.pixel(panel.centre_x(), panel.y),
            theme::role_dialog_edge()
        );
        let darker = |x: i32, y: i32| canvas.pixel(x, y) != 0xff_ffffff;
        assert!(darker(panel.centre_x(), panel.bottom() + 1), "below it");
        assert!(darker(panel.right() + 1, panel.centre_y()), "beside it");
        assert!(darker(panel.x - 1, panel.centre_y()), "on both sides");
        assert!(
            !darker(panel.centre_x(), panel.y - 2),
            "never over its anchor"
        );
        assert!(
            !darker(panel.centre_x(), panel.bottom() + 8),
            "and soon gone"
        );
        let painted = placed.painted();
        for y in 0..600 {
            for x in 0..800 {
                assert!(
                    painted.holds_pixel(x, y) || canvas.pixel(x, y) == 0xff_ffffff,
                    "({x}, {y}) is drawn outside what it says it paints"
                );
            }
        }
        crate::frame_png::keep(&bytes, 800, 600, 1);
    }

    #[test]
    fn point_at_names_it_and_leaves_the_rest_to_the_window() {
        let placed = placed(Spec::below(Rect::new(100, 40, 120, 28), 300, 200));
        let answer = |x: f64, y: f64| {
            let mut hierarchy = Hierarchy::new();
            let on = inspect(
                &mut hierarchy,
                &placed,
                "Colour picker",
                x,
                y,
                &[super::POPOVER_DRAW],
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
        let (x, y) = placed.panel.middle();
        assert_eq!(
            answer(x, y),
            (true, vec![("Colour picker".to_owned(), "popover")])
        );
        assert_eq!(answer(700.0, 500.0), (false, Vec::new()));
        let doubled = placed.scaled(2);
        assert_eq!(doubled.panel.x, placed.panel.x * 2);
        assert_eq!(doubled.content.width, placed.content.width * 2);
        assert_eq!(placed.areas().count(), 2);
    }
}
