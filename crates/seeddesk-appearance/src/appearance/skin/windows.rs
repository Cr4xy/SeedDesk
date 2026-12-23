//! The skins of what the desktop draws around windows and along the screen:
//! the bar and its buttons, a window's title bar and its buttons, and the
//! ring round the window holding the keyboard.
//!
//! Each kind's painter matches the variant its surface resolves ([`Kind::variant_for`]) against
//! every variant it carries ([`Kind::variants`]), standard last; a kind that carries standard
//! alone matches nothing else.
#![allow(clippy::match_single_binding)]

use super::super::high_contrast;
use super::super::theme::layout::{ArtSide, Side};
use super::super::theme::{Color, TextStyle, Theme};
use super::controls::face;
use super::recipe::{self, drawn, Framed, Subject, Titled};
use super::{Area, Corners, Fill, Icon, Kind, Look, Painter, Part, Shaped, State};

pub fn bar(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look) {
    let subject = Subject::new(Kind::Bar, std::slice::from_ref(&area), look, State::REST);
    let mut standard = |painter: &mut dyn Painter| bar_variant(painter, look, area);
    if !drawn(painter, theme, &subject, Some(&mut standard)) {
        bar_variant(painter, look, area);
    }
}

/// What a bar's painting lays over `slot` beyond its ground, read from a recording of it (`drawn`)
/// over the bar `area`, whether a built-in skin or a theme's recipe drew it: one layer for each
/// thing painted there, in the order it was painted, each holding every colour it shows. Whatever
/// stands in the slot is read against the ground under every one of these layers, as far as each
/// may cover it. Opaque trim lying wholly within the outer or inner fifth of the bar's depth is left
/// out, as nothing stands on that.
///
/// Nothing is answered where the slot has no opaque ground of its own — a recipe that never draws
/// the standard bar lays only a clear one — or where a picture or a blur, whose colours are not
/// known, stands over it.
#[must_use]
pub fn bar_surface_over(drawn: &[super::Op], area: Area, slot: Area) -> Option<Vec<Vec<Color>>> {
    use super::Op;
    let across = area.width >= area.height;
    let (low, high) = if across {
        (area.y, area.bottom())
    } else {
        (area.x, area.right())
    };
    let trim = (high - low) / 5;
    // Whether `laid`, opaque, is a trim along one of the bar's long edges.
    let is_trim = |laid: Area| {
        let (from, to) = if across {
            (laid.y, laid.bottom())
        } else {
            (laid.x, laid.right())
        };
        (from >= low && to <= low + trim) || (from >= high - trim && to <= high)
    };
    let meets = |laid: Area| {
        laid.x < slot.right()
            && laid.right() > slot.x
            && laid.y < slot.bottom()
            && laid.bottom() > slot.y
    };
    let bounds = |points: &[super::Point], width: f32| {
        let reach = width.max(0.0) / 2.0;
        let (mut left, mut top, mut right, mut bottom) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for point in points {
            left = left.min(point.x - reach);
            top = top.min(point.y - reach);
            right = right.max(point.x + reach);
            bottom = bottom.max(point.y + reach);
        }
        if left > right || top > bottom {
            return Area::new(0, 0, 0, 0);
        }
        let (x, y) = (left.floor() as i32, top.floor() as i32);
        Area::new(x, y, right.ceil() as i32 - x, bottom.ceil() as i32 - y)
    };
    let covers = |laid: Area| {
        laid.x <= slot.x
            && laid.right() >= slot.right()
            && laid.y <= slot.y
            && laid.bottom() >= slot.bottom()
    };
    let mut grounded = false;
    let mut layers = Vec::new();
    for op in drawn {
        let (part, laid, colors) = match op {
            Op::Backdrop(part, laid, _, blur, color)
                if *part != Part::Ground && meets(*laid) && *blur > 0.0 && color.alpha() < 255 =>
            {
                return None;
            }
            Op::Fill(part, laid, color)
            | Op::Backdrop(part, laid, _, _, color)
            | Op::Text(part, laid, _, color, _)
            | Op::Icon(part, laid, _, color) => (*part, *laid, vec![*color]),
            Op::Shaped(part, shaped) => {
                let mut colors = match shaped.fill {
                    Fill::Solid(color) => vec![color],
                    Fill::Linear { colors, .. } | Fill::Radial { colors, .. } => colors.to_vec(),
                };
                colors.extend(shaped.edge.map(|edge| edge.color));
                let reach = shaped.glow.map_or(0, |glow| {
                    let offset = glow.offset[0].abs().max(glow.offset[1].abs());
                    (offset + glow.spread.max(0.0) + glow.blur).ceil() as i32
                });
                colors.extend(shaped.glow.map(|glow| glow.color));
                let laid = Area::new(
                    shaped.area.x - reach,
                    shaped.area.y - reach,
                    shaped.area.width + 2 * reach,
                    shaped.area.height + 2 * reach,
                );
                (*part, laid, colors)
            }
            Op::Polygon(part, points, color) => (*part, bounds(points, 0.0), vec![*color]),
            Op::Stroke(part, from, to, width, color) => {
                (*part, bounds(&[*from, *to], *width), vec![*color])
            }
            Op::Image(part, laid, ..) => {
                if *part != Part::Ground && meets(*laid) {
                    return None;
                }
                continue;
            }
        };
        if part == Part::Ground {
            // The face a press lands on: opaque, and under the whole slot.
            let face = match op {
                Op::Fill(_, laid, color) => Some((*laid, *color)),
                Op::Shaped(_, shaped) => shaped.fill.solid().map(|color| (shaped.area, color)),
                _ => None,
            };
            grounded |= face.is_some_and(|(laid, color)| color.alpha() == 255 && covers(laid));
            continue;
        }
        let opaque = colors.iter().all(|color| color.alpha() == 255);
        if !meets(laid) || (opaque && is_trim(laid)) {
            continue;
        }
        let shown = colors
            .into_iter()
            .filter(|color| color.alpha() > 0)
            .collect::<Vec<_>>();
        if !shown.is_empty() {
            layers.push(shown);
        }
    }
    grounded.then_some(layers)
}

fn bar_variant(painter: &mut dyn Painter, look: &Look, area: Area) {
    let Some(shaped) = look.shaped(area, State::REST) else {
        return;
    };
    painter.part(Part::Ground);
    if !shaped.is_plain() {
        painter.shaped(&shaped);
    } else if let Some(face_color) = shaped.fill.solid() {
        painter.fill(area, face_color);
        if let Some(edge) = look.edge {
            painter.part(Part::Edge);
            painter.fill(
                Area {
                    height: edge.width as i32,
                    ..area
                },
                edge.color,
            );
        }
    }
}

pub fn bar_button(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look, state: State) {
    let look = &painter.settle(Kind::BarButton, area, look, state);
    let subject = Subject::new(Kind::BarButton, std::slice::from_ref(&area), look, state);
    let mut standard =
        |painter: &mut dyn Painter| bar_button_variant(painter, theme, area, look, state);
    if !drawn(painter, theme, &subject, Some(&mut standard)) {
        bar_button_variant(painter, theme, area, look, state);
    }
}

fn bar_button_variant(
    painter: &mut dyn Painter,
    theme: &Theme,
    area: Area,
    look: &Look,
    state: State,
) {
    match Kind::BarButton.variant_for(theme, look) {
        _ => face(painter, area, look, state),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TitleControl {
    pub area: Area,
    pub icon: Icon,
    pub look: Look,
    pub state: State,
}

/// Draw the bottom line over the buttons so full-height buttons do not clip it.
pub fn title_bar(
    painter: &mut dyn Painter,
    theme: &Theme,
    area: Area,
    look: &Look,
    controls: &[TitleControl],
    marks: bool,
) {
    title_bar_live(
        painter,
        theme,
        area,
        look,
        controls,
        marks,
        &TitleLive::NONE,
    );
}

pub const MAX_TITLE_ACTIVITY: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TitleLive<'a> {
    pub focused: bool,
    /// What the bar's words are drawn in; the first button's mark where
    /// unset.
    pub ink: Option<Color>,
    /// The light a lamp, a sweep or a glow on the bar is drawn in: the
    /// colour of the ring round the window holding the keyboard. The ink
    /// where unset.
    pub light: Option<Color>,
    pub code: Option<u32>,
    /// Oldest-first screen activity samples (0-255); only the newest MAX_TITLE_ACTIVITY entries are
    /// traced.
    pub activity: &'a [u8],
    /// How far across the bar a passing line of light has come, from 0 to
    /// 1, while one passes.
    pub scan: Option<f32>,
}

impl TitleLive<'_> {
    pub const NONE: Self = Self {
        focused: false,
        ink: None,
        light: None,
        code: None,
        activity: &[],
        scan: None,
    };
}

/// Draws the standard plate, buttons, and line before a recipe's art beneath marks. High contrast
/// draws the plain bar because art and readouts become edges and noise.
pub fn title_bar_live(
    painter: &mut dyn Painter,
    theme: &Theme,
    area: Area,
    look: &Look,
    controls: &[TitleControl],
    marks: bool,
    live: &TitleLive<'_>,
) {
    if !title_plate(painter, theme, area, look, controls) {
        return;
    }
    // Only Shell window chrome gets a recipe's art; Mutator panels borrow this plate.
    if !high_contrast() && look.family == super::Family::Shell {
        let ink = live
            .ink
            .or_else(|| controls.first().map(|control| control.look.mark))
            .or(look.edge.map(|edge| edge.color))
            .unwrap_or(look.mark);
        let light = live.light.unwrap_or(ink);
        // Beside the buttons, whose faces are down already and stay as they are.
        let (clear, room_at_left) = title_clear(theme, area, controls);
        let lit = Look {
            mark: ink,
            focus: None,
            ..*look
        };
        let subject = Subject {
            accent: Some(light),
            title: Some(Titled {
                bar: area,
                live,
                buttons: !controls.is_empty(),
                marks,
                room_at_left,
            }),
            ..Subject::new(
                Kind::TitleBar,
                std::slice::from_ref(&clear),
                &lit,
                State::REST.focused(live.focused),
            )
        };
        drawn(painter, theme, &subject, None);
    }
    if marks {
        for control in controls {
            title_button_mark(painter, theme, control);
        }
    }
}

/// The bar less the run of its buttons, at whichever end they stand, and whether the room its art
/// keeps stands at the left end of that: beside the buttons or away from them, as the theme's
/// layout says. A bar too narrow for its buttons keeps them on the side they would stand at.
fn title_clear(theme: &Theme, area: Area, controls: &[TitleControl]) -> (Area, bool) {
    let layout = theme.layout.title_bar;
    let start = controls.iter().map(|control| control.area.x).min();
    let end = controls.iter().map(|control| control.area.right()).max();
    let (clear, buttons_left) = match start.zip(end) {
        None => (area, layout.buttons_side == Side::Left),
        Some((start, end)) if start <= area.x => (
            Area {
                x: end,
                width: area.right().saturating_sub(end).max(0),
                ..area
            },
            true,
        ),
        Some((start, _)) => (
            Area {
                width: start.saturating_sub(area.x).max(0),
                ..area
            },
            false,
        ),
    };
    (clear, buttons_left == (layout.art_side == ArtSide::Buttons))
}

fn title_plate(
    painter: &mut dyn Painter,
    theme: &Theme,
    area: Area,
    look: &Look,
    controls: &[TitleControl],
) -> bool {
    let Some(shaped) = look.shaped(area, State::REST) else {
        return false;
    };
    let plain = shaped.is_plain();
    painter.part(Part::Ground);
    painter.shaped(&Shaped {
        edge: None,
        ..shaped
    });
    for control in controls {
        let mut control = *control;
        if !plain {
            // Match outer plate corners on touching controls so their face does not fill cut
            // corners.
            let touches = [
                control.area.x == area.x && control.area.y == area.y,
                control.area.right() == area.right() && control.area.y == area.y,
                control.area.right() == area.right() && control.area.bottom() == area.bottom(),
                control.area.x == area.x && control.area.bottom() == area.bottom(),
            ];
            for (index, touches) in touches.into_iter().enumerate() {
                if touches {
                    control.look.corners.0[index] = shaped.corners.0[index];
                }
            }
        }
        title_button_face(painter, theme, &control);
    }
    if !plain && shaped.edge.is_some() {
        // Redraw perimeter edge over controls so their faces do not break the frame outline.
        painter.part(Part::Edge);
        painter.shaped(&Shaped {
            fill: Fill::Solid(Color::TRANSPARENT),
            glow: None,
            ..shaped
        });
    }
    if let (true, Some(edge)) = (plain, look.edge) {
        painter.part(Part::Edge);
        let height = edge.width as i32;
        painter.fill(
            Area {
                y: area.bottom() - height,
                height,
                ..area
            },
            edge.color,
        );
    }
    true
}

/// Threshold above single clock/bar ticks so idle screens stay unlit.
pub(super) const READOUT_BUSY: u8 = 16;
const READOUT_CODE_CHARS: usize = 5;

/// Logical-pixel width reserved beside window controls (0 on narrow bars to keep the name). Static
/// ornaments never start the readout animation clock.
#[must_use]
pub fn title_art_width(theme: &Theme, look: &Look, width: i32) -> i32 {
    if look.family == super::Family::Shell && Kind::TitleBar.recipe(theme).is_some() {
        recipe::reserved_width(theme, look, width)
    } else {
        title_readout_width(theme, look)
    }
}

/// The widest room a title bar's live readings take; nothing for a bar that shows none, and
/// always something for one that does, also where they need no room of their own.
#[must_use]
pub fn title_readout_width(theme: &Theme, look: &Look) -> i32 {
    if look.family == super::Family::Shell {
        if let Some(recipe) = Kind::TitleBar.recipe(theme) {
            return if recipe.is_live() {
                recipe::reserved_width(theme, look, i32::MAX).max(1)
            } else {
                0
            };
        }
    }
    0
}

pub(super) fn readout_style(theme: &Theme) -> TextStyle {
    let detail = theme.typography.shell.detail;
    TextStyle::new(
        (detail.size * 0.85).max(8.0),
        ((detail.line_height as f32) * 0.85).round() as i32,
    )
}

/// How wide a readout's code is: a fixed-width face sets each character in
/// about six tenths of its size.
pub(super) fn readout_code_width(theme: &Theme) -> i32 {
    (readout_style(theme).size * 0.62 * READOUT_CODE_CHARS as f32).ceil() as i32
}

pub(super) fn readout_code(code: u32) -> String {
    format!("{:02X}·{:02X}", (code >> 8) & 0xff, code & 0xff)
}

/// A well-stirred number for `seed`, so art placed by it looks scattered
/// yet stands the same in every frame.
pub(super) const fn scattered(seed: u32) -> u32 {
    let mut value = seed.wrapping_mul(0x9e37_79b9) ^ 0x85eb_ca6b;
    value ^= value >> 15;
    value = value.wrapping_mul(0x2c1b_3c6d);
    value ^= value >> 12;
    value
}

pub fn title_button(painter: &mut dyn Painter, theme: &Theme, control: &TitleControl) {
    title_button_face(painter, theme, control);
    title_button_mark(painter, theme, control);
}

fn title_button_face(painter: &mut dyn Painter, theme: &Theme, control: &TitleControl) {
    let look = painter.settle(
        Kind::TitleButton,
        control.area,
        &control.look,
        control.state,
    );
    let subject = Subject {
        icon: Some(control.icon),
        ..Subject::new(
            Kind::TitleButton,
            std::slice::from_ref(&control.area),
            &look,
            control.state,
        )
    };
    let mut standard = |painter: &mut dyn Painter| {
        title_button_standard(painter, control, &look);
    };
    if !drawn(painter, theme, &subject, Some(&mut standard)) {
        title_button_standard(painter, control, &look);
    }
}

fn title_button_standard(painter: &mut dyn Painter, control: &TitleControl, look: &Look) {
    face(painter, control.area, look, control.state);
}

fn title_button_mark(painter: &mut dyn Painter, theme: &Theme, control: &TitleControl) {
    match Kind::TitleButton.variant_for(theme, &control.look) {
        _ => {
            painter.part(Part::Mark);
            painter.icon(control.area, control.icon, control.look.mark);
        }
    }
}

/// Draws four non-overlapping focus bands outside window (top/bottom span corners, left/right fit
/// between) so client pixels are preserved; casts any glow under all four bands.
pub fn focus_border(
    painter: &mut dyn Painter,
    theme: &Theme,
    window: Area,
    reach: i32,
    look: &Look,
) {
    if look.rest.is_none() {
        return;
    }
    let bands = focus_bands(window, reach);
    let subject = Subject {
        frame: Some(Framed {
            outer: frame_around(window, reach),
            depth: reach,
        }),
        ..Subject::new(Kind::FocusBorder, &bands, look, State::REST)
    };
    let mut standard = |painter: &mut dyn Painter| {
        focus_border_variant(painter, theme, window, reach, look);
    };
    if !drawn(painter, theme, &subject, Some(&mut standard)) {
        focus_border_variant(painter, theme, window, reach, look);
    }
}

fn focus_border_variant(
    painter: &mut dyn Painter,
    theme: &Theme,
    window: Area,
    reach: i32,
    look: &Look,
) {
    let Some(color) = look.rest else {
        return;
    };
    let bands = focus_bands(window, reach);
    painter.part(Part::Edge);
    if let Some(glow) = look.glow {
        for band in bands.iter().filter(|band| !band.is_empty()) {
            painter.glow(*band, Corners::SQUARE, glow);
        }
    }
    // The shell assigns contrast after clipping, when each solid has lost
    // its part. Its edge threshold is two logical pixels. Split a wide
    // ring across its depth so both halves receive edge ink, including
    // the ends of brackets. The shell allows four pixels for the ring.
    let edge = 2 * painter.unit();
    let divide =
        reach > edge && high_contrast() && theme.name != super::super::theme::ORIGINAL_NAME;
    for mut band in bands.into_iter().filter(|band| !band.is_empty()) {
        if divide && band.width.min(band.height) > edge {
            if band.width <= band.height {
                painter.fill(
                    Area {
                        width: edge,
                        ..band
                    },
                    color,
                );
                band.x += edge;
                band.width -= edge;
            } else {
                painter.fill(
                    Area {
                        height: edge,
                        ..band
                    },
                    color,
                );
                band.y += edge;
                band.height -= edge;
            }
        }
        painter.fill(band, color);
    }
}

const fn frame_around(window: Area, reach: i32) -> Area {
    Area {
        x: window.x - reach,
        y: window.y - reach,
        width: window.width + 2 * reach,
        height: window.height + 2 * reach,
    }
}

#[must_use]
pub fn focus_bands(window: Area, reach: i32) -> [Area; 4] {
    [
        Area {
            x: window.x - reach,
            y: window.y - reach,
            width: window.width + 2 * reach,
            height: reach,
        },
        Area {
            x: window.x - reach,
            y: window.bottom(),
            width: window.width + 2 * reach,
            height: reach,
        },
        Area {
            x: window.x - reach,
            y: window.y,
            width: reach,
            height: window.height,
        },
        Area {
            x: window.right(),
            y: window.y,
            width: reach,
            height: window.height,
        },
    ]
}
