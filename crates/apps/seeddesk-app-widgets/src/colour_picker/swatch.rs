//! Shared colour swatch: pure face colour over a checkerboard when translucent (so it remains
//! distinguishable on dark windows), a chosen ring with light outer and dark inner lines (visible
//! on black and white), and a bottom hue band when opens_picker is set.

use seeddesk_ui::ButtonState;

use crate::canvas::Canvas;
use crate::geom::Rect;
use crate::theme;
use crate::widget::{WidgetInteractionState, WidgetSource};
use crate::widget_source;

pub const DRAW: WidgetSource = widget_source!(Draw);

/// The role a **Point at...** answer and an inventory give a swatch.
pub const ROLE: &str = "swatch";

/// The two greys of the pattern a transparent colour stands on.
#[allow(dead_code)] // Compiled Original fallback.
const CHECK_LIGHT: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .colour_picker_swatch_check_light
    .argb();
#[allow(dead_code)] // Compiled Original fallback.
const CHECK_DARK: u32 = seeddesk_ui::appearance::theme::widgets::WidgetPalette::ORIGINAL
    .colour_picker_swatch_check_dark
    .argb();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SwatchStyle {
    pub radius: i32,
    /// The edge round it at rest, how thick that is, and the edge under the
    /// pointer. A thickness of nothing draws the colour alone.
    pub edge: u32,
    pub edge_width: i32,
    pub hovered_edge: u32,
    pub chosen_edge: u32,
    pub chosen_width: i32,
    pub chosen_inner: u32,
    pub disabled_edge: u32,
}

impl SwatchStyle {
    #[must_use]
    pub fn standard() -> Self {
        Self {
            radius: theme::role_radius(),
            edge: theme::role_button_edge(),
            edge_width: 1,
            hovered_edge: theme::role_text_muted(),
            chosen_edge: theme::role_text_strong(),
            chosen_width: 2,
            chosen_inner: theme::role_background(),
            disabled_edge: theme::role_divider(),
        }
    }

    /// Non-interactive colour legend swatch (e.g. for a graph line): square and borderless since it
    /// is read, not pressed.
    #[must_use]
    pub fn key() -> Self {
        Self {
            radius: seeddesk_ui::appearance::theme::with(|t| {
                t.shape.widgets.colour_picker_swatch_radius
            }),
            edge_width: 0,
            chosen_width: 0,
            ..Self::standard()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    pub chosen: bool,
    pub state: ButtonState,
    pub opens_picker: bool,
}

impl Look {
    pub const IDLE: Self = Self {
        chosen: false,
        state: ButtonState::Idle,
        opens_picker: false,
    };

    #[must_use]
    pub const fn new(chosen: bool, state: ButtonState) -> Self {
        Self {
            chosen,
            state,
            opens_picker: false,
        }
    }

    #[must_use]
    pub const fn opening_picker(self) -> Self {
        Self {
            opens_picker: true,
            ..self
        }
    }
}

/// Draws a swatch for an ARGB colour (alpha triggers the checkerboard background) using look and
/// style.
pub fn swatch(canvas: &mut Canvas, area: Rect, colour: u32, look: Look, style: &SwatchStyle) {
    if area.is_empty() {
        return;
    }
    let ringed = look.chosen && style.chosen_width > 0;
    let width = if ringed {
        style.chosen_width
    } else {
        style.edge_width
    }
    .clamp(0, area.width.min(area.height) / 2);
    if width > 0 {
        canvas.fill_rounded(area, style.radius, edge_of(look, style));
    }
    let mut face = area.inset(width);
    let mut radius = (style.radius - width).max(0);
    if ringed && width > 0 {
        // The dark line inside the light ring: one of the two shows against
        // any colour at all.
        canvas.fill_rounded(face, radius, style.chosen_inner);
        face = face.inset(1);
        radius = (radius - 1).max(0);
    }
    colour_in(canvas, face, radius, colour);
    if look.state == ButtonState::Disabled {
        canvas.fill_rounded_faded(face, radius, theme::role_button_disabled(), 0.6);
    }
    if look.opens_picker {
        every_hue(canvas, face);
    }
}

fn colour_in(canvas: &mut Canvas, face: Rect, radius: i32, colour: u32) {
    if face.is_empty() {
        return;
    }
    let alpha = colour >> 24;
    if alpha == 0xff {
        canvas.fill_rounded(face, radius, colour);
        return;
    }
    canvas.fill_rounded(face, radius, role_check_light());
    // Three checks each way, so all four corners are light ones and the dark
    // ones never cut a rounded corner square.
    let column = |index: i32| face.x + face.width * index / 3;
    let row = |index: i32| face.y + face.height * index / 3;
    for down in 0..3 {
        for across in 0..3 {
            if (down + across) % 2 == 1 {
                canvas.fill(
                    Rect::new(
                        column(across),
                        row(down),
                        column(across + 1) - column(across),
                        row(down + 1) - row(down),
                    ),
                    role_check_dark(),
                );
            }
        }
    }
    if alpha > 0 {
        canvas.fill_rounded_faded(face, radius, colour | 0xff00_0000, f64::from(alpha) / 255.0);
        // theme-ratchet: content
    }
}

fn every_hue(canvas: &mut Canvas, face: Rect) {
    let height = (face.height / 5).max(2);
    let band = Rect::new(
        face.x + 2,
        face.bottom() - height - 2,
        (face.width - 4).max(0),
        height,
    );
    for step in 0..band.width {
        let degrees = f64::from(step) / f64::from(band.width) * 360.0;
        canvas.fill(
            Rect::new(band.x + step, band.y, 1, band.height),
            super::opaque(super::Picker::hue_at(degrees)),
        );
    }
}

/// What a swatch of `colour` is called: its six hexadecimal digits, the way a
/// person types one into a picker, or that it is no colour at all.
#[must_use]
pub fn name(colour: u32) -> String {
    if colour >> 24 == 0 {
        return crate::localization::text("nothing at all").to_owned();
    }
    let [_, red, green, blue] = colour.to_be_bytes();
    seeddesk_ui::appearance::hex_rgb([red, green, blue])
}

#[must_use]
pub fn interaction(chosen: Option<bool>, enabled: bool) -> WidgetInteractionState {
    WidgetInteractionState {
        interactive: true,
        enabled,
        supports_press: enabled,
        focused: None,
        checked: None,
        selected: chosen,
        expanded: None,
    }
}

#[must_use]
pub fn edge_of(look: Look, style: &SwatchStyle) -> u32 {
    match (look.chosen, look.state) {
        (true, _) if style.chosen_width > 0 => style.chosen_edge,
        (_, ButtonState::Disabled) => style.disabled_edge,
        (_, ButtonState::Hovered | ButtonState::Pressed) => style.hovered_edge,
        _ => style.edge,
    }
}

/// The current theme's check light; `CHECK_LIGHT` keeps Original available.
fn role_check_light() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| {
        t.palette.widgets.colour_picker_swatch_check_light.argb()
    })
}
/// The current theme's check dark; `CHECK_DARK` keeps Original available.
fn role_check_dark() -> u32 {
    seeddesk_ui::appearance::theme::with(|t| {
        t.palette.widgets.colour_picker_swatch_check_dark.argb()
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_harness::TestFrame;
    use seeddesk_ui::hover_tint_argb;

    const RED: u32 = 0xffd0_3030;

    fn painted(colour: u32, look: Look, style: &SwatchStyle) -> (TestFrame, Rect) {
        let area = Rect::new(10, 6, 28, 28);
        let frame = TestFrame::paint(60, 40, Some(theme::role_chrome()), |canvas| {
            swatch(canvas, area, colour, look, style);
        })
        .keep();
        (frame, area)
    }

    #[test]
    fn the_face_is_the_colour_and_the_edge_says_the_rest() {
        let style = SwatchStyle::standard();
        for look in [
            Look::IDLE,
            Look::new(false, ButtonState::Hovered),
            Look::new(false, ButtonState::Pressed),
            Look::new(true, ButtonState::Idle),
            Look::new(true, ButtonState::Hovered),
        ] {
            let (bytes, area) = painted(RED, look, &style);
            assert_eq!(
                bytes.pixel(area.centre_x(), area.centre_y()),
                RED,
                "{look:?}"
            );
            assert_eq!(
                bytes.pixel(area.centre_x(), area.y),
                edge_of(look, &style),
                "{look:?}"
            );
        }
        assert_ne!(
            hover_tint_argb(RED),
            RED,
            "a tint would have changed the colour"
        );
        let (bytes, area) = painted(RED, Look::new(true, ButtonState::Idle), &style);
        assert_eq!(
            bytes.pixel(area.centre_x(), area.y + style.chosen_width),
            style.chosen_inner,
            "the chosen ring has a dark line inside it"
        );
        let (bytes, area) = painted(RED, Look::new(false, ButtonState::Disabled), &style);
        assert_ne!(bytes.pixel(area.centre_x(), area.centre_y()), RED);
    }

    #[test]
    fn a_transparent_colour_stands_on_the_checked_pattern() {
        let style = SwatchStyle::standard();
        let (bytes, area) = painted(0x0000_0000, Look::IDLE, &style);
        let face = area.inset(1);
        let third = face.width / 3;
        assert_eq!(
            bytes.pixel(face.x + third / 2 + 1, face.y + third / 2 + 1),
            CHECK_LIGHT
        );
        assert_eq!(bytes.pixel(face.centre_x(), face.y + third / 2), CHECK_DARK);
        assert_eq!(bytes.pixel(face.centre_x(), face.centre_y()), CHECK_LIGHT);
        let (half, _) = painted(0x80ff_0000, Look::IDLE, &style);
        let over_light = half.pixel(face.centre_x(), face.centre_y());
        assert_ne!(over_light, CHECK_LIGHT);
        assert_ne!(over_light, 0xffff_0000);
        assert_eq!(over_light >> 24, 0xff);
    }

    #[test]
    fn the_swatch_that_opens_the_picker_carries_every_hue_along_its_foot() {
        let style = SwatchStyle::standard();
        let (bytes, area) = painted(RED, Look::IDLE.opening_picker(), &style);
        let foot = area.bottom() - 4;
        let hues: std::collections::BTreeSet<u32> = (area.x + 3..area.right() - 3)
            .map(|x| bytes.pixel(x, foot))
            .collect();
        assert!(hues.len() > 8, "{hues:x?}");
        let (plain, _) = painted(RED, Look::IDLE, &style);
        assert_eq!(plain.pixel(area.centre_x(), foot), RED);
    }

    #[test]
    fn a_key_is_the_colour_alone() {
        let (bytes, area) = painted(RED, Look::IDLE, &SwatchStyle::key());
        for (x, y) in [(area.x, area.y), (area.right() - 1, area.bottom() - 1)] {
            assert_eq!(bytes.pixel(x, y), RED);
        }
        assert_eq!(bytes.pixel(area.x - 1, area.y), theme::role_chrome());
    }

    #[test]
    fn a_swatch_is_named_by_its_digits_and_reports_whether_it_is_chosen() {
        assert_eq!(
            name(0xff12_ab09),
            seeddesk_ui::appearance::hex_rgb([0x12, 0xab, 0x09])
        );
        assert_eq!(name(0x0012_ab09), "nothing at all");
        let state = interaction(Some(true), true);
        assert!(state.interactive && state.supports_press);
        assert_eq!(state.selected, Some(true));
        assert!(!interaction(None, false).supports_press);
    }
}
