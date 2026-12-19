//! The skins of what the desktop draws around windows and along the screen:
//! the bar and its buttons, a window's title bar and its buttons, and the
//! ring round the window holding the keyboard.
//!
//! Each kind's painter matches the variant the theme chooses against every
//! variant it carries ([`Kind::variants`]), standard last; a kind that
//! carries standard alone matches nothing else yet.
#![allow(clippy::match_single_binding)]

use super::super::high_contrast;
use super::super::motion::blend;
use super::super::theme::{Color, FaceRole, TextStyle, Theme};
use super::controls::face;
use super::covers::corner_brackets;
use super::vitrail;
use super::{
    Align, Area, Corners, Fill, Glow, Icon, Kind, Look, Painter, Part, Shaped, State, Text,
    BRACKETS, KINTSUGI, READOUT, TAPE, VITRAIL, WALNUT,
};

pub fn bar(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look) {
    let variant = Kind::Bar.variant_for(theme, look);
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
    } else {
        return;
    }
    if variant == VITRAIL {
        vitrail::bar_overlay(painter, theme, area, look);
    } else if variant == super::WOVEN && area.width >= area.height {
        // The clock uses both lines up to the very edge at 130% text.
        // End the binding before it, leaving vertical bars plain too.
        let strip = Area {
            width: area.width - (area.width / 3).min(144 * painter.unit()),
            ..area
        };
        super::woven::binding(painter, theme, strip, look, false);
    }
}

pub fn bar_button(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look, state: State) {
    let look = &painter.settle(Kind::BarButton, area, look, state);
    match Kind::BarButton.variant_for(theme, look) {
        super::WOVEN => {
            face(painter, area, look, state);
            super::woven::hem(painter, theme, area, look, state);
        }
        VITRAIL => {
            face(painter, area, look, state);
            vitrail::bar_button_overlay(painter, theme, area, look, state);
        }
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

/// Draws the standard plate, buttons, and line before variant art beneath marks. High contrast
/// draws the plain bar because grain, tape, and readouts become edges and noise.
pub fn title_bar_live(
    painter: &mut dyn Painter,
    theme: &Theme,
    area: Area,
    look: &Look,
    controls: &[TitleControl],
    marks: bool,
    live: &TitleLive<'_>,
) {
    let variant = Kind::TitleBar.variant_for(theme, look);
    if !title_plate(painter, theme, area, look, controls) {
        return;
    }
    // Only Shell window chrome gets variant art; Mutator panels borrow this plate.
    if !high_contrast() && look.family == super::Family::Shell {
        let ink = live
            .ink
            .or_else(|| controls.first().map(|control| control.look.mark))
            .or(look.edge.map(|edge| edge.color))
            .unwrap_or(look.mark);
        let light = live.light.unwrap_or(ink);
        let face = look.rest.unwrap_or(Color::TRANSPARENT);
        let right = controls
            .iter()
            .map(|control| control.area.x)
            .min()
            .unwrap_or(area.right());
        let art = TitleArt {
            area,
            face,
            ink,
            light,
            edge: look.edge.map(|edge| edge.color),
            right,
            marks,
        };
        match variant {
            READOUT => readout(painter, theme, &art, live),
            TAPE => tape(painter, &art, live),
            super::SEIGAIHA if !controls.is_empty() => seigaiha(painter, &art, live.focused),
            WALNUT => walnut(painter, &art, live),
            KINTSUGI => kintsugi(painter, &art, live),
            super::WOVEN if marks => {
                super::woven::binding(painter, theme, area, look, live.focused)
            }
            VITRAIL => vitrail_title(painter, theme, &art, look.corners, live),
            _ => {}
        }
    }
    if marks {
        for control in controls {
            title_button_mark(painter, theme, control);
        }
    }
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

struct TitleArt {
    area: Area,
    face: Color,
    ink: Color,
    light: Color,
    edge: Option<Color>,
    /// Where the buttons begin: art never reaches under them.
    right: i32,
    marks: bool,
}

const READOUT_LAMP: i32 = 4;
const READOUT_GAP: i32 = 6;
const READOUT_BAR: i32 = 2;
const READOUT_BAR_GAP: i32 = 1;
/// Threshold above single clock/bar ticks so idle screens stay unlit.
const READOUT_BUSY: u8 = 16;
const READOUT_CODE_CHARS: usize = 5;

const WAVE_STRIP: i32 = 94;
const WAVE_MIN_WIDTH: i32 = 300;

/// Logical-pixel width reserved beside window controls (0 on narrow bars to keep the name). Static
/// ornaments never start the readout animation clock.
#[must_use]
pub fn title_art_width(theme: &Theme, look: &Look, width: i32) -> i32 {
    if width >= WAVE_MIN_WIDTH
        && look.family == super::Family::Shell
        && Kind::TitleBar.variant_for(theme, look) == super::SEIGAIHA
        && !high_contrast()
    {
        WAVE_STRIP
    } else {
        title_readout_width(theme, look)
    }
}

/// Layers disks masked by plate colour to draw a setting sun and crests inside the strip cleared by
/// the label and chat badge.
fn seigaiha(painter: &mut dyn Painter, art: &TitleArt, focused: bool) {
    let unit = painter.unit();
    let area = art.area;
    if !art.marks
        || area.width < WAVE_MIN_WIDTH * unit
        || area.height < 26 * unit
        || art.right - area.x < WAVE_STRIP * unit
    {
        return;
    }
    let centre = art.right - WAVE_STRIP * unit / 2;
    let water = area.y + area.height / 2 + 2 * unit;
    let ink = blend(art.face, art.ink, if focused { 0.91 } else { 0.52 });
    let sun = if focused {
        art.light
    } else {
        blend(art.face, art.ink, 0.36)
    };
    painter.part(Part::State);
    let mut disk = |x: i32, y: i32, radius: i32, color: Color| {
        let r = radius * unit;
        painter.shaped(&Shaped {
            corners: Corners::all(super::Corner::Round(radius as f32)),
            ..Shaped::plain(
                Area::new(centre + x * unit - r, water + y * unit - r, 2 * r, 2 * r),
                color,
            )
        });
    };
    disk(9, -7, 7, sun);
    for (x, y, radius) in [(-9, -2, 11), (-27, 0, 9), (24, 0, 10), (6, 0, 8)] {
        for inset in [0, 3, 6] {
            disk(x, y, radius - inset, ink);
            disk(x, y, radius - inset - 1, art.face);
        }
    }
    painter.fill(
        Area::new(
            centre - 38 * unit,
            water,
            76 * unit,
            area.bottom() - water - unit,
        ),
        art.face,
    );
    painter.part(Part::Edge);
    painter.fill(Area::new(centre - 42 * unit, water, 84 * unit, unit), ink);
    painter.fill(
        Area::new(centre - 14 * unit, water + 2 * unit, 38 * unit, unit),
        sun,
    );
}

#[must_use]
pub fn title_readout_width(theme: &Theme, look: &Look) -> i32 {
    if Kind::TitleBar.variant_for(theme, look) != READOUT
        || high_contrast()
        || look.family != super::Family::Shell
    {
        return 0;
    }
    readout_code_width(theme)
        + READOUT_LAMP
        + 3 * READOUT_GAP
        + MAX_TITLE_ACTIVITY as i32 * (READOUT_BAR + READOUT_BAR_GAP)
}

fn readout_style(theme: &Theme) -> TextStyle {
    let detail = theme.typography.shell.detail;
    TextStyle::new(
        (detail.size * 0.85).max(8.0),
        ((detail.line_height as f32) * 0.85).round() as i32,
    )
}

/// How wide a readout's code is: a fixed-width face sets each character in
/// about six tenths of its size.
fn readout_code_width(theme: &Theme) -> i32 {
    (readout_style(theme).size * 0.62 * READOUT_CODE_CHARS as f32).ceil() as i32
}

fn readout(painter: &mut dyn Painter, theme: &Theme, art: &TitleArt, live: &TitleLive<'_>) {
    let unit = painter.unit();
    let area = art.area;
    if let Some(scan) = live.scan.filter(|scan| (0.0..=1.0).contains(scan)) {
        sweep(painter, art, scan);
    }
    if !art.marks {
        return;
    }
    let width = title_readout_width(theme, &Look::new(super::Family::Shell)) * unit;
    let left = art.right - width;
    if left <= area.x + area.height * 2 {
        // A bar too narrow for its name and a readout keeps its name.
        return;
    }
    let quiet = blend(art.face, art.ink, 0.35);
    let middle = area.y + area.height / 2;
    let busy = live
        .activity
        .last()
        .is_some_and(|newest| *newest >= READOUT_BUSY);
    let lamp = READOUT_LAMP * unit;
    let mut x = left + READOUT_GAP * unit;
    painter.part(Part::Mark);
    if busy || live.focused {
        painter.glow(
            Area::new(x, middle - lamp / 2, lamp, lamp),
            Corners::SQUARE,
            Glow {
                offset: [0.0, 0.0],
                blur: 4.0,
                spread: 0.0,
                color: blend(Color::TRANSPARENT, art.light, if busy { 0.8 } else { 0.4 }),
            },
        );
    }
    painter.fill(
        Area::new(x, middle - lamp / 2, lamp, lamp),
        if busy { art.light } else { quiet },
    );
    x += lamp + READOUT_GAP * unit;
    if let Some(code) = live.code {
        let text = format!("{:02X}·{:02X}", (code >> 8) & 0xff, code & 0xff);
        painter.part(Part::Label);
        painter.text(
            Area::new(x, area.y, readout_code_width(theme) * unit, area.height),
            &Text {
                text: &text,
                style: readout_style(theme),
                color: art.ink,
                align: Align::Start,
                face: FaceRole::Monospace,
            },
        );
    }
    x += (readout_code_width(theme) + READOUT_GAP) * unit;
    let step = (READOUT_BAR + READOUT_BAR_GAP) * unit;
    let tallest = (area.height * 2 / 5).max(unit);
    let base = middle + tallest / 2;
    painter.part(Part::Mark);
    painter.fill(
        Area::new(
            x,
            base,
            MAX_TITLE_ACTIVITY as i32 * step - READOUT_BAR_GAP * unit,
            unit,
        ),
        quiet,
    );
    let samples = &live.activity[live.activity.len().saturating_sub(MAX_TITLE_ACTIVITY)..];
    let first = MAX_TITLE_ACTIVITY - samples.len();
    for (index, sample) in samples.iter().enumerate() {
        let height = (i32::from(*sample) * tallest / 255).max(0);
        if height == 0 {
            continue;
        }
        painter.fill(
            Area::new(
                x + (first + index) as i32 * step,
                base - height,
                READOUT_BAR * unit,
                height,
            ),
            if live.focused { art.light } else { quiet },
        );
    }
}

const SWEEP_STEPS: i32 = 6;

/// Built from solid translucent strips rather than a gradient for cheaper per-frame animation.
fn sweep(painter: &mut dyn Painter, art: &TitleArt, scan: f32) {
    let unit = painter.unit();
    let area = art.area;
    let step = (area.height / 4).max(2 * unit) / unit * unit;
    let band = step * SWEEP_STEPS * 2;
    let travel = (art.right - area.x + band) as f32;
    let start = area.x - band + ((scan * travel) as i32) / unit * unit;
    painter.part(Part::State);
    for index in 0..SWEEP_STEPS * 2 {
        let from = start + index * step;
        let left = from.max(area.x);
        let right = (from + step).min(art.right);
        if right <= left {
            continue;
        }
        let rank = if index < SWEEP_STEPS {
            index + 1
        } else {
            SWEEP_STEPS * 2 - index
        };
        let share = 0.4 * rank as f32 / SWEEP_STEPS as f32;
        painter.fill(
            Area::new(left, area.y, right - left, area.height),
            blend(Color::TRANSPARENT, art.light, share),
        );
    }
}

const TAPE_INSET: i32 = 6;
const TAPE_MARGIN: i32 = 3;
const TAPE_TOOTH: i32 = 3;

fn tape(painter: &mut dyn Painter, art: &TitleArt, live: &TitleLive<'_>) {
    let unit = painter.unit();
    let area = art.area;
    let left = area.x + TAPE_INSET * unit;
    let right = art.right - TAPE_INSET * unit;
    let top = area.y + TAPE_MARGIN * unit;
    let bottom = area.bottom() - TAPE_MARGIN * unit;
    if right - left < 4 * TAPE_TOOTH * unit || bottom - top < 2 * TAPE_TOOTH * unit {
        return;
    }
    let share = if live.focused { 0.09 } else { 0.05 };
    let strip = blend(art.face, art.ink, share);
    let edge = blend(art.face, art.ink, share * 2.0);
    let fibre = blend(art.face, art.ink, share * 1.4);
    let body = Area::new(left, top, right - left, bottom - top);
    painter.part(Part::Ground);
    painter.fill(body, strip);
    painter.part(Part::Edge);
    painter.fill(
        Area {
            height: unit,
            ..body
        },
        edge,
    );
    painter.fill(
        Area {
            y: bottom - unit,
            height: unit,
            ..body
        },
        edge,
    );
    // Fibres: short hairlines along the strip, where the tape's own
    // position puts them, so they travel with the window.
    painter.part(Part::State);
    let length = body.width;
    for index in 0..4 {
        let seed = hash(index as u32 * 7 + 3);
        let y = top
            + (2 + (seed % 100) as i32 * (body.height - 4 * unit).max(1) / 100 / unit * unit)
                .min(body.height - 2 * unit);
        let from = left + ((seed >> 8) % 60) as i32 * length / 100;
        let span = (length / 5).max(unit);
        painter.fill(Area::new(from, y, span.min(right - from), unit), fibre);
    }
    painter.part(Part::Ground);
    let tooth = TAPE_TOOTH * unit;
    let mut y = top;
    let mut row = 0u32;
    while y < bottom {
        let height = tooth.min(bottom - y);
        let depth = |end: u32| match hash(row * 2 + end) % 3 {
            0 => tooth,
            1 => tooth * 2 / 3,
            _ => tooth / 3,
        };
        painter.fill(Area::new(left, y, depth(0), height), art.face);
        let deep = depth(1);
        painter.fill(Area::new(right - deep, y, deep, height), art.face);
        y += tooth;
        row += 1;
    }
}

const WALNUT_TRIM: i32 = 3;
const WALNUT_GRAIN: i32 = 3;

fn walnut(painter: &mut dyn Painter, art: &TitleArt, live: &TitleLive<'_>) {
    let unit = painter.unit();
    let warm = art.edge.unwrap_or(art.light);
    let area = art.area;
    let trim = WALNUT_TRIM * unit;
    let wood = Area {
        height: area.height - trim,
        width: art.right - area.x,
        ..area
    };
    if wood.width <= 0 || wood.height <= 0 {
        return;
    }
    // The grain stands on the bar's own rows, so it travels with the
    // window, and each streak's reach is the bar's to keep.
    painter.part(Part::State);
    let step = WALNUT_GRAIN * unit;
    let mut row = 0u32;
    let mut y = wood.y + step;
    while y < wood.bottom() - unit {
        let seed = hash(row);
        let from = wood.x + (seed % 40) as i32 * wood.width / 100;
        let span = (wood.width * (30 + ((seed >> 8) % 70) as i32) / 100).min(wood.right() - from);
        let tone = if row.is_multiple_of(2) {
            blend(art.face, art.ink, 0.06)
        } else {
            blend(art.face, art.ink, 0.11)
        };
        if span > 0 {
            painter.fill(Area::new(from, y, span, unit), tone);
        }
        y += step;
        row += 1;
    }
    let walnut = blend(art.face, art.ink, 0.8);
    painter.part(Part::Edge);
    painter.fill(
        Area {
            y: area.bottom() - trim,
            height: trim,
            ..area
        },
        walnut,
    );
    if live.focused {
        let glow = Area {
            y: area.y + area.height / 3,
            height: area.height - area.height / 3 - trim,
            width: art.right - area.x,
            ..area
        };
        if glow.height > 0 && glow.width > 0 {
            painter.part(Part::State);
            painter.gradient(
                glow,
                Corners::SQUARE,
                Fill::Linear {
                    from: [0.5, 0.0],
                    to: [0.5, 1.0],
                    colors: [
                        blend(Color::TRANSPARENT, warm, 0.0),
                        blend(Color::TRANSPARENT, warm, 0.35),
                    ],
                },
            );
        }
        painter.part(Part::Edge);
        painter.fill(
            Area {
                y: area.bottom() - trim,
                height: unit.max(trim / 2),
                ..area
            },
            warm,
        );
    }
}

const KINTSUGI_SEAM: i32 = 2;

fn kintsugi(painter: &mut dyn Painter, art: &TitleArt, live: &TitleLive<'_>) {
    let unit = painter.unit();
    let area = art.area;
    let body_width = art.right - area.x;
    if body_width <= 0 || area.height <= 4 * unit {
        return;
    }
    let seam = KINTSUGI_SEAM * unit;
    let gold = art.light;
    let bronze = blend(art.face, gold, 0.42);
    let active_seam = if live.focused { gold } else { bronze };

    let gloss_height = (area.height / 3).max(unit);
    painter.part(Part::State);
    painter.gradient(
        Area {
            height: gloss_height,
            width: body_width,
            ..area
        },
        Corners::SQUARE,
        Fill::Linear {
            from: [0.5, 0.0],
            to: [0.5, 1.0],
            colors: [
                blend(
                    Color::TRANSPARENT,
                    art.ink,
                    if live.focused { 0.08 } else { 0.04 },
                ),
                blend(Color::TRANSPARENT, art.ink, 0.0),
            ],
        },
    );

    if live.focused {
        let glow_height = (area.height / 2).max(2 * unit);
        painter.gradient(
            Area {
                y: area.bottom() - seam - glow_height,
                height: glow_height,
                width: body_width,
                ..area
            },
            Corners::SQUARE,
            Fill::Linear {
                from: [0.5, 0.0],
                to: [0.5, 1.0],
                colors: [
                    blend(Color::TRANSPARENT, gold, 0.0),
                    blend(Color::TRANSPARENT, gold, 0.24),
                ],
            },
        );
        let crown_inset = (6 * unit).min(body_width / 4);
        let crown_width = (body_width - 2 * crown_inset).max(0);
        if crown_width > 0 {
            painter.part(Part::Edge);
            painter.fill(
                Area::new(area.x + crown_inset, area.y, crown_width, unit),
                blend(art.face, gold, 0.48),
            );
        }
    }

    painter.part(Part::Edge);
    painter.fill(
        Area {
            y: area.bottom() - seam,
            height: seam,
            ..area
        },
        active_seam,
    );

    let tick_color = if live.focused {
        blend(art.face, gold, 0.82)
    } else {
        blend(art.face, gold, 0.34)
    };
    let max_rise = (area.height / 4).clamp(2 * unit, 6 * unit);
    let margin = 12 * unit;
    if body_width > 2 * margin + 12 * unit {
        let usable = body_width - 2 * margin;
        for index in 0..4u32 {
            let seed = hash(index * 19 + 7);
            let frac = (15 + (index * 23) + (seed % 11)) as i32;
            let x = area.x + margin + (usable * frac / 100).min(usable - 4 * unit);
            let rise = (2 * unit + ((seed >> 8) as i32 % 4) * unit).min(max_rise);
            let step_dir = if seed & 1 == 0 { 1 } else { -1 };
            let mid = (rise / 2).max(unit);
            painter.fill(
                Area::new(x, area.bottom() - seam - mid, unit, mid),
                tick_color,
            );
            let jog_x = (x + step_dir * 2 * unit).clamp(area.x + unit, art.right - 2 * unit);
            let bridge_x = x.min(jog_x);
            let bridge_w = (x - jog_x).abs() + unit;
            painter.fill(
                Area::new(bridge_x, area.bottom() - seam - mid, bridge_w, unit),
                tick_color,
            );
            let upper = (rise - mid).max(unit);
            painter.fill(
                Area::new(jog_x, area.bottom() - seam - mid - upper, unit, upper),
                tick_color,
            );
        }
    }
}

fn vitrail_title(
    painter: &mut dyn Painter,
    theme: &Theme,
    art: &TitleArt,
    corners: Corners,
    live: &TitleLive<'_>,
) {
    let unit = painter.unit();
    let area = art.area;
    let body_width = art.right - area.x;
    if body_width <= 10 * unit || area.height <= 6 * unit {
        return;
    }
    let seam = 2 * unit;
    let accent = art.light;
    let gold = theme.palette.shell.status.warning;
    let amethyst = theme.palette.shell.remote_control;
    let lead_trim = if live.focused {
        blend(accent, gold, 0.42)
    } else {
        blend(art.face, accent, 0.36)
    };
    let (tl, _) = vitrail::edge_insets(corners, unit, true);

    let gloss_h = (area.height / 3).max(unit);
    let gloss_w = body_width - tl;
    if gloss_w > 2 * unit {
        painter.part(Part::State);
        painter.gradient(
            Area::new(area.x + tl, area.y + unit, gloss_w, gloss_h),
            Corners::SQUARE,
            Fill::Linear {
                from: [0.5, 0.0],
                to: [0.5, 1.0],
                colors: [
                    blend(
                        Color::TRANSPARENT,
                        theme.palette.widgets.shared_bevel_light,
                        if live.focused { 0.16 } else { 0.08 },
                    ),
                    blend(
                        Color::TRANSPARENT,
                        theme.palette.widgets.shared_bevel_light,
                        0.0,
                    ),
                ],
            },
        );
    }

    let frieze_inset = (tl + 2 * unit).max(6 * unit);
    let frieze_w = body_width - frieze_inset - 4 * unit;
    if frieze_w >= 16 * unit {
        let frieze_h = (3 * unit).min((area.height - seam) / 4).max(2 * unit);
        let panes = ((frieze_w / (40 * unit).max(1)) as usize).clamp(5, 12);
        vitrail::stained_frieze(
            painter,
            theme,
            Area::new(area.x + frieze_inset, area.y + unit, frieze_w, frieze_h),
            art.face,
            Some(accent),
            panes,
            if live.focused { 0.90 } else { 0.42 },
        );
        painter.part(Part::Edge);
        painter.fill(
            Area::new(
                area.x + frieze_inset,
                area.y + unit + frieze_h,
                frieze_w,
                unit,
            ),
            blend(art.face, gold, if live.focused { 0.58 } else { 0.24 }),
        );
    }

    if live.focused {
        let glow_h = (area.height - seam - 5 * unit).max(unit);
        let glow_tint = blend(amethyst, gold, 0.35);
        painter.part(Part::State);
        painter.gradient(
            Area {
                y: area.bottom() - seam - glow_h,
                height: glow_h,
                width: body_width,
                ..area
            },
            Corners::SQUARE,
            Fill::Linear {
                from: [0.5, 0.0],
                to: [0.5, 1.0],
                colors: [
                    blend(Color::TRANSPARENT, glow_tint, 0.0),
                    blend(Color::TRANSPARENT, glow_tint, 0.24),
                ],
            },
        );
    }

    painter.part(Part::Edge);
    painter.fill(
        Area {
            y: area.bottom() - seam,
            height: seam,
            ..area
        },
        lead_trim,
    );
}

/// A well-stirred number for `seed`, so art placed by it looks scattered
/// yet stands the same in every frame.
const fn hash(seed: u32) -> u32 {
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
    face(painter, control.area, &look, control.state);
    let button_variant = Kind::TitleButton.variant_for(theme, &look);
    if (control.state.hovered || control.state.pressed) && !high_contrast() {
        let depth = painter.unit();
        match button_variant {
            READOUT => {
                painter.part(Part::Edge);
                for band in corner_brackets(control.area.inset(2 * depth), depth) {
                    if !band.is_empty() {
                        painter.fill(band, control.look.mark);
                    }
                }
            }
            KINTSUGI => {
                let inset = control.area.inset(3 * depth);
                if inset.width > 0 && inset.height > 2 * depth {
                    painter.part(Part::Edge);
                    painter.fill(
                        Area::new(inset.x, inset.y, inset.width, depth),
                        control.look.mark,
                    );
                    painter.fill(
                        Area::new(inset.x, inset.bottom() - depth, inset.width, depth),
                        control.look.mark,
                    );
                }
            }
            VITRAIL => {
                let inset = control.area.inset(3 * depth);
                if inset.width > 6 * depth && inset.height > 6 * depth {
                    let gold = theme.palette.shell.status.warning;
                    let scoop = (inset.width.min(inset.height) as f32 / (4.0 * depth as f32))
                        .clamp(2.0, 5.0);
                    painter.part(Part::Edge);
                    painter.shaped(&Shaped {
                        area: inset,
                        corners: Corners::all(super::Corner::Scoop(scoop)),
                        fill: Fill::Solid(Color::TRANSPARENT),
                        edge: Some(super::Edge::new(1.0, blend(control.look.mark, gold, 0.45))),
                        glow: None,
                    });
                }
            }
            _ => {}
        }
    }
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
    let Some(color) = look.rest else {
        return;
    };
    let variant = Kind::FocusBorder.variant_for(theme, look);
    let outer = Area {
        x: window.x - reach,
        y: window.y - reach,
        width: window.width + 2 * reach,
        height: window.height + 2 * reach,
    };
    if variant == VITRAIL && !high_contrast() {
        vitrail::cathedral_frame(painter, theme, window, reach, color, look.glow);
        return;
    }
    let bands = match variant {
        BRACKETS => corner_brackets(outer, reach).to_vec(),
        _ => focus_bands(window, reach).to_vec(),
    };
    painter.part(Part::Edge);
    if let Some(glow) = look.glow.filter(|_| variant != VITRAIL) {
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
