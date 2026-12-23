//! Overlay skins (veil, curtain, capture outline). Callers may pass sub-logical-pixel geometry via
//! [`Painter::unit`], so drawn lengths are whole multiples of `unit` to keep widget cutouts
//! edge-exact.

use super::super::theme::Theme;
use super::recipe::{drawn, veil_base, Framed, Subject};
use super::{Area, Corners, Kind, Look, Painter, Part, State};

/// Dim veil (`Part::Ground`, claiming pointer with ground) letting `state.selected` cutouts show
/// clear. A recipe's base blurs via backdrop or falls back to dim.
pub fn veil(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look, state: State) {
    let Some(color) = look.face(state) else {
        return;
    };
    painter.part(Part::Ground);
    match veil_base(theme, area, look, state, color).filter(|_| !state.selected) {
        Some((blur, tint)) if blur > 0.0 => {
            painter.backdrop(area, Corners::SQUARE, blur, tint);
        }
        base => painter.fill(area, base.map_or(color, |(_, tint)| tint)),
    }
    if !state.selected {
        let subject = Subject::new(Kind::Veil, std::slice::from_ref(&area), look, state);
        drawn(painter, theme, &subject, None);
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
    let subject = Subject::new(
        Kind::Curtain,
        std::slice::from_ref(&area),
        look,
        State::REST,
    );
    drawn(painter, theme, &subject, None);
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
    let bands = frame_bands(area, thickness);
    let subject = Subject {
        frame: Some(Framed {
            outer: area,
            depth: thickness,
        }),
        ..Subject::new(Kind::CaptureOutline, &bands, look, State::REST)
    };
    let mut standard = |painter: &mut dyn Painter| {
        capture_outline_standard(painter, area, thickness, color);
    };
    if !drawn(painter, theme, &subject, Some(&mut standard)) {
        capture_outline_standard(painter, area, thickness, color);
    }
}

fn capture_outline_standard(
    painter: &mut dyn Painter,
    area: Area,
    thickness: i32,
    color: super::Color,
) {
    painter.part(Part::Edge);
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
