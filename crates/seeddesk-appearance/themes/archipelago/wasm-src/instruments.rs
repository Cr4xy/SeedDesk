//! Engraved nautical chart instruments (compass rose, graticule registration
//! crosses, and top scale comb) rendered via `VectorPathBuilder` with bevelled
//! joins, clockwise `NonZero` winding, and bounded HiDPI tile extents.

use seeddesk_theme_kit::math::{floor, sin_cos, PI};
use seeddesk_theme_sdk::{
    rgba_u32, DecorationLayer, LineCap, LineJoin, PathStyle, Stroke, VectorPathBuilder,
};

/// Sea-level sand/brass (`#ffde99`), matching `bands[4]` of `archipelago`.
const BRASS: u32 = rgba_u32(255, 222, 153, 255);
/// Highlight facet ivory: `mix(brass, white, 0.56)` -> `(255, 240, 210)`.
const IVORY: u32 = rgba_u32(255, 240, 210, 255);
/// Deep sea navy (`#06233e`) for shaded compass facets and hub.
const NAVY: u32 = rgba_u32(6, 35, 62, 255);
/// Subtle brass baseline (`0.43` alpha) for the top scale bar.
const BRASS_RULE: u32 = rgba_u32(255, 222, 153, 110);
/// Crisp brass ticks (`0.70` alpha) for the top scale bar.
const BRASS_TICK: u32 = rgba_u32(255, 222, 153, 179);
/// Graticule registration cross ink (`#9edada` at `0.43` alpha).
const GRATICULE_INK: u32 = rgba_u32(158, 218, 218, 110);

/// Cubic Bézier handle factor for a quarter-circle arc (`4/3 * (sqrt(2) - 1)`).
const KAPPA: f32 = 0.552_284_8;

/// Maximum device-pixel width of one vector path chunk, keeping every tile
/// well below `MAX_VECTOR_TILE_DIMENSION` (2048 px) even at 3x HiDPI.
const MAX_CHUNK_DEV_PX: f32 = 1024.0;

#[inline]
const fn bevel_stroke(rgba: u32, width: f32) -> PathStyle {
    PathStyle::stroked(Stroke {
        rgba,
        width,
        cap: LineCap::Butt,
        join: LineJoin::Bevel,
        miter_limit: 2.0,
    })
}

/// Appends a triangle with strictly positive screen-space signed area
/// (clockwise winding in y-down coordinates) so adjacent `NonZero` facets
/// never cancel into holes.
fn push_cw_triangle(path: &mut VectorPathBuilder<128>, a: [f32; 2], b: [f32; 2], c: [f32; 2]) {
    let cross = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
    if cross >= 0.0 {
        path.move_to(a).line_to(b).line_to(c).close();
    } else {
        path.move_to(a).line_to(c).line_to(b).close();
    }
}

/// Appends a closed circle in clockwise screen-space winding (top -> right ->
/// bottom -> left -> top) using four cubic Bézier quadrants.
fn push_cw_circle(path: &mut VectorPathBuilder<128>, cx: f32, cy: f32, r: f32) {
    let k = r * KAPPA;
    path.move_to([cx, cy - r])
        .cubic_to([cx + k, cy - r], [cx + r, cy - k], [cx + r, cy])
        .cubic_to([cx + r, cy + k], [cx + k, cy + r], [cx, cy + r])
        .cubic_to([cx - k, cy + r], [cx - r, cy + k], [cx - r, cy])
        .cubic_to([cx - r, cy - k], [cx - k, cy - r], [cx, cy - r])
        .close();
}

/// Unit direction vector for nautical compass bearing `angle` (0 = North = -Y,
/// increasing clockwise toward East = +X).
#[inline]
fn bearing(angle: f32) -> [f32; 2] {
    let (s, c) = sin_cos(angle);
    [s, -c]
}

#[inline]
fn spoke_metrics(spoke: usize) -> (f32, f32) {
    if spoke.is_multiple_of(4) {
        (67.0, 9.0)
    } else if spoke.is_multiple_of(2) {
        (51.0, 6.0)
    } else {
        (35.0, 4.0)
    }
}

/// Distance from the rose center where a spoke's tapered edge meets the
/// `+/- pi/16` boundary between neighbouring rays, forming a non-overlapping
/// 16-point star matching `desktop/contours/paint.rs`.
#[inline]
fn spoke_valley_radius(reach: f32, base: f32) -> f32 {
    // sin(pi/16) and cos(pi/16)
    const SIN_STEP: f32 = 0.195_090_32;
    const COS_STEP: f32 = 0.980_785_3;
    base / (SIN_STEP + COS_STEP * (base / reach))
}

fn draw_compass_rose(path: &mut VectorPathBuilder<128>, cx: f32, cy: f32, side: f32) {
    let radius = side * 0.5;
    let unit = radius / 72.0;

    // 1. Three graduated brass rings (radii 56, 48, 42 in rose units).
    for (ring_r, stroke_w) in [
        (56.0, (1.1 * unit).max(0.75)),
        (48.0, (1.4 * unit).max(0.9)),
        (42.0, (0.68 * unit).max(0.6)),
    ] {
        path.clear();
        push_cw_circle(path, cx, cy, ring_r * unit);
        let _ = path.emit(DecorationLayer::Background, &bevel_stroke(BRASS, stroke_w));
    }

    // 2. 64 graduated degree ticks around radius 52: 16 major (48..56) and 48 minor (50..54).
    let tick_step = (2.0 * PI) / 64.0;
    path.clear();
    let mut t = 0usize;
    while t < 64 {
        if t.is_multiple_of(4) {
            let dir = bearing(t as f32 * tick_step);
            let inner = 48.0 * unit;
            let outer = 56.0 * unit;
            path.move_to([cx + dir[0] * inner, cy + dir[1] * inner])
                .line_to([cx + dir[0] * outer, cy + dir[1] * outer]);
        }
        t += 1;
    }
    let _ = path.emit(
        DecorationLayer::Background,
        &bevel_stroke(BRASS, (1.15 * unit).max(0.8)),
    );

    path.clear();
    t = 0;
    while t < 64 {
        if !t.is_multiple_of(4) {
            let dir = bearing(t as f32 * tick_step);
            let inner = 50.0 * unit;
            let outer = 54.0 * unit;
            path.move_to([cx + dir[0] * inner, cy + dir[1] * inner])
                .line_to([cx + dir[0] * outer, cy + dir[1] * outer]);
        }
        t += 1;
    }
    let _ = path.emit(
        DecorationLayer::Background,
        &bevel_stroke(BRASS, (0.75 * unit).max(0.6)),
    );

    // 3. 16 faceted compass points split cleanly by color:
    //    - 12 non-cardinal left facets in brass (48 cmds)
    //    - 4 cardinal left facets in ivory (16 cmds)
    //    - 16 right facets in deep navy (64 cmds)
    let center = [cx, cy];
    let spoke_step = PI / 8.0;
    let half_sector = PI / 16.0;

    // Non-cardinal left facets (brass).
    path.clear();
    let mut k = 0usize;
    while k < 16 {
        if !k.is_multiple_of(4) {
            let angle = k as f32 * spoke_step;
            let (reach, base) = spoke_metrics(k);
            let valley = spoke_valley_radius(reach, base) * unit;
            let dir = bearing(angle);
            let left_dir = bearing(angle - half_sector);
            let tip = [cx + dir[0] * reach * unit, cy + dir[1] * reach * unit];
            let left_v = [cx + left_dir[0] * valley, cy + left_dir[1] * valley];
            push_cw_triangle(path, center, left_v, tip);
        }
        k += 1;
    }
    let _ = path.emit(DecorationLayer::Background, &PathStyle::filled(BRASS));

    // Cardinal left facets (ivory).
    path.clear();
    k = 0;
    while k < 16 {
        if k.is_multiple_of(4) {
            let angle = k as f32 * spoke_step;
            let (reach, base) = spoke_metrics(k);
            let valley = spoke_valley_radius(reach, base) * unit;
            let dir = bearing(angle);
            let left_dir = bearing(angle - half_sector);
            let tip = [cx + dir[0] * reach * unit, cy + dir[1] * reach * unit];
            let left_v = [cx + left_dir[0] * valley, cy + left_dir[1] * valley];
            push_cw_triangle(path, center, left_v, tip);
        }
        k += 1;
    }
    let _ = path.emit(DecorationLayer::Background, &PathStyle::filled(IVORY));

    // All 16 right facets (navy).
    path.clear();
    k = 0;
    while k < 16 {
        let angle = k as f32 * spoke_step;
        let (reach, base) = spoke_metrics(k);
        let valley = spoke_valley_radius(reach, base) * unit;
        let dir = bearing(angle);
        let right_dir = bearing(angle + half_sector);
        let tip = [cx + dir[0] * reach * unit, cy + dir[1] * reach * unit];
        let right_v = [cx + right_dir[0] * valley, cy + right_dir[1] * valley];
        push_cw_triangle(path, center, tip, right_v);
        k += 1;
    }
    let _ = path.emit(DecorationLayer::Background, &PathStyle::filled(NAVY));

    // 4. Engraved brass outline tracing the 16-point star perimeter (bevel joins).
    path.clear();
    k = 0;
    while k < 16 {
        let angle = k as f32 * spoke_step;
        let (reach, base) = spoke_metrics(k);
        let valley = spoke_valley_radius(reach, base) * unit;
        let dir = bearing(angle);
        let left_dir = bearing(angle - half_sector);
        let right_dir = bearing(angle + half_sector);
        let left_v = [cx + left_dir[0] * valley, cy + left_dir[1] * valley];
        let tip = [cx + dir[0] * reach * unit, cy + dir[1] * reach * unit];
        let right_v = [cx + right_dir[0] * valley, cy + right_dir[1] * valley];
        path.move_to(left_v).line_to(tip).line_to(right_v);
        k += 1;
    }
    let _ = path.emit(
        DecorationLayer::Background,
        &bevel_stroke(BRASS, (0.85 * unit).max(0.65)),
    );

    // 5. Center pivot disc (navy r=6), ivory ring (r=5), and ivory pin (r=2).
    path.clear();
    push_cw_circle(path, cx, cy, 6.0 * unit);
    let _ = path.emit(DecorationLayer::Background, &PathStyle::filled(NAVY));

    path.clear();
    push_cw_circle(path, cx, cy, 5.0 * unit);
    let _ = path.emit(
        DecorationLayer::Background,
        &bevel_stroke(IVORY, (0.9 * unit).max(0.65)),
    );

    path.clear();
    push_cw_circle(path, cx, cy, 2.0 * unit);
    let _ = path.emit(DecorationLayer::Background, &PathStyle::filled(IVORY));
}

fn draw_graticule(
    path: &mut VectorPathBuilder<128>,
    width: f32,
    height: f32,
    step: f32,
    rose_left: f32,
    rose_bottom: f32,
    scale_bottom: f32,
) {
    let style = bevel_stroke(GRATICULE_INK, 1.0);
    let arm_outer = 6.0;
    let arm_inner = 1.0;

    let mut y = step * 0.5;
    let mut rows = 0usize;
    while y + arm_outer + 1.0 < height && rows < 16 {
        if y - arm_outer > scale_bottom + 4.0 {
            let mut x = step * 0.5;
            let mut cols = 0usize;
            while x + arm_outer + 1.0 < width && cols < 16 {
                let in_rose =
                    x + arm_outer >= rose_left - 4.0 && y - arm_outer <= rose_bottom + 4.0;
                if !in_rose {
                    path.clear();
                    path.move_to([x - arm_outer, y])
                        .line_to([x - arm_inner, y])
                        .move_to([x + arm_inner, y])
                        .line_to([x + arm_outer, y])
                        .move_to([x, y - arm_outer])
                        .line_to([x, y - arm_inner])
                        .move_to([x, y + arm_inner])
                        .line_to([x, y + arm_outer]);
                    let _ = path.emit(DecorationLayer::Background, &style);
                }
                x += step;
                cols += 1;
            }
        }
        y += step;
        rows += 1;
    }
}

fn draw_scale_bar(
    path: &mut VectorPathBuilder<128>,
    width: f32,
    step: f32,
    margin: f32,
    scale: f32,
) -> f32 {
    let y_top = (margin * 0.38).max(4.0);
    let major_h = (margin * 0.42).clamp(5.0, 9.0);
    let minor_h = major_h * 0.45;
    let usable = width - margin * 2.0;
    if usable < step {
        return y_top + major_h;
    }
    let units = (floor(usable / step) as usize).clamp(1, 12);
    let total_w = step * units as f32;
    let x_start = (width - total_w) * 0.5;

    // Subdivide each scale unit when needed so every vector path stays well
    // below 2048 device pixels even at 3x HiDPI on 7680x2160 displays.
    let max_chunk_logical = MAX_CHUNK_DEV_PX / scale.max(1.0);
    let sub_chunks = if step <= max_chunk_logical {
        1usize
    } else if step <= max_chunk_logical * 2.0 {
        2usize
    } else {
        5usize
    };
    let ticks_per_chunk = 10 / sub_chunks;
    let sub_step = step / 10.0;

    let rule_style = bevel_stroke(BRASS_RULE, 1.0);
    let tick_style = bevel_stroke(BRASS_TICK, 1.0);

    let mut u = 0usize;
    while u < units {
        let unit_x = x_start + u as f32 * step;
        let mut chunk = 0usize;
        while chunk < sub_chunks {
            let t0 = chunk * ticks_per_chunk;
            let t1 = t0 + ticks_per_chunk;
            let cx0 = (unit_x + t0 as f32 * sub_step).clamp(1.0, width - 1.0);
            let cx1 = (unit_x + t1 as f32 * sub_step).clamp(1.0, width - 1.0);
            if cx1 > cx0 {
                // Baseline segment.
                path.clear();
                path.move_to([cx0, y_top]).line_to([cx1, y_top]);
                let _ = path.emit(DecorationLayer::Background, &rule_style);

                // Tick comb segment: leading edge at the very start plus each subdivision tick.
                path.clear();
                if u == 0 && chunk == 0 {
                    path.move_to([cx0, y_top]).line_to([cx0, y_top + major_h]);
                }
                let mut tick = t0 + 1;
                while tick <= t1 {
                    let tx = (unit_x + tick as f32 * sub_step).clamp(1.0, width - 1.0);
                    let len = if tick.is_multiple_of(5) {
                        major_h
                    } else {
                        minor_h
                    };
                    path.move_to([tx, y_top]).line_to([tx, y_top + len]);
                    tick += 1;
                }
                if !path.is_empty() {
                    let _ = path.emit(DecorationLayer::Background, &tick_style);
                }
            }
            chunk += 1;
        }
        u += 1;
    }

    y_top + major_h
}

pub(crate) fn draw(path: &mut VectorPathBuilder<128>, width: f32, height: f32, scale: f32) {
    if width < 240.0 || height < 120.0 {
        return;
    }
    let short = width.min(height);
    let long = width.max(height);
    let side = (short / 5.0).clamp(60.0, 216.0);
    let margin = (short / 24.0).clamp(12.0, 90.0);
    let step = (short / 5.0).max(long / 12.0).max(60.0);

    let rose_left = width - margin - side;
    let rose_top = margin;
    let rose_bottom = rose_top + side;

    let scale_bottom = draw_scale_bar(path, width, step, margin, scale);
    draw_graticule(
        path,
        width,
        height,
        step,
        rose_left,
        rose_bottom,
        scale_bottom,
    );
    if rose_left >= 1.0 && rose_bottom <= height - 1.0 {
        draw_compass_rose(path, rose_left + side * 0.5, rose_top + side * 0.5, side);
    }
}
