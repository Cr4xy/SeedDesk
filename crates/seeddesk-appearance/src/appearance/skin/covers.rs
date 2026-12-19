//! Overlay skins (veil, curtain, capture outline). Callers may pass sub-logical-pixel geometry via
//! [`Painter::unit`], so drawn lengths are whole multiples of `unit` to keep widget cutouts
//! edge-exact.

use super::super::high_contrast;
use super::super::theme::Theme;
use super::vitrail;
use super::{
    Area, Corners, Kind, Look, Painter, Part, State, BRACKETS, FROSTED, GRID, SCANLINES, VITRAIL,
};

/// How far apart, in logical pixels, the rows a scanlined veil lays again
/// stand, and how deep each of them is.
const SCANLINE_PERIOD: i32 = 4;
const SCANLINE_DEPTH: i32 = 1;

/// How far apart, in logical pixels, a ruled curtain's lines stand, and how
/// wide each of them is.
const GRID_SPACING: i32 = 40;
const GRID_LINE: i32 = 1;

/// Dim veil (`Part::Ground`, claiming pointer with ground) letting `state.selected` cutouts show
/// clear. Stripes count from the surface origin so split veils align; `FROSTED` blurs via backdrop
/// or falls back to dim.
pub fn veil(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look, state: State) {
    let Some(color) = look.face(state) else {
        return;
    };
    painter.part(Part::Ground);
    let variant = Kind::Veil.variant_for(theme, look);
    // What is chosen through a veil is let through clear, and high contrast
    // draws the plain dim, which is what it reads.
    if variant == FROSTED && !state.selected && !high_contrast() && look.blur > 0.0 {
        painter.backdrop(area, Corners::SQUARE, look.blur, color);
        return;
    }
    painter.fill(area, color);
    match variant {
        // Stripes are decoration, and high contrast reads every thin run as
        // an edge, so it draws the plain dim.
        SCANLINES if !state.selected && !high_contrast() => {
            let unit = painter.unit();
            let (period, depth) = (SCANLINE_PERIOD * unit, SCANLINE_DEPTH * unit);
            painter.part(Part::State);
            let mut y = area.y + (period - depth - area.y).rem_euclid(period);
            while y < area.bottom() {
                painter.fill(
                    Area {
                        y,
                        height: depth.min(area.bottom() - y),
                        ..area
                    },
                    color,
                );
                y += period;
            }
        }
        _ => {}
    }
}

/// Every variant must fill the whole opaque face first; the broker treats it as occluding the
/// session.
pub fn curtain(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look) {
    let Some(face) = look.rest else {
        return;
    };
    painter.part(Part::Ground);
    painter.fill(area, face);
    match Kind::Curtain.variant_for(theme, look) {
        super::SEIGAIHA if !high_contrast() => waves(painter, area, face, look.mark),
        // Rules are decoration, and high contrast reads every thin run as an
        // edge, so it draws the plain sheet.
        GRID if !high_contrast() => {
            let unit = painter.unit();
            let (spacing, line) = (GRID_SPACING * unit, GRID_LINE * unit);
            painter.part(Part::Mark);
            let mut x = area.x + (-area.x).rem_euclid(spacing);
            while x < area.right() {
                painter.fill(
                    Area {
                        x,
                        width: line.min(area.right() - x),
                        ..area
                    },
                    look.mark,
                );
                x += spacing;
            }
            let mut y = area.y + (-area.y).rem_euclid(spacing);
            while y < area.bottom() {
                painter.fill(
                    Area {
                        y,
                        height: line.min(area.bottom() - y),
                        ..area
                    },
                    look.mark,
                );
                y += spacing;
            }
        }
        VITRAIL if !high_contrast() => vitrail::curtain_lattice(painter, theme, area, look),
        _ => {}
    }
}

/// Two sprays of waves leave the centre for the session prompt. Use the
/// same two checked grounds as the ruled curtain. Keep the number of shapes
/// fixed even on a wall-sized output.
fn waves(painter: &mut dyn Painter, area: Area, face: super::Color, rule: super::Color) {
    let unit = painter.unit();
    let size = (area.width / 12).min(area.height / 7).min(144 * unit);
    if size < 12 * unit {
        return;
    }
    painter.part(Part::Mark);
    for lower in [false, true] {
        let centre = if lower {
            area.right() - 3 * size
        } else {
            area.x + 3 * size
        };
        let baseline = if lower {
            area.bottom() - size
        } else {
            area.y + size
        };
        let sign = if lower { 1 } else { -1 };
        for (offset, fraction) in [(0, 10), (-14, 7), (13, 8), (4, 5)] {
            let x = centre + sign * offset * size / 10;
            for band in 0..4 {
                let r = size * fraction * (5 - band) / 50;
                painter.shaped(&super::Shaped {
                    corners: Corners::all(super::Corner::Round(r as f32 / unit as f32)),
                    edge: Some(super::Edge::new(
                        (r as f32 / (26 * unit) as f32).max(1.0),
                        rule,
                    )),
                    ..super::Shaped::plain(Area::new(x - r, baseline - r, 2 * r, 2 * r), face)
                });
            }
        }
        // Expose only the crests, meeting a fine line on the water.
        let x = centre - 5 * size / 2;
        painter.fill(
            Area::new(x, baseline - if lower { 0 } else { size }, 5 * size, size),
            face,
        );
        painter.fill(Area::new(x, baseline, 5 * size, 2 * unit), rule);
        painter.fill(
            Area::new(centre - size, baseline + sign * size / 8, 2 * size, unit),
            rule,
        );
    }
}

/// Capture/recording outline `thickness` deep inside `area`: top/bottom span full width and sides
/// sit between so corners draw once without double-drawing; clamps thickness when `area` is
/// smaller.
pub fn capture_outline(
    painter: &mut dyn Painter,
    theme: &Theme,
    area: Area,
    thickness: i32,
    look: &Look,
) {
    let Some(color) = look.rest else {
        return;
    };
    let thickness = thickness.min(area.width).min(area.height);
    if thickness <= 0 {
        return;
    }
    painter.part(Part::Edge);
    match Kind::CaptureOutline.variant_for(theme, look) {
        VITRAIL => {
            vitrail::cathedral_capture_frame(painter, theme, area, thickness, color);
            return;
        }
        BRACKETS => {
            for band in corner_brackets(area, thickness)
                .into_iter()
                .filter(|band| !band.is_empty())
            {
                painter.fill(band, color);
            }
            return;
        }
        _ => {}
    }
    for band in frame_bands(area, thickness)
        .into_iter()
        .filter(|band| !band.is_empty())
    {
        painter.fill(band, color);
    }
}

#[must_use]
pub fn frame_bands(area: Area, thickness: i32) -> [Area; 4] {
    let sides = area.height - 2 * thickness;
    [
        Area {
            height: thickness,
            ..area
        },
        Area {
            y: area.bottom() - thickness,
            height: thickness,
            ..area
        },
        Area {
            y: area.y + thickness,
            width: thickness,
            height: sides,
            ..area
        },
        Area {
            x: area.right() - thickness,
            y: area.y + thickness,
            width: thickness,
            height: sides,
        },
    ]
}

/// Eight corner-bracket bands `depth` deep inside `outer` (clockwise from top-left: edge arm with
/// corner, then side arm). Arm length is `min(w, h)/4`, at least `3 * depth`, capped at `w/2` and
/// `h/2` so small frames close rather than overlap.
pub(super) fn corner_brackets(outer: Area, depth: i32) -> [Area; 8] {
    let arm = (outer.width.min(outer.height) / 4)
        .max(3 * depth)
        .min(outer.width / 2)
        .min(outer.height / 2)
        .max(depth);
    let across = |x: i32, y: i32| Area::new(x, y, arm, depth);
    let down = |x: i32, y: i32| Area::new(x, y, depth, arm - depth);
    let (right, bottom) = (outer.right(), outer.bottom());
    [
        across(outer.x, outer.y),
        down(outer.x, outer.y + depth),
        across(right - arm, outer.y),
        down(right - depth, outer.y + depth),
        across(right - arm, bottom - depth),
        down(right - depth, bottom - arm),
        across(outer.x, bottom - depth),
        down(outer.x, bottom - arm),
    ]
}
