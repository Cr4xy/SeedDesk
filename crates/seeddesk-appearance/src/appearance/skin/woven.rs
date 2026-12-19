//! All woven seams stay inside the plate; never alter original edges, labels, hit areas, or focus
//! marks.

use super::super::{high_contrast, motion::blend};
use super::{Area, Look, Painter, Part, State, Theme};

fn span(area: Area, look: &Look, unit: i32) -> Option<(i32, i32)> {
    if high_contrast() || area.height < 18 * unit {
        return None;
    }
    let radius = look
        .corners
        .0
        .iter()
        .map(|corner| corner.size())
        .fold(0.0, f32::max);
    let inset = (radius.ceil() as i32 + 2).max(5) * unit;
    let width = area.width - 2 * inset;
    (width >= 12 * unit).then_some((area.x + inset, width))
}

pub(super) fn binding(
    painter: &mut dyn Painter,
    theme: &Theme,
    area: Area,
    look: &Look,
    focused: bool,
) {
    let unit = painter.unit();
    let (Some(face), Some((start, width))) = (look.rest, span(area, look, unit)) else {
        return;
    };
    let colors = &theme.palette.shell;
    let yarn = blend(face, colors.focus_border, if focused { 0.86 } else { 0.54 });
    let binding = blend(face, colors.focus_border, if focused { 0.42 } else { 0.24 });
    let splice = blend(face, colors.file_page, if focused { 1.0 } else { 0.7 });
    let top = area.y + 2 * unit;
    let bottom = area.bottom() - 4 * unit;
    painter.part(Part::Edge);
    painter.fill(Area::new(start, top, width, 2 * unit), binding);
    painter.fill(Area::new(start, bottom + unit, width, unit), binding);
    // Longer stitches on wide surfaces bound the number of scene elements.
    let count = (width / (11 * unit)).clamp(1, 56);
    for n in 0..count {
        let left = start + n * width / count;
        let right = start + (n + 1) * width / count;
        let thread = if n < 2 || n >= count - 2 {
            splice
        } else {
            yarn
        };
        let split = (right - left) / 2;
        painter.fill(Area::new(left, top + (n % 2) * unit, split, unit), thread);
        painter.fill(
            Area::new(left + split, bottom, right - left - split - unit, unit),
            yarn,
        );
    }
    for x in [start, start + width - 3 * unit] {
        painter.fill(Area::new(x, top, 3 * unit, 2 * unit), splice);
        painter.fill(Area::new(x, bottom, 3 * unit, 2 * unit), splice);
    }
}

pub(super) fn hem(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look, state: State) {
    if state.disabled {
        return;
    }
    let unit = painter.unit();
    let (Some(face), Some((start, width))) = (look.face(state), span(area, look, unit)) else {
        return;
    };
    let edge = look.edge.map_or(1, |e| e.width.ceil() as i32);
    let depth = if state.focused {
        look.focus.map_or(edge, |e| edge.max(e.width.ceil() as i32))
    } else {
        edge
    };
    if depth > 2 {
        return;
    }
    let colors = &theme.palette.shell;
    let contrast = if state.pressed || state.selected {
        0.86
    } else if state.hovered {
        0.70
    } else {
        0.48
    };
    let thread = blend(face, colors.focus_border, contrast);
    let splice = blend(face, colors.file_page, (contrast + 0.13).min(1.0));
    // Alternate raised and sunken stitches only when a second row
    // fits in the margin, keeping small labels clear.
    let double = area.height >= 36 * unit && width >= 36 * unit;
    let y = area.bottom() - (depth + 2) * unit;
    painter.part(Part::Edge);
    let count = (width / (12 * unit)).clamp(1, 4);
    for n in 0..count {
        let x = start + width - (n * 6 + 4) * unit;
        let rise = if double { (n % 2) * unit } else { 0 };
        let thickness = if double && n == 0 { 2 * unit } else { unit };
        painter.fill(
            Area::new(x, y - rise - (thickness - unit), 4 * unit, thickness),
            if n == 0 { splice } else { thread },
        );
        if area.height >= 26 * unit {
            painter.fill(
                Area::new(
                    start + n * 6 * unit,
                    area.y + (depth + 1) * unit + rise,
                    4 * unit,
                    thickness,
                ),
                if double && n == 0 { splice } else { thread },
            );
        }
    }
}
