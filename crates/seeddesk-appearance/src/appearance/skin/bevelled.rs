//! Bevelled variant (raised top/left-lit faces, sunken fields/panels) using [`Look::bevel`] or
//! [`Bevel::of`] so themed bevels draw identically across families.

use super::super::theme::{Color, Theme};
use super::{Area, Bevel, Look, Painter, Part};

/// Draws four bevel bands `width` deep inside `area`: bottom and right in `second` first, then top
/// and left in `first` so meeting corners belong to `first` (legacy SeedDesk order).
pub(super) fn bands(
    painter: &mut dyn Painter,
    area: Area,
    width: i32,
    first: Color,
    second: Color,
) {
    if area.is_empty() {
        return;
    }
    let width = width.clamp(1, area.width.min(area.height));
    painter.part(Part::Edge);
    for (band, color) in [
        (
            Area {
                y: area.bottom() - width,
                height: width,
                ..area
            },
            second,
        ),
        (
            Area {
                x: area.right() - width,
                width,
                ..area
            },
            second,
        ),
        (
            Area {
                height: width,
                ..area
            },
            first,
        ),
        (Area { width, ..area }, first),
    ] {
        painter.fill(band, color);
    }
}

/// A face standing out of what it stands on, its bevel turned over while it
/// is pushed in.
pub(super) fn raised(
    painter: &mut dyn Painter,
    area: Area,
    face: Option<Color>,
    bevel: Bevel,
    pushed: bool,
) {
    if area.is_empty() {
        return;
    }
    if let Some(face) = face {
        painter.part(Part::Ground);
        painter.fill(area, face);
    }
    let (first, second) = if pushed {
        (bevel.shade, bevel.light)
    } else {
        (bevel.light, bevel.shade)
    };
    bands(painter, area, bevel.width as i32, first, second);
}

pub(super) fn sunken(painter: &mut dyn Painter, area: Area, face: Option<Color>, bevel: Bevel) {
    raised(painter, area, face, bevel, true);
}

/// A dialog's plate: a raised face, and a second bevel a step inside the
/// first whose light is the face lifted towards the bevel's light, so the
/// plate reads as a thick slab rather than a button.
pub(super) fn slab(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look) {
    let bevel = look.bevel_in(theme);
    let face = look.rest;
    raised(painter, area, face, bevel, false);
    let inner = area.inset(1);
    bands(
        painter,
        inner,
        bevel.width as i32,
        face.map_or(bevel.light, |face| mixed(face, bevel.light, 0.4)),
        bevel.shade,
    );
}

/// `from` taken `amount` of the way towards `to`, its opacity left alone,
/// each channel rounded half up: how the applications have always mixed two
/// of their colours.
pub(super) fn mixed(from: Color, to: Color, amount: f64) -> Color {
    let amount = amount.clamp(0.0, 1.0);
    let [r0, g0, b0] = from.rgb_channels();
    let [r1, g1, b1] = to.rgb_channels();
    let channel = |start: u8, end: u8| {
        let value = f64::from(start) + (f64::from(end) - f64::from(start)) * amount;
        let whole = value as u32;
        whole
            .saturating_add(u32::from(value - f64::from(whole) >= 0.5))
            .min(255) as u8
    };
    Color::rgba(
        channel(r0, r1),
        channel(g0, g1),
        channel(b0, b1),
        from.alpha(),
    )
}
