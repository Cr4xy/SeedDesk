//! Vitrail leaded stained-glass chrome across shell and widget surfaces. All colours derive from
//! theme roles (no literal colours), and high contrast yields to standard.

use super::super::high_contrast;
use super::super::motion::blend;
use super::super::theme::{Color, Theme};
use super::controls::{face, CHECK_MARK_INSET, SWITCH_KNOB_INSET};
use super::covers::frame_bands;
use super::mutator::SWITCH_KNOB_INSET as MUTATOR_SWITCH_KNOB_INSET;
use super::windows::focus_bands;
use super::{
    Area, Corner, Corners, Edge, Family, Fill, Glow, Icon, Look, Painter, Part, Shaped, State,
};

pub(super) fn jewels(theme: &Theme, primary: Option<Color>) -> [Color; 5] {
    let sapphire = primary.unwrap_or(theme.palette.shell.focus_border);
    let amethyst = theme.palette.shell.remote_control;
    let emerald = theme.palette.shell.status_active;
    let ruby = theme.palette.shell.status.error;
    let amber = theme.palette.shell.status.warning;
    [sapphire, amethyst, emerald, ruby, amber]
}

/// Horizontal inset (left, right) in painter units needed so a top or bottom
/// edge strip stays completely inside cut or rounded corners.
pub(super) fn edge_insets(corners: Corners, unit: i32, top: bool) -> (i32, i32) {
    let (left_c, right_c) = if top {
        (corners.0[0].size(), corners.0[1].size())
    } else {
        (corners.0[3].size(), corners.0[2].size())
    };
    let to_units = |radius: f32| {
        if radius <= 0.0 {
            unit
        } else {
            ((radius.ceil() as i32) * unit).max(unit)
        }
    };
    (to_units(left_c), to_units(right_c))
}

pub(super) fn stained_frieze(
    painter: &mut dyn Painter,
    theme: &Theme,
    strip: Area,
    face: Color,
    primary: Option<Color>,
    panes: usize,
    strength: f32,
) {
    let unit = painter.unit();
    if strip.is_empty() || panes == 0 || strip.width < (panes as i32) * 3 * unit {
        return;
    }
    let palette = jewels(theme, primary);
    let lead = blend(face, theme.palette.widgets.shared_bevel_shadow, 0.80);
    let came = unit;
    let total_came = (panes.saturating_sub(1) as i32) * came;
    let usable = strip.width - total_came;
    if usable <= 0 {
        return;
    }
    let mut x = strip.x;
    for index in 0..panes {
        let next_end =
            strip.x + ((index as i32 + 1) * usable) / (panes as i32) + (index as i32) * came;
        let width = (next_end - x).max(unit).min(strip.right() - x);
        if width > 0 {
            let pane_col = blend(face, palette[index % palette.len()], strength);
            painter.part(Part::State);
            painter.fill(Area { x, width, ..strip }, pane_col);
        }
        x += width;
        if index + 1 < panes && x < strip.right() {
            let lead_w = came.min(strip.right() - x);
            painter.part(Part::Edge);
            painter.fill(
                Area {
                    x,
                    width: lead_w,
                    ..strip
                },
                lead,
            );
            x += lead_w;
        }
    }
}

pub(super) fn button_overlay(
    painter: &mut dyn Painter,
    theme: &Theme,
    area: Area,
    look: &Look,
    state: State,
) {
    if high_contrast() || state.disabled || area.is_empty() {
        return;
    }
    let Some(face_col) = look.face(state) else {
        return;
    };
    let unit = painter.unit();
    let edge_w = look
        .edge
        .map_or(unit, |edge| ((edge.width.round() as i32) * unit).max(unit));
    if area.height < edge_w * 2 + 4 * unit {
        return;
    }
    let bevel = look.bevel_in(theme);
    let (tl, tr) = edge_insets(look.corners, unit, true);
    let (bl, br) = edge_insets(look.corners, unit, false);
    let top_w = area.width - tl - tr;
    let bot_w = area.width - bl - br;
    let accent = theme.palette.shell.focus_border;

    let (top_col, bot_col) = if state.pressed {
        (
            blend(face_col, bevel.shade, 0.45),
            blend(face_col, bevel.light, 0.32),
        )
    } else if state.selected || state.hovered {
        (
            blend(face_col, bevel.light, 0.36),
            blend(face_col, accent, 0.72),
        )
    } else {
        (
            blend(face_col, bevel.light, 0.24),
            blend(face_col, bevel.shade, 0.42),
        )
    };

    if top_w > 0 {
        painter.part(Part::State);
        painter.fill(
            Area::new(area.x + tl, area.y + edge_w, top_w, unit),
            top_col,
        );
    }
    if bot_w > 0 {
        let rail_h = if state.selected || state.hovered {
            (2 * unit).min(area.height / 5).max(unit)
        } else {
            unit
        };
        painter.part(Part::State);
        painter.fill(
            Area::new(area.x + bl, area.bottom() - edge_w - rail_h, bot_w, rail_h),
            bot_col,
        );
    }
}

pub(super) fn tab_overlay(
    painter: &mut dyn Painter,
    theme: &Theme,
    area: Area,
    look: &Look,
    state: State,
) {
    if high_contrast() || state.disabled || area.is_empty() {
        return;
    }
    let Some(face_col) = look.face(state) else {
        return;
    };
    let unit = painter.unit();
    let (tl, tr) = edge_insets(look.corners, unit, true);
    let crown_w = area.width - tl - tr;
    if crown_w <= 2 * unit || area.height < 6 * unit {
        return;
    }
    let accent = theme.palette.shell.focus_border;
    if state.selected {
        let crown_h = (2 * unit).min(area.height / 4).max(unit);
        let wash_h = (area.height / 2).max(2 * unit);
        painter.part(Part::State);
        painter.gradient(
            Area::new(
                area.x + unit,
                area.y + crown_h,
                (area.width - 2 * unit).max(1),
                wash_h,
            ),
            Corners::SQUARE,
            Fill::Linear {
                from: [0.5, 0.0],
                to: [0.5, 1.0],
                colors: [
                    blend(Color::TRANSPARENT, accent, 0.24),
                    blend(Color::TRANSPARENT, accent, 0.0),
                ],
            },
        );
        stained_frieze(
            painter,
            theme,
            Area::new(area.x + tl, area.y + unit, crown_w, crown_h),
            face_col,
            Some(accent),
            3,
            0.88,
        );
    } else if state.hovered {
        painter.part(Part::State);
        painter.fill(
            Area::new(area.x + tl, area.y + unit, crown_w, unit),
            blend(face_col, accent, 0.55),
        );
    }
}

pub(super) fn progress_mosaic(
    painter: &mut dyn Painter,
    theme: &Theme,
    done: Area,
    corners: Corners,
    look: &Look,
) {
    if done.is_empty() {
        return;
    }
    if high_contrast() {
        painter.part(Part::State);
        painter.shaped(&Shaped {
            corners,
            ..Shaped::plain(done, look.mark)
        });
        return;
    }
    let unit = painter.unit();
    let palette = jewels(theme, Some(look.mark));
    let lead = theme.palette.widgets.shared_bevel_shadow;
    let bevel_light = theme.palette.widgets.shared_bevel_light;
    let pane_w = (2 * done.height + 2 * unit).max(4 * unit);
    let came_w = unit.max(done.height / 6);
    let end = done.right();
    let mut x = done.x;
    let mut index = 0usize;
    while x < end {
        let w = pane_w.min(end - x);
        let pane_color = if index == 0 {
            look.mark
        } else {
            blend(look.mark, palette[index % palette.len()], 0.65)
        };
        let pane_area = Area {
            x,
            width: w,
            ..done
        };
        painter.part(Part::State);
        painter.shaped(&Shaped {
            corners,
            ..Shaped::plain(pane_area, pane_color)
        });
        if done.height >= 4 * unit && w > 2 * unit {
            painter.fill(
                Area::new(x + unit, done.y + unit, w - 2 * unit, unit),
                blend(pane_color, bevel_light, 0.35),
            );
        }
        x += w;
        if x < end {
            let cw = came_w.min(end - x);
            painter.part(Part::Edge);
            painter.fill(
                Area {
                    x,
                    width: cw,
                    ..done
                },
                lead,
            );
            x += cw;
        }
        index += 1;
    }
}

pub(super) fn surface_crown(
    painter: &mut dyn Painter,
    theme: &Theme,
    area: Area,
    look: &Look,
    panes: usize,
    strength: f32,
) {
    if high_contrast() || area.is_empty() {
        return;
    }
    let Some(face_col) = look.rest else {
        return;
    };
    let unit = painter.unit();
    let edge_w = look
        .edge
        .map_or(unit, |edge| ((edge.width.round() as i32) * unit).max(unit));
    let (tl, tr) = edge_insets(look.corners, unit, true);
    let span = area.width - tl - tr;
    if span <= 4 * unit || area.height < edge_w * 2 + 6 * unit {
        return;
    }
    let crown_h = (3 * unit).min(area.height / 7).max(2 * unit);
    stained_frieze(
        painter,
        theme,
        Area::new(area.x + tl, area.y + edge_w, span, crown_h),
        face_col,
        None,
        panes,
        strength,
    );
    let gold = theme.palette.shell.status.warning;
    painter.part(Part::Edge);
    painter.fill(
        Area::new(area.x + tl, area.y + edge_w + crown_h, span, unit),
        blend(face_col, gold, (strength * 0.52).clamp(0.18, 0.55)),
    );
}

pub(super) fn card_overlay(
    painter: &mut dyn Painter,
    theme: &Theme,
    area: Area,
    look: &Look,
    state: State,
) {
    if high_contrast() || area.is_empty() {
        return;
    }
    let Some(face_col) = look.face(state) else {
        return;
    };
    let unit = painter.unit();
    let edge_w = look
        .edge
        .map_or(unit, |edge| ((edge.width.round() as i32) * unit).max(unit));
    let (tl, tr) = edge_insets(look.corners, unit, true);
    let span = area.width - tl - tr;
    if span > 2 * unit && area.height >= edge_w * 2 + 4 * unit {
        painter.part(Part::State);
        painter.fill(
            Area::new(area.x + tl, area.y + edge_w, span, unit),
            blend(face_col, theme.palette.widgets.shared_bevel_light, 0.22),
        );
    }
    if (state.selected || state.hovered) && area.height >= 8 * unit {
        let accent = theme.palette.shell.focus_border;
        let strip_h = (area.height - 2 * tl.max(edge_w + unit)).max(2 * unit);
        let strip_y = area.y + (area.height - strip_h) / 2;
        let strip_w = if state.selected { 2 * unit } else { unit };
        painter.part(Part::State);
        painter.fill(
            Area::new(area.x + edge_w, strip_y, strip_w, strip_h),
            if state.selected {
                accent
            } else {
                blend(face_col, accent, 0.55)
            },
        );
    }
}

pub(super) fn bar_overlay(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look) {
    if high_contrast() || area.is_empty() {
        return;
    }
    let Some(face_col) = look.rest else {
        return;
    };
    let unit = painter.unit();
    let edge_w = look
        .edge
        .map_or(unit, |edge| ((edge.width.round() as i32) * unit).max(unit));
    if area.width >= area.height {
        let sheen_h = (area.height / 3).max(unit);
        painter.part(Part::State);
        painter.gradient(
            Area::new(area.x, area.y + edge_w, area.width, sheen_h),
            Corners::SQUARE,
            Fill::Linear {
                from: [0.5, 0.0],
                to: [0.5, 1.0],
                colors: [
                    blend(
                        Color::TRANSPARENT,
                        theme.palette.widgets.shared_bevel_light,
                        0.14,
                    ),
                    blend(
                        Color::TRANSPARENT,
                        theme.palette.widgets.shared_bevel_light,
                        0.0,
                    ),
                ],
            },
        );
        let frieze_h = (3 * unit).min((area.height - edge_w).max(unit));
        let panes = ((area.width / (110 * unit).max(1)) as usize).clamp(5, 14);
        stained_frieze(
            painter,
            theme,
            Area::new(area.x, area.y + edge_w, area.width, frieze_h),
            face_col,
            None,
            panes,
            0.62,
        );
        let gold = theme.palette.shell.status.warning;
        painter.part(Part::Edge);
        painter.fill(
            Area::new(area.x, area.y + edge_w + frieze_h, area.width, unit),
            blend(face_col, gold, 0.34),
        );
    } else {
        let frieze_w = (2 * unit).min((area.width - edge_w).max(unit));
        let palette = jewels(theme, None);
        let panes = ((area.height / (120 * unit).max(1)) as usize).clamp(4, 12);
        let mut y = area.y;
        for index in 0..panes {
            let next_y = area.y + ((index as i32 + 1) * area.height) / (panes as i32);
            let h = (next_y - y).max(unit).min(area.bottom() - y);
            if h > 0 {
                painter.part(Part::State);
                painter.fill(
                    Area::new(area.x + edge_w, y, frieze_w, h),
                    blend(face_col, palette[index % palette.len()], 0.52),
                );
            }
            y += h;
        }
    }
}

pub(super) fn bar_button_overlay(
    painter: &mut dyn Painter,
    theme: &Theme,
    area: Area,
    look: &Look,
    state: State,
) {
    if high_contrast() || area.is_empty() {
        return;
    }
    let Some(face_col) = look.face(state) else {
        return;
    };
    let unit = painter.unit();
    let (tl, tr) = edge_insets(look.corners, unit, true);
    let (bl, br) = edge_insets(look.corners, unit, false);
    let top_w = area.width - tl - tr;
    let bot_w = area.width - bl - br;
    if top_w > unit && area.height >= 6 * unit {
        painter.part(Part::State);
        painter.fill(
            Area::new(area.x + tl, area.y + unit, top_w, unit),
            blend(
                face_col,
                theme.palette.widgets.shared_bevel_light,
                if state.selected || state.hovered {
                    0.34
                } else {
                    0.18
                },
            ),
        );
    }
    if (state.selected || state.hovered || state.pressed)
        && bot_w > 2 * unit
        && area.height >= 6 * unit
    {
        let accent = if state.pressed {
            theme.palette.shell.status_active
        } else {
            theme.palette.shell.focus_border
        };
        let rail_h = if state.selected { 2 * unit } else { unit };
        let rail_y = area.bottom() - rail_h - unit;
        let beacon_w = if state.selected {
            bot_w
        } else {
            (bot_w * 3 / 5).max(2 * unit)
        };
        let beacon_x = area.x + bl + (bot_w - beacon_w) / 2;
        painter.part(Part::State);
        painter.fill(
            Area::new(beacon_x, rail_y, beacon_w, rail_h),
            if state.selected {
                accent
            } else {
                blend(face_col, accent, 0.72)
            },
        );
    }
}

fn corner_medallion(
    painter: &mut dyn Painter,
    theme: &Theme,
    area: Area,
    jewel: Color,
    gold: Color,
    glow: Option<Glow>,
) {
    if area.is_empty() {
        return;
    }
    let unit = painter.unit();
    let radius = (area.width.min(area.height) as f32 / (2.0 * unit as f32)).max(1.0);
    let lead = blend(
        theme.palette.shell.panel,
        theme.palette.widgets.shared_bevel_shadow,
        0.88,
    );
    let crystal = blend(jewel, theme.palette.widgets.shared_bevel_light, 0.72);
    let rim_color = blend(gold, theme.palette.widgets.shared_bevel_light, 0.25);

    painter.part(Part::Edge);
    painter.shaped(&Shaped {
        area,
        corners: Corners::all(Corner::Round(radius)),
        fill: Fill::Solid(lead),
        edge: Some(Edge::new(1.0, rim_color)),
        glow,
    });

    let inset = (2 * unit).min(area.width / 4).max(unit);
    let core = Area::new(
        area.x + inset,
        area.y + inset,
        area.width - 2 * inset,
        area.height - 2 * inset,
    );
    if core.width >= 3 * unit && core.height >= 3 * unit {
        let core_r = (core.width.min(core.height) as f32 / (2.0 * unit as f32)).max(1.0);
        painter.part(Part::State);
        painter.shaped(&Shaped {
            area: core,
            corners: Corners::all(Corner::Round(core_r)),
            fill: Fill::Radial {
                center: [0.38, 0.35],
                radius: 0.72,
                colors: [crystal, jewel],
            },
            edge: None,
            glow: None,
        });
    }

    let star = (3 * unit).min(core.width.min(core.height));
    if star >= 2 * unit {
        let sx = area.x + (area.width - star) / 2;
        let sy = area.y + (area.height - star) / 2;
        let cut = (star as f32 / (2.0 * unit as f32)).max(0.5);
        painter.part(Part::Mark);
        painter.shaped(&Shaped {
            area: Area::new(sx, sy, star, star),
            corners: Corners::all(Corner::Cut(cut)),
            fill: Fill::Solid(theme.palette.widgets.shared_bevel_light),
            edge: None,
            glow: None,
        });
    }
}

fn trefoil_pearl(painter: &mut dyn Painter, theme: &Theme, area: Area, jewel: Color, gold: Color) {
    if area.is_empty() {
        return;
    }
    let unit = painter.unit();
    let radius = (area.width.min(area.height) as f32 / (2.0 * unit as f32)).max(1.0);
    let lead = blend(
        theme.palette.shell.panel,
        theme.palette.widgets.shared_bevel_shadow,
        0.85,
    );
    let rim = blend(gold, theme.palette.widgets.shared_bevel_light, 0.22);
    painter.part(Part::Edge);
    painter.shaped(&Shaped {
        area,
        corners: Corners::all(Corner::Round(radius)),
        fill: Fill::Solid(lead),
        edge: Some(Edge::new(1.0, rim)),
        glow: None,
    });
    let inset = unit;
    if area.width > 2 * inset + unit && area.height > 2 * inset + unit {
        let inner = Area::new(
            area.x + inset,
            area.y + inset,
            area.width - 2 * inset,
            area.height - 2 * inset,
        );
        let ir = (inner.width.min(inner.height) as f32 / (2.0 * unit as f32)).max(0.5);
        painter.part(Part::State);
        painter.shaped(&Shaped {
            area: inner,
            corners: Corners::all(Corner::Round(ir)),
            fill: Fill::Solid(blend(jewel, theme.palette.widgets.shared_bevel_light, 0.28)),
            edge: None,
            glow: None,
        });
    }
}

fn stained_frieze_vertical(
    painter: &mut dyn Painter,
    theme: &Theme,
    strip: Area,
    face: Color,
    primary: Option<Color>,
    panes: usize,
    strength: f32,
) {
    let unit = painter.unit();
    if strip.is_empty() || panes == 0 || strip.height < (panes as i32) * 3 * unit {
        return;
    }
    let palette = jewels(theme, primary);
    let lead = blend(face, theme.palette.widgets.shared_bevel_shadow, 0.84);
    let came = unit;
    let total_came = (panes.saturating_sub(1) as i32) * came;
    let usable = strip.height - total_came;
    if usable <= 0 {
        return;
    }
    let mut y = strip.y;
    for index in 0..panes {
        let next_end =
            strip.y + ((index as i32 + 1) * usable) / (panes as i32) + (index as i32) * came;
        let height = (next_end - y).max(unit).min(strip.bottom() - y);
        if height > 0 {
            let pane_col = blend(face, palette[(index + 2) % palette.len()], strength);
            painter.part(Part::State);
            painter.fill(Area { y, height, ..strip }, pane_col);
        }
        y += height;
        if index + 1 < panes && y < strip.bottom() {
            let lead_h = came.min(strip.bottom() - y);
            painter.part(Part::Edge);
            painter.fill(
                Area {
                    y,
                    height: lead_h,
                    ..strip
                },
                lead,
            );
            y += lead_h;
        }
    }
}

/// Continuous leaded stained-glass focus frame drawn strictly outside `window` (client pixels
/// untouched), with corner rosettes and edge keystones. Caller draws plain bands in high contrast.
pub(super) fn cathedral_frame(
    painter: &mut dyn Painter,
    theme: &Theme,
    window: Area,
    reach: i32,
    color: Color,
    glow: Option<Glow>,
) {
    let bands = focus_bands(window, reach);
    painter.part(Part::Edge);
    let unit = painter.unit();
    if let Some(glow) = glow {
        for band in bands.iter().filter(|band| !band.is_empty()) {
            painter.glow(*band, Corners::SQUARE, glow);
        }
    }

    let face = theme.palette.shell.panel;
    let lead = blend(face, theme.palette.widgets.shared_bevel_shadow, 0.86);
    let gold = theme.palette.shell.status.warning;
    let palette = jewels(theme, Some(color));

    for band in bands.iter().filter(|band| !band.is_empty()) {
        painter.part(Part::Edge);
        painter.fill(*band, lead);
    }

    let h_panes = ((window.width / (48 * unit).max(1)) as usize).clamp(5, 15);
    let v_panes = ((window.height / (48 * unit).max(1)) as usize).clamp(4, 12);
    let inset_h = if reach >= 3 * unit { unit } else { 0 };
    let glass_t = (reach - inset_h).max(unit);

    if !bands[0].is_empty() {
        stained_frieze(
            painter,
            theme,
            Area::new(bands[0].x, bands[0].y + inset_h, bands[0].width, glass_t),
            face,
            Some(color),
            h_panes,
            0.88,
        );
        if inset_h > 0 {
            painter.part(Part::Edge);
            painter.fill(
                Area::new(bands[0].x, bands[0].y, bands[0].width, unit),
                blend(gold, color, 0.35),
            );
        }
    }
    if !bands[1].is_empty() {
        stained_frieze(
            painter,
            theme,
            Area::new(bands[1].x, bands[1].y, bands[1].width, glass_t),
            face,
            Some(color),
            h_panes,
            0.82,
        );
        if inset_h > 0 {
            painter.part(Part::Edge);
            painter.fill(
                Area::new(bands[1].x, bands[1].bottom() - unit, bands[1].width, unit),
                blend(gold, color, 0.35),
            );
        }
    }
    if !bands[2].is_empty() {
        stained_frieze_vertical(
            painter,
            theme,
            Area::new(bands[2].x + inset_h, bands[2].y, glass_t, bands[2].height),
            face,
            Some(color),
            v_panes,
            0.82,
        );
    }
    if !bands[3].is_empty() {
        stained_frieze_vertical(
            painter,
            theme,
            Area::new(bands[3].x, bands[3].y, glass_t, bands[3].height),
            face,
            Some(color),
            v_panes,
            0.82,
        );
    }

    if window.width < 32 * unit || window.height < 32 * unit {
        return;
    }

    let med = (reach * 3 + 3 * unit).clamp(10 * unit, 14 * unit);
    let pearl = (med / 2).clamp(5 * unit, 7 * unit);
    let corner_glow = glow.map(|g| Glow {
        offset: [0.0, 0.0],
        blur: (g.blur * 0.65).max(4.0),
        spread: 0.0,
        color: g.color,
    });

    let medallions = [
        (
            Area::new(window.x - med, window.y - med, med, med),
            palette[3],
            Area::new(window.x, window.y - pearl, pearl, pearl),
            Area::new(window.x - pearl, window.y, pearl, pearl),
            palette[4],
        ),
        (
            Area::new(window.right(), window.y - med, med, med),
            palette[4],
            Area::new(window.right() - pearl, window.y - pearl, pearl, pearl),
            Area::new(window.right(), window.y, pearl, pearl),
            palette[1],
        ),
        (
            Area::new(window.right(), window.bottom(), med, med),
            palette[2],
            Area::new(window.right() - pearl, window.bottom(), pearl, pearl),
            Area::new(window.right(), window.bottom() - pearl, pearl, pearl),
            palette[0],
        ),
        (
            Area::new(window.x - med, window.bottom(), med, med),
            palette[1],
            Area::new(window.x, window.bottom(), pearl, pearl),
            Area::new(window.x - pearl, window.bottom() - pearl, pearl, pearl),
            palette[3],
        ),
    ];

    for (med_area, med_jewel, pearl_h, pearl_v, bud_jewel) in medallions {
        trefoil_pearl(painter, theme, pearl_h, bud_jewel, gold);
        trefoil_pearl(painter, theme, pearl_v, bud_jewel, gold);
        corner_medallion(painter, theme, med_area, med_jewel, gold, corner_glow);
    }

    let key = (reach * 2 + unit).clamp(6 * unit, 8 * unit);
    let key_cut = (key as f32 / (2.0 * unit as f32)).max(1.0);
    let mid_x = window.x + (window.width - key) / 2;
    let mid_y = window.y + (window.height - key) / 2;
    let keystones = [
        (Area::new(mid_x, window.y - key, key, key), palette[0]),
        (Area::new(mid_x, window.bottom(), key, key), palette[4]),
        (Area::new(window.x - key, mid_y, key, key), palette[1]),
        (Area::new(window.right(), mid_y, key, key), palette[2]),
    ];
    for (area, jewel) in keystones {
        painter.part(Part::Edge);
        painter.shaped(&Shaped {
            area,
            corners: Corners::all(Corner::Cut(key_cut)),
            fill: Fill::Solid(blend(jewel, gold, 0.22)),
            edge: Some(Edge::new(1.0, lead)),
            glow: None,
        });
    }
}

/// Leaded jewel capture outline drawn inside `area` for screenshot/screen-share regions, falling
/// back to `frame_bands` under high contrast.
pub(super) fn cathedral_capture_frame(
    painter: &mut dyn Painter,
    theme: &Theme,
    area: Area,
    thickness: i32,
    color: Color,
) {
    let inner = Area::new(
        area.x + thickness,
        area.y + thickness,
        (area.width - 2 * thickness).max(0),
        (area.height - 2 * thickness).max(0),
    );
    if high_contrast() || inner.width <= 0 || inner.height <= 0 {
        painter.part(Part::Edge);
        for band in frame_bands(area, thickness)
            .into_iter()
            .filter(|band| !band.is_empty())
        {
            painter.fill(band, color);
        }
        return;
    }
    cathedral_frame(painter, theme, inner, thickness, color, None);
}

/// Leaded-glass lattice for opaque curtains: double-ruled mullions 72 logical pixels apart with
/// intersection bosses, always drawn over the complete opaque sheet and omitted under high
/// contrast.
pub(super) fn curtain_lattice(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look) {
    if high_contrast() || area.is_empty() {
        return;
    }
    let unit = painter.unit();
    let spacing = 72 * unit;
    let line = unit;
    let boss = 3 * unit;
    let lead = look.mark;
    let accent = blend(lead, theme.palette.shell.focus_border, 0.40);

    painter.part(Part::Mark);
    let mut x = area.x + (-area.x).rem_euclid(spacing);
    while x < area.right() {
        painter.fill(
            Area {
                x,
                width: line.min(area.right() - x),
                ..area
            },
            lead,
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
            lead,
        );
        y += spacing;
    }
    let start_x = area.x + (-area.x).rem_euclid(spacing);
    let start_y = area.y + (-area.y).rem_euclid(spacing);
    let mut iy = start_y;
    while iy < area.bottom() {
        let mut ix = start_x;
        while ix < area.right() {
            let bx = (ix - unit).max(area.x);
            let by = (iy - unit).max(area.y);
            let bw = boss.min(area.right() - bx);
            let bh = boss.min(area.bottom() - by);
            if bw > 0 && bh > 0 {
                painter.fill(Area::new(bx, by, bw, bh), accent);
            }
            ix += spacing;
        }
        iy += spacing;
    }
}

pub(super) fn field_overlay(
    painter: &mut dyn Painter,
    theme: &Theme,
    area: Area,
    look: &Look,
    state: State,
) {
    if high_contrast() || state.disabled || area.is_empty() {
        return;
    }
    let Some(face_col) = look.face(state) else {
        return;
    };
    let unit = painter.unit();
    let edge_w = look
        .edge
        .map_or(unit, |edge| ((edge.width.round() as i32) * unit).max(unit));
    if area.height < edge_w * 2 + 4 * unit || area.width < 12 * unit {
        return;
    }
    let bevel = look.bevel_in(theme);
    let (tl, tr) = edge_insets(look.corners, unit, true);
    let (bl, br) = edge_insets(look.corners, unit, false);
    let top_x = area.x + tl.max(edge_w);
    let top_w = area.width - tl.max(edge_w) - tr.max(edge_w);
    if top_w > 2 * unit {
        painter.part(Part::Edge);
        painter.fill(
            Area::new(top_x, area.y + edge_w, top_w, unit),
            blend(face_col, bevel.shade, 0.55),
        );
    }
    let bot_x = area.x + bl.max(edge_w);
    let bot_w = area.width - bl.max(edge_w) - br.max(edge_w);
    if bot_w > 2 * unit {
        let palette = jewels(theme, None);
        let accent = if state.focused {
            blend(palette[0], palette[4], 0.35)
        } else if state.hovered {
            blend(face_col, palette[0], 0.55)
        } else {
            blend(face_col, bevel.light, 0.22)
        };
        let rail_h = if state.focused { 2 * unit } else { unit };
        painter.part(Part::State);
        painter.fill(
            Area::new(bot_x, area.bottom() - edge_w - rail_h, bot_w, rail_h),
            accent,
        );
        if state.focused && bot_w >= 14 * unit {
            let gem = 3 * unit;
            let py = area.bottom() - edge_w - gem;
            let cut = Corner::Cut(1.5);
            for gx in [bot_x, bot_x + bot_w - gem] {
                painter.shaped(&Shaped {
                    area: Area::new(gx, py, gem, gem),
                    corners: Corners::all(cut),
                    fill: Fill::Solid(palette[4]),
                    edge: None,
                    glow: None,
                });
            }
        }
    }
}

pub(super) fn check_box_draw(
    painter: &mut dyn Painter,
    theme: &Theme,
    area: Area,
    look: &Look,
    state: State,
) {
    if high_contrast() {
        face(painter, area, look, state);
        if state.selected {
            let inset = if look.family == Family::Mutator {
                0
            } else {
                CHECK_MARK_INSET
            };
            painter.part(Part::Mark);
            if look.family == Family::Shell {
                painter.fill(area.inset(inset), look.mark);
            } else {
                painter.icon(area.inset(inset), Icon::Check, look.mark);
            }
        }
        return;
    }
    face(painter, area, look, state);
    let unit = painter.unit();
    let palette = jewels(theme, None);
    if !state.disabled && area.width >= 6 * unit && area.height >= 6 * unit {
        let bevel = look.bevel_in(theme);
        let (tl, tr) = edge_insets(look.corners, unit, true);
        let x = area.x + tl.min(area.width / 4);
        let w = (area.width - (tl + tr).min(area.width / 2)).max(unit);
        painter.part(Part::Edge);
        painter.fill(
            Area::new(x, area.y + unit, w, unit),
            blend(look.face(state).unwrap_or(palette[0]), bevel.light, 0.34),
        );
    }
    if state.selected {
        let jewel_fill = blend(
            look.face(state).unwrap_or(palette[0]),
            palette[1],
            if state.disabled { 0.15 } else { 0.42 },
        );
        let inner = area.inset(2 * unit);
        if !inner.is_empty() && !state.disabled {
            painter.part(Part::State);
            painter.shaped(&Shaped {
                area: inner,
                corners: Corners::all(Corner::Cut(1.5)),
                fill: Fill::Solid(jewel_fill),
                edge: None,
                glow: None,
            });
        }
        painter.part(Part::Mark);
        if look.family == Family::Shell {
            let gem = area.inset(CHECK_MARK_INSET);
            if !gem.is_empty() {
                let cut = Corner::Cut(
                    ((gem.width.min(gem.height) as f32) / (2.0 * unit as f32)).max(1.0),
                );
                painter.shaped(&Shaped {
                    area: gem,
                    corners: Corners::all(cut),
                    fill: Fill::Solid(look.mark),
                    edge: None,
                    glow: None,
                });
            }
        } else if look.mark.alpha() > 0 {
            let inset = if look.family == Family::Mutator {
                0
            } else {
                CHECK_MARK_INSET
            };
            painter.icon(area.inset(inset), Icon::Check, look.mark);
        }
    }
}

pub(super) fn switch_draw(
    painter: &mut dyn Painter,
    theme: &Theme,
    area: Area,
    look: &Look,
    state: State,
) {
    let unit = painter.unit();
    let inset = if look.family == Family::Mutator {
        MUTATOR_SWITCH_KNOB_INSET
    } else if matches!(
        look.family,
        Family::Widgets | Family::Forms | Family::Settings
    ) {
        SWITCH_KNOB_INSET
    } else {
        2
    };
    let side = (area.height - inset * 2).max(1);
    let knob_x = if state.selected {
        area.right() - inset - side
    } else if state.mixed {
        area.x + (area.width - side) / 2
    } else {
        area.x + inset
    };
    let knob = Area::new(knob_x, area.y + inset, side, side);

    if high_contrast() {
        let track_corners = if matches!(
            look.family,
            Family::Widgets | Family::Forms | Family::Settings
        ) {
            Corners::all(Corner::Round((area.height / 2) as f32))
        } else {
            look.corners
        };
        face(
            painter,
            area,
            &Look {
                corners: track_corners,
                ..*look
            },
            state,
        );
        painter.part(Part::Ground);
        painter.shaped(&Shaped {
            corners: Corners::all(Corner::Round((side / 2) as f32)),
            ..Shaped::plain(knob, look.mark)
        });
        return;
    }

    let track_cut = ((area.height as f32) / (3.0 * unit as f32)).clamp(2.0, 8.0);
    let track_corners = Corners::all(Corner::Cut(track_cut));
    let palette = jewels(theme, None);
    let lead = theme.palette.widgets.shared_bevel_shadow;
    face(
        painter,
        area,
        &Look {
            corners: track_corners,
            ..*look
        },
        state,
    );
    if state.selected && !state.disabled && area.width > side + inset * 2 + 6 * unit {
        let strip_h = (area.height - inset * 2 - 2 * unit).max(2 * unit);
        let strip = Area::new(
            area.x + inset + unit,
            area.y + (area.height - strip_h) / 2,
            (knob.x - area.x - inset - 2 * unit).max(0),
            strip_h,
        );
        let base = look.face(state).unwrap_or(palette[0]);
        stained_frieze(painter, theme, strip, base, Some(palette[2]), 3, 0.55);
    }
    let knob_cut = ((side as f32) / (2.4 * unit as f32)).max(1.5);
    let knob_glow = if state.selected && !state.disabled {
        Some(Glow {
            offset: [0.0, 0.0],
            blur: 6.0,
            spread: 0.0,
            color: palette[4].with_alpha(120),
        })
    } else {
        None
    };
    painter.part(Part::Ground);
    painter.shaped(&Shaped {
        area: knob,
        corners: Corners::all(Corner::Cut(knob_cut)),
        fill: Fill::Solid(look.mark),
        edge: Some(Edge::new(1.0, blend(look.mark, lead, 0.72))),
        glow: knob_glow,
    });
    if !state.disabled && side >= 8 * unit {
        let core_r = (side / 3).max(2 * unit);
        let core = Area::new(
            knob.x + (side - core_r) / 2,
            knob.y + (side - core_r) / 2,
            core_r,
            core_r,
        );
        let core_col = if state.selected {
            blend(look.mark, palette[4], 0.55)
        } else {
            blend(look.mark, palette[0], 0.35)
        };
        painter.part(Part::State);
        painter.shaped(&Shaped {
            area: core,
            corners: Corners::all(Corner::Cut((core_r as f32 / (2.0 * unit as f32)).max(1.0))),
            fill: Fill::Solid(core_col),
            edge: None,
            glow: None,
        });
    }
}

pub(super) fn slider_track_draw(
    painter: &mut dyn Painter,
    theme: &Theme,
    track: Area,
    filled: Area,
    look: &Look,
) {
    if high_contrast() {
        let corners = if matches!(
            look.family,
            Family::Widgets | Family::Forms | Family::Settings
        ) {
            Corners::all(Corner::Round((track.height / 2) as f32))
        } else {
            look.corners
        };
        face(painter, track, &Look { corners, ..*look }, State::REST);
        if let (Some(color), false) = (look.selected, filled.is_empty()) {
            painter.part(Part::State);
            painter.shaped(&Shaped {
                corners,
                ..Shaped::plain(filled, color)
            });
        }
        return;
    }
    let unit = painter.unit();
    let track_cut = ((track.height as f32) / (2.5 * unit as f32)).clamp(1.0, 4.0);
    let corners = Corners::all(Corner::Cut(track_cut));
    face(painter, track, &Look { corners, ..*look }, State::REST);
    if !filled.is_empty() {
        let fill_look = Look {
            mark: look.selected.unwrap_or(look.mark),
            ..*look
        };
        progress_mosaic(painter, theme, filled, corners, &fill_look);
    }
}

pub(super) fn slider_handle_draw(
    painter: &mut dyn Painter,
    theme: &Theme,
    handle: Area,
    look: &Look,
    state: State,
) {
    let part = if matches!(
        look.family,
        Family::Widgets | Family::Forms | Family::Settings
    ) {
        Part::Ground
    } else {
        Part::Mark
    };
    let color = look.pressed.filter(|_| state.pressed).unwrap_or(look.mark);
    if high_contrast() {
        painter.part(part);
        painter.shaped(&Shaped {
            corners: look.corners,
            ..Shaped::plain(handle, color)
        });
        return;
    }
    let unit = painter.unit();
    let palette = jewels(theme, None);
    let lead = theme.palette.widgets.shared_bevel_shadow;
    let side = handle.width.min(handle.height);
    let diamond = Corner::Cut(((side as f32) / (2.0 * unit as f32)).max(1.5));
    let glow = if (state.hovered || state.pressed) && !state.disabled {
        Some(Glow {
            offset: [0.0, 0.0],
            blur: 8.0,
            spread: 0.0,
            color: palette[4].with_alpha(150),
        })
    } else {
        None
    };
    painter.part(part);
    painter.shaped(&Shaped {
        area: handle,
        corners: Corners::all(diamond),
        fill: Fill::Solid(color),
        edge: Some(Edge::new(1.5, blend(color, lead, 0.72))),
        glow,
    });
    if !state.disabled && side >= 8 * unit {
        let inner = handle.inset((side / 3).max(2 * unit));
        if !inner.is_empty() {
            let icut = Corner::Cut(
                ((inner.width.min(inner.height) as f32) / (2.0 * unit as f32)).max(1.0),
            );
            painter.part(Part::State);
            painter.shaped(&Shaped {
                area: inner,
                corners: Corners::all(icut),
                fill: Fill::Solid(blend(color, palette[4], 0.62)),
                edge: None,
                glow: None,
            });
        }
    }
}

pub(super) fn scrollbar_draw(
    painter: &mut dyn Painter,
    theme: &Theme,
    track: Area,
    thumb: Area,
    look: &Look,
    state: State,
) {
    let thumb_face = look.pressed.filter(|_| state.pressed).unwrap_or(look.mark);
    if high_contrast() {
        if let Some(color) = look.rest {
            painter.part(Part::Ground);
            painter.fill(track, color);
        }
        painter.part(Part::Mark);
        painter.shaped(&Shaped {
            corners: look.corners,
            ..Shaped::plain(thumb, thumb_face)
        });
        return;
    }
    let unit = painter.unit();
    let palette = jewels(theme, None);
    let lead = theme.palette.widgets.shared_bevel_shadow;
    if let Some(color) = look.rest {
        painter.part(Part::Ground);
        painter.fill(track, color);
    }
    if thumb.is_empty() {
        return;
    }
    let cut = ((thumb.width.min(thumb.height) as f32) / (3.0 * unit as f32)).clamp(1.0, 4.0);
    painter.part(Part::Mark);
    painter.shaped(&Shaped {
        area: thumb,
        corners: Corners::all(Corner::Cut(cut)),
        fill: Fill::Solid(thumb_face),
        edge: Some(Edge::new(1.0, blend(thumb_face, lead, 0.7))),
        glow: None,
    });
    let spine = blend(
        thumb_face,
        palette[4],
        if state.pressed { 0.72 } else { 0.42 },
    );
    if thumb.height >= thumb.width && thumb.height >= 12 * unit && thumb.width >= 4 * unit {
        let sx = thumb.x + (thumb.width - unit) / 2;
        painter.part(Part::State);
        painter.fill(
            Area::new(sx, thumb.y + 3 * unit, unit, thumb.height - 6 * unit),
            spine,
        );
    } else if thumb.width > thumb.height && thumb.width >= 12 * unit && thumb.height >= 4 * unit {
        let sy = thumb.y + (thumb.height - unit) / 2;
        painter.part(Part::State);
        painter.fill(
            Area::new(thumb.x + 3 * unit, sy, thumb.width - 6 * unit, unit),
            spine,
        );
    }
}

pub(super) fn menu_item_overlay(
    painter: &mut dyn Painter,
    theme: &Theme,
    area: Area,
    look: &Look,
    state: State,
) {
    if high_contrast() || state.disabled || !(state.hovered || state.selected) || area.is_empty() {
        return;
    }
    let Some(face_col) = look.face(state) else {
        return;
    };
    let unit = painter.unit();
    if area.width < 12 * unit || area.height < 6 * unit {
        return;
    }
    let palette = jewels(theme, None);
    let bevel = look.bevel_in(theme);
    let (tl, tr) = edge_insets(look.corners, unit, true);
    let top_x = area.x + tl;
    let top_w = area.width - tl - tr;
    if top_w > 4 * unit {
        painter.part(Part::Edge);
        painter.fill(
            Area::new(top_x, area.y, top_w, unit),
            blend(face_col, bevel.light, 0.30),
        );
    }
    let gem = (3 * unit).min(area.height / 2);
    if gem >= 2 * unit {
        let gx = area.x + 2 * unit;
        let gy = area.y + (area.height - gem) / 2;
        painter.part(Part::State);
        painter.shaped(&Shaped {
            area: Area::new(gx, gy, gem, gem),
            corners: Corners::all(Corner::Cut((gem as f32 / (2.0 * unit as f32)).max(1.0))),
            fill: Fill::Solid(palette[4]),
            edge: None,
            glow: None,
        });
    }
}

pub(super) fn lock_field_overlay(
    painter: &mut dyn Painter,
    theme: &Theme,
    area: Area,
    look: &Look,
    state: State,
) {
    if high_contrast() || area.is_empty() {
        return;
    }
    field_overlay(painter, theme, area, look, state);
    let unit = painter.unit();
    if area.width < 24 * unit || area.height < 10 * unit {
        return;
    }
    let palette = jewels(theme, None);
    let (tl, tr) = edge_insets(look.corners, unit, true);
    let x = area.x + tl;
    let w = area.width - tl - tr;
    if w > 8 * unit {
        painter.part(Part::State);
        painter.fill(
            Area::new(x, area.y + unit, w, unit),
            blend(look.face(state).unwrap_or(palette[0]), palette[4], 0.45),
        );
    }
}

/// Mutator chat-bubble accent: 3-pane vertical jewel ribbon inlaid along the leading edge, strictly
/// inside concave corner scoops and clear of message text.
pub(super) fn chat_bubble_overlay(
    painter: &mut dyn Painter,
    theme: &Theme,
    area: Area,
    look: &Look,
    state: State,
) {
    if high_contrast() || state.disabled || area.is_empty() {
        return;
    }
    let Some(face_col) = look.face(state) else {
        return;
    };
    let unit = painter.unit();
    let edge_w = look
        .edge
        .map_or(unit, |edge| ((edge.width.round() as i32) * unit).max(unit));
    if area.width < 24 * unit || area.height < 14 * unit {
        return;
    }
    let palette = jewels(theme, None);
    let bevel = look.bevel_in(theme);
    let (tl, tr) = edge_insets(look.corners, unit, true);
    let (bl, _) = edge_insets(look.corners, unit, false);
    let top_x = area.x + tl.max(edge_w);
    let top_w = area.width - tl.max(edge_w) - tr.max(edge_w);
    if top_w > 6 * unit {
        painter.part(Part::Edge);
        painter.fill(
            Area::new(top_x, area.y + edge_w, top_w, unit),
            blend(face_col, bevel.light, 0.24),
        );
    }
    let strip_top = area.y + tl.max(edge_w + 2 * unit);
    let strip_bot = area.bottom() - bl.max(edge_w + 2 * unit);
    let strip_h = strip_bot - strip_top;
    if strip_h >= 9 * unit {
        let strip_w = 2 * unit;
        let strip_x = area.x + edge_w;
        let lead = blend(face_col, bevel.shade, 0.80);
        let panes = 3;
        let usable = strip_h - (panes - 1) * unit;
        let mut y = strip_top;
        for idx in 0..panes {
            let next_end = strip_top + ((idx + 1) * usable) / panes + idx * unit;
            let h = (next_end - y).max(unit).min(strip_bot - y);
            if h > 0 {
                let col = blend(face_col, palette[idx as usize % palette.len()], 0.62);
                painter.part(Part::State);
                painter.fill(Area::new(strip_x, y, strip_w, h), col);
            }
            y += h;
            if idx + 1 < panes && y < strip_bot {
                painter.part(Part::Edge);
                painter.fill(
                    Area::new(strip_x, y, strip_w, unit.min(strip_bot - y)),
                    lead,
                );
                y += unit;
            }
        }
    }
}
