//! Crisp HiDPI-safe vector & rect rendering for Night Freight:
//! terminus island platform & clock tower, valley viaduct trestle bridges,
//! chunked railway ballast/sleepers/twin steel rails/buffer stop, and the
//! five-vehicle illuminated freight train with batched couplings and rotating crank.
//!
//! Every stroked path uses `LineJoin::Bevel`, every chunk stays within compact
//! logical bounds (`<= 610` px) so raster tiles stay strictly `<= 2048` device px
//! at 3x HiDPI, every closed filled contour is wound clockwise so `NonZero`
//! winding produces zero holes, and explicit path-budget accounting guarantees
//! the full five-vehicle train always renders even at `7680x2160`.

use seeddesk_theme_kit::math::{clamp01, sin_cos};
use seeddesk_theme_sdk::{
    emit_rect, emit_sdf_box, rgba_u32, DecorationLayer, LineCap, LineJoin, PathStyle, Rect, Stroke,
    VectorPathBuilder, MAX_SANDBOX_VECTOR_PATHS_PER_FRAME,
};

use crate::path::{terminus, CarKind, TrackCursor, Trip, CAR_COUNT, CAR_SPACING, CONSIST, V};
use crate::valley::ValleyCache;

const LAYER: DecorationLayer = DecorationLayer::Background;

/// Fixed 128-command path builder kept on the stack inside `render()` (3.6 KiB)
/// so static world memory remains 100% zero-initialized `.bss`; curved rail
/// chunks with more than 64 sleepers flush cleanly via `path_emit`.
pub type PathBuf = VectorPathBuilder<128>;

/// Paths strictly reserved for the 5-vehicle train + batched couplings (`40` paths).
const TRAIN_PATH_RESERVE: usize = 44;
/// Maximum paths used by optional valley flank/snow overlays so rails + train
/// always fit comfortably well below `MAX_SANDBOX_VECTOR_PATHS_PER_FRAME` (256).
pub const VALLEY_DECOR_LIMIT: usize = MAX_SANDBOX_VECTOR_PATHS_PER_FRAME - TRAIN_PATH_RESERVE - 84;
/// Maximum paths allowed before the train begins drawing.
const PRE_TRAIN_LIMIT: usize = MAX_SANDBOX_VECTOR_PATHS_PER_FRAME - TRAIN_PATH_RESERVE;

/// Tracks emitted `VectorPath` count across one rendered output so background
/// overlays can never crowd out the rails or any of the five train vehicles.
pub struct PathBudget {
    pub buf: PathBuf,
    pub used: usize,
}

impl PathBudget {
    pub fn new() -> Self {
        Self {
            buf: PathBuf::new(),
            used: 0,
        }
    }
}

/// Palette colours from legacy `night-freight.json` `"route"`.
pub const NIGHT: [u8; 3] = [0x0e, 0x18, 0x2e];
pub const SKY: [u8; 3] = [0x39, 0x35, 0x68];
pub const DAWN: [u8; 3] = [0xfd, 0x93, 0x6d];
pub const HILL: [u8; 3] = [0x22, 0x50, 0x64];
pub const RED: [u8; 3] = [0xef, 0x70, 0x4c];
pub const MINT: [u8; 3] = [0x75, 0xd2, 0xbc];
pub const LAMP: [u8; 3] = [0xff, 0xe4, 0xa1];
pub const STEEL: [u8; 3] = [0xa3, 0xb4, 0xce];

/// Railway geometry matching legacy `route/paint.rs`.
const GAUGE: f32 = 5.7;
const PITCH: f32 = 12.0;
const OVERRUN: f32 = 46.0;
/// Maximum logical bounding extent for any single track vector chunk
/// (`(610 + 23 + 4) * 3 = 1911 <= 2048` device px at 3x HiDPI).
const MAX_CHUNK_SPAN: f32 = 610.0;
/// Maximum chords per track chunk (`<= 26` points -> twin rails `<= 54 <= 128` cmds).
const MAX_CHUNK_CHORDS: usize = 26;
/// Cubic Bezier circle approximation handle (`4/3 * (sqrt(2) - 1)`).
const CIRCLE_KAPPA: f32 = 0.552_284_8;

#[inline]
pub fn blend_rgb(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let t = clamp01(t);
    [
        (a[0] as f32 + (b[0] as f32 - a[0] as f32) * t + 0.5) as u8,
        (a[1] as f32 + (b[1] as f32 - a[1] as f32) * t + 0.5) as u8,
        (a[2] as f32 + (b[2] as f32 - a[2] as f32) * t + 0.5) as u8,
    ]
}

#[inline]
pub fn rgba_u32_rgb(rgb: [u8; 3], a: u8) -> u32 {
    rgba_u32(rgb[0], rgb[1], rgb[2], a)
}

#[inline]
pub fn rgba_f32(rgb: [u8; 3], alpha: f32) -> [f32; 4] {
    [
        rgb[0] as f32 * (1.0 / 255.0),
        rgb[1] as f32 * (1.0 / 255.0),
        rgb[2] as f32 * (1.0 / 255.0),
        clamp01(alpha),
    ]
}

#[inline]
fn bevel_stroke(rgb: [u8; 3], alpha: u8, width: f32, cap: LineCap) -> PathStyle {
    PathStyle::stroked(Stroke {
        rgba: rgba_u32_rgb(rgb, alpha),
        width,
        cap,
        join: LineJoin::Bevel,
        miter_limit: 1.0,
    })
}

/// Out-of-line path command wrappers prevent LLVM from duplicating
/// `VectorPathBuilder::push()` wire-encoding across dozens of call sites,
/// keeping `.wasm` binary size compact.
#[inline(never)]
pub fn path_move(path: &mut PathBuf, p: [f32; 2]) {
    path.move_to(p);
}

#[inline(never)]
pub fn path_line(path: &mut PathBuf, p: [f32; 2]) {
    path.line_to(p);
}

#[inline(never)]
pub fn path_close(path: &mut PathBuf) {
    path.close();
}

#[inline(never)]
pub fn path_emit(ctx: &mut PathBudget, style: PathStyle) {
    if !ctx.buf.is_empty() {
        if ctx.buf.emit(LAYER, &style).is_ok() {
            ctx.used += 1;
        }
        ctx.buf.clear();
    }
}

/// Emits `ctx.buf` without clearing it (for stroking the same geometry twice).
#[inline(never)]
fn path_emit_keep(ctx: &mut PathBudget, style: PathStyle) {
    if !ctx.buf.is_empty() && ctx.buf.emit(LAYER, &style).is_ok() {
        ctx.used += 1;
    }
}

#[inline(never)]
fn path_seg(path: &mut PathBuf, a: V, b: V) {
    path.move_to([a.0, a.1]).line_to([b.0, b.1]);
}

#[inline(never)]
fn emit_disc_sdf(center: V, radius: f32, rgb: [u8; 3]) {
    let _ = emit_sdf_box(
        LAYER,
        Rect::new(
            center.0 - radius,
            center.1 - radius,
            radius * 2.0,
            radius * 2.0,
        ),
        radius,
        rgba_f32(rgb, 1.0),
    );
}

/// Pushes a closed polygon into `path` normalized to clockwise screen winding
/// (`+y` down) so batched `NonZero` subpaths never punch holes.
#[inline(never)]
pub fn push_cw_polygon(path: &mut PathBuf, pts: &[[f32; 2]]) {
    if pts.len() < 3 || path.remaining() < pts.len() + 1 {
        return;
    }
    let mut area2 = 0.0f32;
    let mut prev = pts[pts.len() - 1];
    for &cur in pts {
        area2 += prev[0] * cur[1] - cur[0] * prev[1];
        prev = cur;
    }
    if area2.abs() < 1e-4 {
        return;
    }
    if area2 > 0.0 {
        path_move(path, pts[0]);
        for &p in &pts[1..] {
            path_line(path, p);
        }
    } else {
        let last = pts.len() - 1;
        path_move(path, pts[last]);
        for i in (0..last).rev() {
            path_line(path, pts[i]);
        }
    }
    path_close(path);
}

/// Emits a single closed polygon guaranteed to have clockwise screen winding.
#[inline(never)]
pub fn emit_cw_polygon(ctx: &mut PathBudget, pts: &[[f32; 2]], style: PathStyle) {
    ctx.buf.clear();
    push_cw_polygon(&mut ctx.buf, pts);
    path_emit(ctx, style);
}

/// Pushes a centered oriented rectangle into `path` with strictly clockwise
/// screen winding (`det(axis, normal) = +1 > 0`).
#[inline(never)]
fn push_oriented_rect(path: &mut PathBuf, center: V, axis: V, w: f32, h: f32) {
    if path.remaining() < 5 || w <= 0.0 || h <= 0.0 {
        return;
    }
    let n = axis.normal();
    let hx = axis.scale(w * 0.5);
    let hy = n.scale(h * 0.5);
    let p0 = center.sub(hx).sub(hy);
    let p1 = center.add(hx).sub(hy);
    let p2 = center.add(hx).add(hy);
    let p3 = center.sub(hx).add(hy);
    path_move(path, [p0.0, p0.1]);
    path_line(path, [p1.0, p1.1]);
    path_line(path, [p2.0, p2.1]);
    path_line(path, [p3.0, p3.1]);
    path_close(path);
}

/// Zero-trig clockwise circle (`6` commands) using exact 4-quadrant cubic Bezier.
#[inline(never)]
fn push_cw_circle(path: &mut PathBuf, c: V, r: f32) {
    if path.remaining() < 6 || r <= 0.05 {
        return;
    }
    let k = r * CIRCLE_KAPPA;
    path.move_to([c.0 + r, c.1])
        .cubic_to([c.0 + r, c.1 + k], [c.0 + k, c.1 + r], [c.0, c.1 + r])
        .cubic_to([c.0 - k, c.1 + r], [c.0 - r, c.1 + k], [c.0 - r, c.1])
        .cubic_to([c.0 - r, c.1 - k], [c.0 - k, c.1 - r], [c.0, c.1 - r])
        .cubic_to([c.0 + k, c.1 - r], [c.0 + r, c.1 - k], [c.0 + r, c.1])
        .close();
}

/// Paints the complete Night Freight scene for one display: valley backdrop,
/// terminus station, trestle bridges, railway track, and illuminated train.
pub fn draw_scene(valley: &ValleyCache, trip: &Trip) {
    let mut ctx = PathBudget::new();
    crate::valley::draw_valley(valley, &mut ctx);
    draw_platform(terminus(valley.width, valley.height), &mut ctx);
    draw_bridges(valley, trip);
    draw_rails(trip, &mut ctx);
    draw_train(trip, &mut ctx);
}

/// Axis-aligned island station platform, waiting shed, canopy, hanging lanterns,
/// platform lamp posts, and illuminated clock tower from legacy `paint::platform`.
fn draw_platform(point: V, ctx: &mut PathBudget) {
    let block = |x: f32, y: f32, w: f32, h: f32, rgb: [u8; 3]| {
        let _ = emit_rect(
            LAYER,
            Rect::new(point.0 + x - w * 0.5, point.1 + y - h * 0.5, w, h),
            rgba_f32(rgb, 1.0),
        );
    };

    // Platform deck & safety edge.
    block(-8.0, -26.0, 203.0, 20.0, NIGHT);
    block(-8.0, -26.0, 198.0, 13.0, blend_rgb(STEEL, NIGHT, 0.53));
    block(-8.0, -19.0, 198.0, 2.0, LAMP);

    // Clock tower body, tiered spire, finial & pennant.
    block(44.0, -69.0, 49.0, 74.0, NIGHT);
    block(44.0, -70.0, 41.0, 67.0, blend_rgb(RED, NIGHT, 0.34));
    block(44.0, -99.0, 54.0, 7.0, NIGHT);
    block(44.0, -105.0, 44.0, 6.0, HILL);
    block(44.0, -110.0, 32.0, 5.0, MINT);
    block(44.0, -116.0, 19.0, 7.0, HILL);
    block(44.0, -125.0, 2.0, 14.0, NIGHT);
    block(49.0, -129.0, 9.0, 4.0, RED);

    // Waiting shed & seven lit golden windows.
    block(-28.0, -42.0, 116.0, 26.0, SKY);
    for i in 0..7 {
        let wx = -76.0 + i as f32 * 15.0;
        block(wx, -41.0, 10.0, 14.0, LAMP);
        block(wx, -41.0, 11.0, 1.0, NIGHT);
    }

    // Canopy columns & pitched fascia roof.
    for x in [-93.0f32, -57.0, -21.0, 15.0, 51.0, 87.0] {
        block(x, -42.0, 3.0, 41.0, NIGHT);
    }
    block(-3.0, -59.0, 194.0, 9.0, NIGHT);
    block(-3.0, -64.0, 180.0, 6.0, RED);
    block(-3.0, -68.0, 160.0, 2.0, LAMP);
    block(-3.0, -55.0, 192.0, 2.0, LAMP);

    // Diagonal canopy struts & hanging lanterns.
    ctx.buf.clear();
    for x in [-93.0f32, -57.0, -21.0, 15.0, 51.0, 87.0] {
        path_seg(
            &mut ctx.buf,
            V(point.0 + x, point.1 - 45.0),
            V(point.0 + x + 8.0, point.1 - 54.0),
        );
    }
    path_emit(ctx, bevel_stroke(NIGHT, 255, 2.0, LineCap::Butt));
    for x in [-93.0f32, -57.0, -21.0, 15.0, 51.0, 87.0] {
        emit_disc_sdf(V(point.0 + x + 10.0, point.1 - 50.0), 2.4, LAMP);
    }

    // Illuminated clock face & hands.
    let clock = V(point.0 + 44.0, point.1 - 82.0);
    emit_disc_sdf(clock, 14.0, NIGHT);
    emit_disc_sdf(clock, 11.0, LAMP);
    ctx.buf.clear();
    path_seg(&mut ctx.buf, clock, V(clock.0 + 6.0, clock.1 - 4.0));
    path_seg(&mut ctx.buf, clock, V(clock.0 - 3.0, clock.1 - 8.0));
    path_emit(ctx, bevel_stroke(NIGHT, 255, 1.8, LineCap::Round));

    // Platform end lamp posts & glowing globes.
    for x in [-108.0f32, 99.0] {
        block(x, -28.5, 2.0, 27.0, STEEL);
        emit_disc_sdf(V(point.0 + x, point.1 - 44.0), 4.0, LAMP);
    }
}

/// Subtle nocturnal steel-and-timber viaduct trestle piers beneath elevated
/// valley crossings and detoured track spans (avoiding all open windows).
/// Uses crisp `emit_rect` girders & cross-ties (zero vector paths).
fn draw_bridges(valley: &ValleyCache, trip: &Trip) {
    let len = trip.track.length();
    if len < 160.0 {
        return;
    }
    let w = valley.width;
    let h = valley.height;
    let inv_w = 1.0 / w.max(1.0);
    let walls = trip.walls();
    let pier_rgb = blend_rgb(NIGHT, HILL, 0.25);
    let cap_rgb = blend_rgb(STEEL, NIGHT, 0.58);

    let step = (88.0f32).max(len / 24.0);
    let mut s = 48.0f32;
    let max_s = (len - 125.0).max(48.0);
    let mut cursor = TrackCursor::new(&trip.track);

    while s < max_s {
        let (pos, _) = cursor.sample(s);
        let hill_y = valley.rim_y_at_u(pos.0 * inv_w);
        let clearance = hill_y - pos.1;
        if clearance > 36.0 {
            let pier_h = clearance.min(48.0);
            let top_y = pos.1 + 10.0;
            let bot_y = (top_y + pier_h).min(h - 4.0);
            let mut blocked = false;
            for &r in walls {
                if pos.0 + 10.0 > r.x0 && pos.0 - 10.0 < r.x1 && bot_y > r.y0 && top_y < r.y1 {
                    blocked = true;
                    break;
                }
            }
            if !blocked && bot_y > top_y + 10.0 {
                let span_h = bot_y - top_y;
                let _ = emit_rect(
                    LAYER,
                    Rect::new(pos.0 - 7.0, top_y, 2.5, span_h),
                    rgba_f32(pier_rgb, 0.92),
                );
                let _ = emit_rect(
                    LAYER,
                    Rect::new(pos.0 + 4.5, top_y, 2.5, span_h),
                    rgba_f32(pier_rgb, 0.92),
                );
                let _ = emit_rect(
                    LAYER,
                    Rect::new(pos.0 - 9.5, top_y - 1.0, 19.0, 3.0),
                    rgba_f32(cap_rgb, 0.90),
                );
                // Mid and footing horizontal steel cross-ties (zero vector paths).
                let _ = emit_rect(
                    LAYER,
                    Rect::new(pos.0 - 6.5, top_y + span_h * 0.45, 13.0, 2.2),
                    rgba_f32(pier_rgb, 0.90),
                );
                let _ = emit_rect(
                    LAYER,
                    Rect::new(pos.0 - 8.5, bot_y - 2.5, 17.0, 2.5),
                    rgba_f32(pier_rgb, 0.88),
                );
            }
        }
        s += step;
    }
}

/// Draws ballast, wooden sleepers, twin dark rail casings, twin steel rails,
/// SDF sleeper lantern pins, and the terminus buffer stop in compact HiDPI-safe
/// chunks (`<= 560` logical px) while strictly preserving `TRAIN_PATH_RESERVE`.
fn draw_rails(trip: &Trip, ctx: &mut PathBudget) {
    let track = &trip.track;
    let knot_count = track.knot_count();
    if knot_count < 2 {
        return;
    }
    let len = track.length();
    let stop = track.at(len);
    let end = stop.add(V::EAST.scale(OVERRUN));

    let ballast_rgb = blend_rgb(HILL, NIGHT, 0.68);
    let sleeper_rgb = blend_rgb(RED, SKY, 0.59);
    let ballast_style = bevel_stroke(ballast_rgb, 255, 23.0, LineCap::Butt);
    let sleeper_style = bevel_stroke(sleeper_rgb, 255, 3.4, LineCap::Butt);
    let rail_ink_style = bevel_stroke(NIGHT, 255, 2.5, LineCap::Butt);
    let rail_steel_style = bevel_stroke(STEEL, 255, 1.44, LineCap::Butt);
    let stud_color = rgba_f32(LAMP, 0.85);

    let full_len = len + OVERRUN;
    // Exact legacy 12 px pitch up to ~2000 px tracks; scales cleanly on wide detours.
    let pitch = PITCH.max(full_len / 170.0);
    let sleeper_span = (full_len - 11.0).max(1.0);
    let sleeper_count = (((sleeper_span / pitch) + 0.5) as usize).max(1);
    let spare = sleeper_span - sleeper_count as f32 * pitch;

    let mut chunk_pts = [V::ZERO; MAX_CHUNK_CHORDS + 2];
    let mut chunk_nrm = [V::ZERO; MAX_CHUNK_CHORDS + 2];
    let mut rail_cursor = TrackCursor::new(track);
    let mut sleeper_cursor = TrackCursor::new(track);

    let mut cur_s = 0.0f32;
    let mut cur_knot = 0usize;
    let mut next_sleeper = 0usize;

    while cur_s < full_len - 0.01 {
        let mut n = 0usize;
        let (p0, d0) = rail_cursor.sample(cur_s);
        chunk_pts[0] = p0;
        chunk_nrm[0] = d0.normal();
        n += 1;
        let mut min_x = p0.0;
        let mut max_x = p0.0;
        let mut min_y = p0.1;
        let mut max_y = p0.1;

        while n <= MAX_CHUNK_CHORDS && cur_s < full_len - 0.01 {
            while cur_knot < knot_count && track.knot(cur_knot).0 <= cur_s + 0.01 {
                cur_knot += 1;
            }
            let target_s = if cur_knot < knot_count {
                track.knot(cur_knot).0
            } else {
                full_len
            };
            let step_s = (cur_s + MAX_CHUNK_SPAN * 0.94).min(target_s);
            let (pt, dir) = rail_cursor.sample(step_s);
            let cand_min_x = min_x.min(pt.0);
            let cand_max_x = max_x.max(pt.0);
            let cand_min_y = min_y.min(pt.1);
            let cand_max_y = max_y.max(pt.1);
            if n >= 2
                && (cand_max_x - cand_min_x > MAX_CHUNK_SPAN
                    || cand_max_y - cand_min_y > MAX_CHUNK_SPAN)
            {
                break;
            }
            chunk_pts[n] = pt;
            chunk_nrm[n] = dir.normal();
            min_x = cand_min_x;
            max_x = cand_max_x;
            min_y = cand_min_y;
            max_y = cand_max_y;
            cur_s = step_s;
            n += 1;
        }

        if n < 2 {
            break;
        }
        let s_end = cur_s;

        // Reserve 5 paths per chunk (ballast + up to 2 sleeper batches + twin rails)
        // strictly inside PRE_TRAIN_LIMIT so all five train vehicles always render.
        if ctx.used + 5 > PRE_TRAIN_LIMIT {
            break;
        }

        // 1. Ballast bed stroke along this chunk.
        ctx.buf.clear();
        path_move(&mut ctx.buf, [chunk_pts[0].0, chunk_pts[0].1]);
        for i in 1..n {
            path_line(&mut ctx.buf, [chunk_pts[i].0, chunk_pts[i].1]);
        }
        path_emit(ctx, ballast_style);

        // 2. Wooden sleepers (flushed cleanly whenever PathBuf<128> fills) + zero-path lantern studs.
        ctx.buf.clear();
        while next_sleeper <= sleeper_count {
            let late = ((next_sleeper as f32 - sleeper_count as f32 + 10.0).max(0.0)) * 0.1;
            let ss = next_sleeper as f32 * pitch + spare * late;
            if ss > s_end + 0.01 && cur_s < full_len - 0.01 {
                break;
            }
            let (at, along) = sleeper_cursor.sample(ss.min(full_len));
            let nrm = along.normal();
            let perp = nrm.scale(10.0);
            if ctx.buf.remaining() < 2 {
                if ctx.used + 4 <= PRE_TRAIN_LIMIT {
                    path_emit(ctx, sleeper_style);
                } else {
                    ctx.buf.clear();
                }
            }
            path_seg(&mut ctx.buf, at.sub(perp), at.add(perp));
            if next_sleeper % 4 == 0 {
                for side in [-8.0f32, 8.0] {
                    let p = at.add(nrm.scale(side));
                    let _ = emit_rect(LAYER, Rect::new(p.0 - 0.8, p.1 - 0.8, 1.6, 1.6), stud_color);
                }
            }
            next_sleeper += 1;
        }
        path_emit(ctx, sleeper_style);

        // 3. Twin rails (`+GAUGE` and `-GAUGE` offset subpaths in one path, stroked twice).
        ctx.buf.clear();
        for side in [-GAUGE, GAUGE] {
            for i in 0..n {
                let p = chunk_pts[i].add(chunk_nrm[i].scale(side));
                if i == 0 {
                    path_move(&mut ctx.buf, [p.0, p.1]);
                } else {
                    path_line(&mut ctx.buf, [p.0, p.1]);
                }
            }
        }
        path_emit_keep(ctx, rail_ink_style);
        path_emit(ctx, rail_steel_style);
    }

    // 4. Buffer stop at `end`.
    let _ = emit_rect(
        LAYER,
        Rect::new(end.0 - 4.5, end.1 - 12.0, 6.0, 24.0),
        rgba_f32(NIGHT, 1.0),
    );
    let _ = emit_rect(
        LAYER,
        Rect::new(end.0 - 3.0, end.1 - 10.5, 3.0, 21.0),
        rgba_f32(RED, 1.0),
    );
    for dy in [-GAUGE, GAUGE] {
        let _ = emit_rect(
            LAYER,
            Rect::new(end.0 - 3.0, end.1 + dy - 1.5, 3.0, 3.0),
            rgba_f32(LAMP, 1.0),
        );
    }
}

/// Paints batched couplings and all five rolling-stock vehicles (locomotive +
/// van, tank, timber, coach) oriented along the track tangent at their arc positions.
fn draw_train(trip: &Trip, ctx: &mut PathBudget) {
    if trip.track.knot_count() < 2 {
        return;
    }
    draw_all_couplings(trip, ctx);
    for index in (0..=CAR_COUNT).rev() {
        draw_vehicle(trip, index, ctx);
    }
}

/// Draws all 4 inter-car couplings in 4 compact vector paths (the whole 5-car
/// consist fits within `<= 300` logical px -> `<= 900` device px at 3x HiDPI).
fn draw_all_couplings(trip: &Trip, ctx: &mut PathBudget) {
    let mut mids = [V::ZERO; CAR_COUNT];
    let mut bufs = [(V::ZERO, V::EAST, V::ZERO, V::EAST); CAR_COUNT];

    ctx.buf.clear();
    for joint in 0..CAR_COUNT {
        let s_front = (trip.head - joint as f32 * CAR_SPACING).max(0.0);
        let s_back = (trip.head - (joint + 1) as f32 * CAR_SPACING).max(0.0);
        let s_mid = (s_front + s_back) * 0.5;
        let c_front = trip.track.at(s_front);
        let a_front = trip.track.tangent(s_front);
        let c_back = trip.track.at(s_back);
        let a_back = trip.track.tangent(s_back);
        let mid = trip.track.at(s_mid).add(trip.track.tangent(s_mid).normal());
        let p_front = c_front.add(a_front.scale(-21.0)).add(a_front.normal());
        let p_back = c_back.add(a_back.scale(21.0)).add(a_back.normal());
        mids[joint] = mid;
        bufs[joint] = (
            c_front.add(a_front.scale(-24.0)).add(a_front.normal()),
            a_front,
            c_back.add(a_back.scale(24.0)).add(a_back.normal()),
            a_back,
        );
        path_move(&mut ctx.buf, [p_front.0, p_front.1]);
        path_line(&mut ctx.buf, [mid.0, mid.1]);
        path_line(&mut ctx.buf, [p_back.0, p_back.1]);
    }
    path_emit_keep(ctx, bevel_stroke(NIGHT, 255, 4.8, LineCap::Butt));
    path_emit(ctx, bevel_stroke(RED, 255, 2.4, LineCap::Butt));

    ctx.buf.clear();
    for &(bf, af, bb, ab) in &bufs {
        push_oriented_rect(&mut ctx.buf, bf, af, 3.6, 8.4);
        push_oriented_rect(&mut ctx.buf, bb, ab, 3.6, 8.4);
    }
    path_emit(ctx, PathStyle::filled(rgba_u32_rgb(NIGHT, 255)));

    ctx.buf.clear();
    for &(bf, af, bb, ab) in &bufs {
        push_oriented_rect(&mut ctx.buf, bf, af, 1.6, 6.6);
        push_oriented_rect(&mut ctx.buf, bb, ab, 1.6, 6.6);
    }
    path_emit(ctx, PathStyle::filled(rgba_u32_rgb(STEEL, 255)));

    for &mid in &mids {
        emit_disc_sdf(mid, 3.4, NIGHT);
        emit_disc_sdf(mid, 2.3, LAMP);
    }
}

fn draw_vehicle(trip: &Trip, index: usize, ctx: &mut PathBudget) {
    let s = (trip.head - index as f32 * CAR_SPACING).max(0.0);
    let centre = trip.track.at(s);
    let axis = trip.track.tangent(s);
    let normal = axis.normal();
    let pt = |x: f32, y: f32| centre.add(axis.scale(x)).add(normal.scale(y));

    let roof_rgb = blend_rgb(MINT, HILL, 0.62);
    let warm_rgb = blend_rgb(RED, LAMP, 0.57);
    let cargo = index.checked_sub(1).map(|i| CONSIST[i]);

    match cargo {
        None => {
            // Soft golden locomotive headlight beam cone ahead along the track.
            let nose = pt(23.0, -6.0);
            let far_top = pt(74.0, -21.0);
            let far_bot = pt(74.0, 9.0);
            emit_cw_polygon(
                ctx,
                &[
                    [nose.0, nose.1],
                    [far_top.0, far_top.1],
                    [far_bot.0, far_bot.1],
                ],
                PathStyle::filled(rgba_u32_rgb(LAMP, 44)),
            );

            // Chassis + boiler casing + chimney + cab roof overhang (1 dark path).
            ctx.buf.clear();
            push_oriented_rect(&mut ctx.buf, pt(0.0, 1.0), axis, 44.0, 15.0);
            push_oriented_rect(&mut ctx.buf, pt(5.0, -4.0), axis, 31.0, 14.0);
            push_oriented_rect(&mut ctx.buf, pt(13.0, -13.0), axis, 5.0, 7.0);
            push_oriented_rect(&mut ctx.buf, pt(13.0, -17.0), axis, 8.0, 3.0);
            push_oriented_rect(&mut ctx.buf, pt(-13.0, -17.0), axis, 21.0, 3.0);
            path_emit(ctx, PathStyle::filled(rgba_u32_rgb(NIGHT, 255)));

            // Boiler barrel.
            ctx.buf.clear();
            push_oriented_rect(&mut ctx.buf, pt(5.0, -5.0), axis, 27.0, 10.0);
            path_emit(ctx, PathStyle::filled(rgba_u32_rgb(roof_rgb, 255)));

            // Mint boiler highlight & cab roof trim.
            ctx.buf.clear();
            push_oriented_rect(&mut ctx.buf, pt(5.0, -7.0), axis, 26.0, 2.0);
            push_oriented_rect(&mut ctx.buf, pt(-13.0, -18.0), axis, 20.0, 1.2);
            path_emit(ctx, PathStyle::filled(rgba_u32_rgb(MINT, 255)));

            // Terracotta chassis stripe, smokebox, chimney collar, and cab.
            ctx.buf.clear();
            push_oriented_rect(&mut ctx.buf, pt(0.0, 4.0), axis, 42.0, 4.0);
            push_oriented_rect(&mut ctx.buf, pt(21.0, -3.0), axis, 3.0, 9.0);
            push_oriented_rect(&mut ctx.buf, pt(13.0, -15.0), axis, 6.0, 2.0);
            push_oriented_rect(&mut ctx.buf, pt(-13.0, -7.0), axis, 17.0, 19.0);
            path_emit(ctx, PathStyle::filled(rgba_u32_rgb(RED, 255)));

            // Warm brass boiler band, steam dome, and headlight halo.
            ctx.buf.clear();
            push_oriented_rect(&mut ctx.buf, pt(17.0, -4.0), axis, 3.0, 14.0);
            push_oriented_rect(&mut ctx.buf, pt(2.0, -11.0), axis, 6.0, 5.0);
            path_emit(ctx, PathStyle::filled(rgba_u32_rgb(warm_rgb, 255)));
            emit_disc_sdf(pt(22.0, -6.0), 5.0, warm_rgb);

            // Cab window frame, lit golden interior + running pinstripe, mullion.
            ctx.buf.clear();
            push_oriented_rect(&mut ctx.buf, pt(-13.0, -9.0), axis, 13.0, 10.0);
            path_emit(ctx, PathStyle::filled(rgba_u32_rgb(NIGHT, 255)));

            ctx.buf.clear();
            push_oriented_rect(&mut ctx.buf, pt(-13.0, -9.0), axis, 10.0, 7.0);
            push_oriented_rect(&mut ctx.buf, pt(1.0, 2.0), axis, 41.0, 1.7);
            path_emit(ctx, PathStyle::filled(rgba_u32_rgb(LAMP, 255)));
            emit_disc_sdf(pt(23.0, -6.0), 3.4, LAMP);

            ctx.buf.clear();
            push_oriented_rect(&mut ctx.buf, pt(-13.0, -9.0), axis, 1.5, 8.0);
            path_emit(ctx, PathStyle::filled(rgba_u32_rgb(NIGHT, 255)));
        }
        Some(CarKind::Van) => {
            ctx.buf.clear();
            push_oriented_rect(&mut ctx.buf, pt(0.0, 1.0), axis, 44.0, 15.0);
            path_emit(ctx, PathStyle::filled(rgba_u32_rgb(NIGHT, 255)));

            ctx.buf.clear();
            push_oriented_rect(&mut ctx.buf, pt(0.0, 4.0), axis, 42.0, 4.0);
            push_oriented_rect(&mut ctx.buf, pt(0.0, -4.0), axis, 41.0, 18.0);
            path_emit(ctx, PathStyle::filled(rgba_u32_rgb(RED, 255)));

            ctx.buf.clear();
            push_oriented_rect(&mut ctx.buf, pt(0.0, -13.0), axis, 43.0, 4.0);
            push_oriented_rect(&mut ctx.buf, pt(0.0, -3.0), axis, 13.0, 16.0);
            path_emit(ctx, PathStyle::filled(rgba_u32_rgb(NIGHT, 255)));

            let rib_rgb = blend_rgb(NIGHT, RED, 0.58);
            ctx.buf.clear();
            for x in [-18.0f32, -13.0, -8.0, 8.0, 13.0, 18.0] {
                push_oriented_rect(&mut ctx.buf, pt(x, -4.0), axis, 1.3, 16.0);
            }
            path_emit(ctx, PathStyle::filled(rgba_u32_rgb(rib_rgb, 255)));

            ctx.buf.clear();
            push_oriented_rect(&mut ctx.buf, pt(0.0, -3.0), axis, 10.0, 14.0);
            path_emit(ctx, PathStyle::filled(rgba_u32_rgb(RED, 255)));

            ctx.buf.clear();
            push_oriented_rect(&mut ctx.buf, pt(0.0, -14.0), axis, 42.0, 2.0);
            path_emit(ctx, PathStyle::filled(rgba_u32_rgb(warm_rgb, 255)));

            ctx.buf.clear();
            path_seg(&mut ctx.buf, pt(-5.0, -9.0), pt(5.0, 3.0));
            path_seg(&mut ctx.buf, pt(5.0, -9.0), pt(-5.0, 3.0));
            path_emit(ctx, bevel_stroke(warm_rgb, 255, 1.1, LineCap::Butt));
        }
        Some(CarKind::Tank) => {
            ctx.buf.clear();
            push_oriented_rect(&mut ctx.buf, pt(0.0, 1.0), axis, 44.0, 15.0);
            push_oriented_rect(&mut ctx.buf, pt(0.0, -12.0), axis, 8.0, 6.0);
            path_emit(ctx, PathStyle::filled(rgba_u32_rgb(NIGHT, 255)));

            ctx.buf.clear();
            push_oriented_rect(&mut ctx.buf, pt(0.0, 4.0), axis, 42.0, 4.0);
            path_emit(ctx, PathStyle::filled(rgba_u32_rgb(RED, 255)));

            ctx.buf.clear();
            push_oriented_rect(&mut ctx.buf, pt(0.0, -4.0), axis, 27.0, 17.0);
            push_cw_circle(&mut ctx.buf, pt(-12.0, -4.0), 8.5);
            push_cw_circle(&mut ctx.buf, pt(12.0, -4.0), 8.5);
            path_emit(ctx, PathStyle::filled(rgba_u32_rgb(MINT, 255)));

            ctx.buf.clear();
            path_seg(&mut ctx.buf, pt(-15.0, -8.0), pt(15.0, -8.0));
            path_emit(ctx, bevel_stroke(LAMP, 255, 2.0, LineCap::Butt));

            ctx.buf.clear();
            for x in [-10.0f32, 10.0] {
                path_seg(&mut ctx.buf, pt(x, -12.0), pt(x, 4.0));
            }
            path_emit(ctx, bevel_stroke(HILL, 255, 2.4, LineCap::Butt));
        }
        Some(CarKind::Timber) => {
            ctx.buf.clear();
            push_oriented_rect(&mut ctx.buf, pt(0.0, 1.0), axis, 44.0, 15.0);
            path_emit(ctx, PathStyle::filled(rgba_u32_rgb(NIGHT, 255)));

            ctx.buf.clear();
            push_oriented_rect(&mut ctx.buf, pt(0.0, 4.0), axis, 42.0, 4.0);
            path_emit(ctx, PathStyle::filled(rgba_u32_rgb(RED, 255)));

            let shadow_rgb = blend_rgb(RED, NIGHT, 0.50);
            for i in 0..3 {
                let y = -9.0 + i as f32 * 5.0;
                let log_rgb = blend_rgb(RED, LAMP, 0.32 + i as f32 * 0.15);
                ctx.buf.clear();
                push_oriented_rect(&mut ctx.buf, pt(0.0, y), axis, 40.0, 4.5);
                path_emit(ctx, PathStyle::filled(rgba_u32_rgb(log_rgb, 255)));
            }
            ctx.buf.clear();
            for i in 0..3 {
                let y = -9.0 + i as f32 * 5.0;
                push_oriented_rect(&mut ctx.buf, pt(0.0, y + 1.6), axis, 40.0, 1.0);
            }
            path_emit(ctx, PathStyle::filled(rgba_u32_rgb(shadow_rgb, 255)));

            ctx.buf.clear();
            for x in [-14.0f32, -8.0, 8.0, 14.0] {
                push_oriented_rect(&mut ctx.buf, pt(x, -4.0), axis, 1.9, 17.0);
            }
            path_emit(ctx, PathStyle::filled(rgba_u32_rgb(NIGHT, 255)));
        }
        Some(CarKind::Coach) => {
            ctx.buf.clear();
            push_oriented_rect(&mut ctx.buf, pt(0.0, 1.0), axis, 44.0, 15.0);
            path_emit(ctx, PathStyle::filled(rgba_u32_rgb(NIGHT, 255)));

            ctx.buf.clear();
            push_oriented_rect(&mut ctx.buf, pt(0.0, 4.0), axis, 42.0, 4.0);
            path_emit(ctx, PathStyle::filled(rgba_u32_rgb(RED, 255)));

            ctx.buf.clear();
            push_oriented_rect(&mut ctx.buf, pt(0.0, -4.0), axis, 41.0, 20.0);
            path_emit(ctx, PathStyle::filled(rgba_u32_rgb(HILL, 255)));

            ctx.buf.clear();
            push_oriented_rect(&mut ctx.buf, pt(0.0, -14.0), axis, 43.0, 3.0);
            path_emit(ctx, PathStyle::filled(rgba_u32_rgb(STEEL, 255)));

            ctx.buf.clear();
            push_oriented_rect(&mut ctx.buf, pt(0.0, 1.0), axis, 41.0, 2.0);
            path_emit(ctx, PathStyle::filled(rgba_u32_rgb(MINT, 255)));

            ctx.buf.clear();
            for x in [-15.0f32, -9.0, -3.0, 3.0, 9.0, 15.0] {
                push_oriented_rect(&mut ctx.buf, pt(x, -6.0), axis, 4.0, 7.0);
            }
            path_emit(ctx, PathStyle::filled(rgba_u32_rgb(LAMP, 255)));

            ctx.buf.clear();
            push_oriented_rect(&mut ctx.buf, pt(-18.0, -5.0), axis, 1.5, 17.0);
            path_emit(ctx, PathStyle::filled(rgba_u32_rgb(NIGHT, 255)));
        }
    }

    // Wheels rendered as crisp rotation-invariant SDF circles (zero trig/path cost).
    let is_loco = index == 0;
    let wheels: &[f32] = if is_loco {
        &[-13.0, -1.0, 11.0]
    } else {
        &[-15.0, -8.0, 8.0, 15.0]
    };
    let radius = if is_loco { 5.6 } else { 3.8 };
    let rim_rgb = if is_loco { RED } else { STEEL };
    for &x in wheels {
        let p = pt(x, 7.0);
        emit_disc_sdf(p, radius, NIGHT);
        emit_disc_sdf(p, radius - 1.6, rim_rgb);
        emit_disc_sdf(p, 1.1, NIGHT);
    }

    // Animated locomotive side connecting rod turning with wheel rotation.
    if is_loco {
        let (sine, cosine) = sin_cos(s / 5.6);
        let a = pt(-13.0 + cosine * 2.4, 7.0 + sine * 2.4);
        let b = pt(11.0 + cosine * 2.4, 7.0 + sine * 2.4);
        ctx.buf.clear();
        path_seg(&mut ctx.buf, a, b);
        path_emit(ctx, bevel_stroke(LAMP, 255, 1.8, LineCap::Round));
    }
}
