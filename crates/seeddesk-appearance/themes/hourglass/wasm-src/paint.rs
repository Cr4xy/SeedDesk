//! Layered vector and SDF renderer for Hourglass on `DecorationLayer::Background`.
//!
//! Draws the obsidian-indigo glass cabinet, skylight pool, folded agate lower
//! corners, engraved brass side scales, cut-glass and brass top hopper with its
//! live draining stratified sand reservoir, and the sand itself: every grain,
//! settled or falling, is one crisp block on whole logical pixels with its own
//! cut of light, so the pile reads as the pixels it is made of. Stepped
//! mineral strata (gold, coral, pearl) lie under the grains.
//!
//! Every `VectorPath` is bounded to compact logical tiles (`<= 512 x 360` px)
//! and uses `LineJoin::Bevel` so raster tiles stay strictly `<= 2048` device px
//! even at 3x HiDPI on 2560x1440, and total overdraw stays well under the
//! 6x sandbox fill budget even at 640x360.

use seeddesk_theme_kit::math::{clamp, clamp01, floor, lerp};
use seeddesk_theme_sdk::{
    emit_rect, emit_sdf_box, pack_rgba_u32, DecorationLayer, LineCap, LineJoin, PathStyle, Rect,
    Stroke, VectorPathBuilder,
};

use crate::bed::{
    grain_facet, grain_mineral, has_grain, is_covered_cell, vel_speed, Bed, MAX_ROWS,
    MINERAL_CORAL, MINERAL_GOLD,
};

const LAYER: DecorationLayer = DecorationLayer::Background;

// Hard self-enforced render caps well inside the sandbox limits
// (MAX_SANDBOX_NODES = 1024, MAX_SANDBOX_VECTOR_PATHS = 256, MAX_COMMANDS = 4096).
const MAX_NODES_BUDGET: usize = 980;
const MAX_PATHS_BUDGET: usize = 250;
const MAX_COMMANDS_BUDGET: usize = 3980;
/// Nodes kept back from the grains for the brass hopper, drawn after the sand.
const HOPPER_NODE_RESERVE: usize = 48;
/// The most nodes the frame reaches once the grains and the hopper are drawn:
/// well within the sandbox's 1,024, so a collapsing cone never meets the cap.
/// A glint yields to the grains still to come, so glints go first.
const GRAIN_NODE_CEILING: usize = 880;

/// Maximum columns in one horizontal sand tile slice (4 * 28 + 1 = 113 <= 128 cmds).
const MAX_STRIP_COLS: usize = 28;
/// Maximum stacked mineral ribbons tracked simultaneously across a tile strip.
const MAX_RIBBONS: usize = 16;

// Hourglass's embedded five-colour glass & mineral palette (`hourglass.json`):
// `#130f1b`, `#466069`, `#e79a39`, `#ec6050`, `#ffedbb`.
const INK: [f32; 4] = rgb_u8(0x13, 0x0f, 0x1b);
const LIGHT: [f32; 4] = rgb_u8(0x46, 0x60, 0x69);
const GOLD: [f32; 4] = rgb_u8(0xe7, 0x9a, 0x39);
const CORAL: [f32; 4] = rgb_u8(0xec, 0x60, 0x50);
const PEARL: [f32; 4] = rgb_u8(0xff, 0xed, 0xbb);
const GLINT: [f32; 4] = rgb_u8(0xff, 0xf6, 0xdd);

const fn rgb_u8(r: u8, g: u8, b: u8) -> [f32; 4] {
    [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0]
}

#[inline]
fn mix_rgba(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    let t = clamp01(t);
    [
        lerp(a[0], b[0], t),
        lerp(a[1], b[1], t),
        lerp(a[2], b[2], t),
        lerp(a[3], b[3], t),
    ]
}

#[inline]
fn with_alpha(c: [f32; 4], a: f32) -> [f32; 4] {
    [c[0], c[1], c[2], clamp01(a)]
}

#[inline]
fn mineral_color(mineral: u8) -> [f32; 4] {
    match mineral {
        MINERAL_GOLD => GOLD,
        MINERAL_CORAL => CORAL,
        _ => PEARL,
    }
}

#[inline]
fn bevel_stroke(color: [f32; 4], width: f32) -> Stroke {
    Stroke {
        rgba: pack_rgba_u32(color),
        width,
        cap: LineCap::Butt,
        join: LineJoin::Bevel,
        miter_limit: 1.0,
    }
}

struct Budget {
    nodes: usize,
    paths: usize,
    commands: usize,
}

impl Budget {
    const fn new() -> Self {
        Self {
            nodes: 0,
            paths: 0,
            commands: 0,
        }
    }

    fn rect(&mut self, rect: Rect, color: [f32; 4]) {
        if self.nodes >= MAX_NODES_BUDGET || rect.width <= 0.0 || rect.height <= 0.0 {
            return;
        }
        if emit_rect(LAYER, rect, color).is_some() {
            self.nodes += 1;
        }
    }

    fn sdf(&mut self, rect: Rect, radius: f32, color: [f32; 4]) {
        if self.nodes >= MAX_NODES_BUDGET || rect.width <= 0.0 || rect.height <= 0.0 {
            return;
        }
        if emit_sdf_box(LAYER, rect, radius, color).is_some() {
            self.nodes += 1;
        }
    }

    /// Fills one grain's box, keeping `held_back` nodes for what follows.
    fn grain(&mut self, rect: Rect, color: [f32; 4], held_back: usize) {
        if self.nodes + held_back + HOPPER_NODE_RESERVE < GRAIN_NODE_CEILING {
            self.rect(rect, color);
        }
    }

    fn emit_path(&mut self, path: &mut VectorPathBuilder<128>, style: &PathStyle) {
        let len = path.len();
        if len == 0 {
            return;
        }
        if self.nodes < MAX_NODES_BUDGET
            && self.paths < MAX_PATHS_BUDGET
            && self.commands + len <= MAX_COMMANDS_BUDGET
            && path.emit(LAYER, style).is_ok()
        {
            self.nodes += 1;
            self.paths += 1;
            self.commands += len;
        }
        path.clear();
    }
}

#[derive(Clone, Copy)]
struct ColRun {
    mineral: u8,
    top_r: u8,
    bot_r: u8,
    top_l: f32,
    top_r_y: f32,
    bot_l: f32,
    bot_r_y: f32,
}

impl ColRun {
    const EMPTY: Self = Self {
        mineral: 0,
        top_r: 0,
        bot_r: 0,
        top_l: 0.0,
        top_r_y: 0.0,
        bot_l: 0.0,
        bot_r_y: 0.0,
    };
}

#[derive(Clone, Copy)]
struct Ribbon {
    active: bool,
    continued: bool,
    mineral: u8,
    start_col: usize,
    len: usize,
    last_top_r: u8,
    last_bot_r: u8,
    top_l: [f32; MAX_STRIP_COLS],
    top_r: [f32; MAX_STRIP_COLS],
    bot_l: [f32; MAX_STRIP_COLS],
    bot_r: [f32; MAX_STRIP_COLS],
}

impl Ribbon {
    const EMPTY: Self = Self {
        active: false,
        continued: false,
        mineral: 0,
        start_col: 0,
        len: 0,
        last_top_r: 0,
        last_bot_r: 0,
        top_l: [0.0; MAX_STRIP_COLS],
        top_r: [0.0; MAX_STRIP_COLS],
        bot_l: [0.0; MAX_STRIP_COLS],
        bot_r: [0.0; MAX_STRIP_COLS],
    };
}

/// All-zero ribbon/run scratch kept inside `WORLD` so `WORLD` stays in zeroed `.bss`.
pub struct PaintScratch {
    ribbons: [Ribbon; MAX_RIBBONS],
    col_runs: [ColRun; MAX_ROWS],
    mineral_ymin: [f32; 3],
    mineral_ymax: [f32; 3],
}

impl PaintScratch {
    /// All-zero initializer so static `WORLD` lives in zeroed `.bss`.
    pub const fn new() -> Self {
        Self {
            ribbons: [Ribbon::EMPTY; MAX_RIBBONS],
            col_runs: [ColRun::EMPTY; MAX_ROWS],
            mineral_ymin: [0.0; 3],
            mineral_ymax: [0.0; 3],
        }
    }
}

/// Reusable `VectorPathBuilder` pool stored in its own static so `Option<HostError>::None`'s
/// non-zero discriminant tag does not drag the 230 KiB zeroed `WORLD` state into `.data`.
pub struct PaintPaths {
    mineral_paths: [VectorPathBuilder<128>; 3],
}

impl PaintPaths {
    pub const fn new() -> Self {
        Self {
            mineral_paths: [
                VectorPathBuilder::new(),
                VectorPathBuilder::new(),
                VectorPathBuilder::new(),
            ],
        }
    }
}

/// Draws the entire Hourglass cabinet and sand bed for one output.
pub fn draw_cabinet(bed: &Bed, scratch: &mut PaintScratch, paths: &mut PaintPaths) {
    if bed.cols == 0 || bed.rows == 0 || bed.vw <= 0.0 || bed.vh <= 0.0 {
        return;
    }
    let mut budget = Budget::new();
    emit_backdrop(bed, &mut budget, &mut paths.mineral_paths[0]);
    emit_rulers(bed, &mut budget, &mut paths.mineral_paths[0]);
    emit_sand(bed, &mut budget, scratch, paths);
    emit_hopper(bed, &mut budget, &mut paths.mineral_paths[0]);
}

/// Obsidian-indigo cabinet wash, cool skylight pool beneath the hopper,
/// compact diagonal glass reflections, and folded lower-corner agate seams.
fn emit_backdrop(bed: &Bed, budget: &mut Budget, path: &mut VectorPathBuilder<128>) {
    let vw = bed.vw;
    let vh = bed.vh;
    let source_x = bed.source_center_x();

    // 1. Deep obsidian glass ground (1.0x output fill).
    budget.rect(Rect::new(0.0, 0.0, vw, vh), INK);

    // 2. Soft pool of cool skylight beneath the top hopper (~0.40x fill total).
    let pool_w = (vw * 0.56).min(960.0);
    let pool_h = (vh * 0.52).min(640.0);
    let pool_y = (vh * 0.06).min(64.0);
    let glow_outer = with_alpha(mix_rgba(INK, LIGHT, 0.72), 0.24);
    let glow_mid = with_alpha(mix_rgba(INK, LIGHT, 0.88), 0.22);
    let glow_core = with_alpha(LIGHT, 0.16);
    budget.sdf(
        Rect::new(source_x - pool_w * 0.5, pool_y, pool_w, pool_h),
        pool_h * 0.48,
        glow_outer,
    );
    let mid_w = pool_w * 0.66;
    let mid_h = pool_h * 0.64;
    budget.sdf(
        Rect::new(source_x - mid_w * 0.5, pool_y + pool_h * 0.08, mid_w, mid_h),
        mid_h * 0.48,
        glow_mid,
    );
    let core_w = pool_w * 0.36;
    let core_h = pool_h * 0.38;
    budget.sdf(
        Rect::new(
            source_x - core_w * 0.5,
            pool_y + pool_h * 0.14,
            core_w,
            core_h,
        ),
        core_h * 0.48,
        glow_core,
    );

    // 3. Compact diagonal glass reflection panes (strictly <= 360x380 logical px
    //    so raster tiles remain <= 1140 dev px at 3x HiDPI).
    let sheen_specs = [
        (0.20, 0.08, 74.0_f32, 0.34, 0.11_f32),
        (0.32, 0.12, 16.0_f32, 0.30, 0.09_f32),
        (0.74, 0.16, 48.0_f32, 0.32, 0.09_f32),
    ];
    for (fx, fy, w_px, fh, alpha) in sheen_specs {
        let x0 = vw * fx;
        let y0 = vh * fy;
        let h = (vh * fh).min(360.0);
        let dx = (h * 0.30).min(120.0);
        let w = w_px.min(vw * 0.12);
        let x_top = x0.clamp(12.0, (vw - w - 12.0).max(12.0));
        let x_bot = (x_top - dx).max(8.0);
        path.clear();
        path.move_to([x_top, y0])
            .line_to([x_top + w, y0])
            .line_to([(x_bot + w).min(vw - 8.0), (y0 + h).min(vh - 8.0)])
            .line_to([x_bot, (y0 + h).min(vh - 8.0)])
            .close();
        budget.emit_path(
            path,
            &PathStyle::filled(pack_rgba_u32(with_alpha(LIGHT, alpha))),
        );
    }

    // 4. Folded warm agate seams nestled in the lower left and right corners
    //    (each <= 320x210 logical px -> <= 960 dev px at 3x HiDPI).
    let agate_w = (vw * 0.22).min(320.0);
    let agate_h = (vh * 0.20).min(210.0);
    let corner_layers = [
        (
            1.0_f32,
            with_alpha(mix_rgba(INK, CORAL, 0.28), 0.34),
            with_alpha(mix_rgba(INK, GOLD, 0.28), 0.34),
        ),
        (
            0.72_f32,
            with_alpha(mix_rgba(INK, GOLD, 0.22), 0.42),
            with_alpha(mix_rgba(INK, CORAL, 0.22), 0.42),
        ),
        (0.45_f32, with_alpha(INK, 0.65), with_alpha(INK, 0.65)),
    ];
    for (scale, left_col, right_col) in corner_layers {
        let w = agate_w * scale;
        let h = agate_h * scale;
        // Lower-left agate fold
        path.clear();
        path.move_to([0.0, vh - h])
            .quad_to([w * 0.46, vh - h * 0.62], [w, vh])
            .line_to([0.0, vh])
            .close();
        budget.emit_path(path, &PathStyle::filled(pack_rgba_u32(left_col)));

        // Lower-right agate fold
        path.clear();
        path.move_to([vw, vh - h])
            .quad_to([vw - w * 0.46, vh - h * 0.62], [vw - w, vh])
            .line_to([vw, vh])
            .close();
        budget.emit_path(path, &PathStyle::filled(pack_rgba_u32(right_col)));
    }

    // Delicate luminous mineral vein tracing each corner agate seam.
    let left_vein = PathStyle::stroked(bevel_stroke(with_alpha(CORAL, 0.30), 1.4));
    path.clear();
    path.move_to([0.0, vh - agate_h * 0.72])
        .quad_to([agate_w * 0.34, vh - agate_h * 0.44], [agate_w * 0.72, vh]);
    budget.emit_path(path, &left_vein);

    let right_vein = PathStyle::stroked(bevel_stroke(with_alpha(GOLD, 0.30), 1.4));
    path.clear();
    path.move_to([vw, vh - agate_h * 0.72]).quad_to(
        [vw - agate_w * 0.34, vh - agate_h * 0.44],
        [vw - agate_w * 0.72, vh],
    );
    budget.emit_path(path, &right_vein);
}

/// Left and right engraved brass measurement scales framing the cabinet.
fn emit_rulers(bed: &Bed, budget: &mut Budget, path: &mut VectorPathBuilder<128>) {
    let vw = bed.vw;
    let vh = bed.vh;
    let top = 16.0_f32;
    let bottom = (vh - 16.0).max(top + 40.0);
    let span_h = bottom - top;
    let mark = mix_rgba(LIGHT, GOLD, 0.52);
    let rail = mix_rgba(INK, mark, 0.45);
    let tick_style = PathStyle::stroked(bevel_stroke(mark, 1.2));
    let finial_style = PathStyle::filled(pack_rgba_u32(mark));

    // Split vertical tick strips into <= 320 logical px bands so every stroke
    // path stays <= 960 dev px at 3x HiDPI.
    let chunk_h = 320.0_f32;
    let tick_step = 20.0_f32;

    for right in [false, true] {
        let rail_x = if right { vw - 16.0 } else { 16.0 };
        let dir = if right { -1.0_f32 } else { 1.0_f32 };

        // Full-height crisp hairline rail (SDF rect, zero vector tile cap).
        budget.rect(
            Rect::new(rail_x - 0.6, top + 9.0, 1.2, (span_h - 18.0).max(1.0)),
            rail,
        );

        // Top and bottom brass diamond finials.
        for cy in [top + 6.0, bottom - 6.0] {
            path.clear();
            path.move_to([rail_x, cy - 4.0])
                .line_to([rail_x + 4.0, cy])
                .line_to([rail_x, cy + 4.0])
                .line_to([rail_x - 4.0, cy])
                .close();
            budget.emit_path(path, &finial_style);
        }

        // Graduated horizontal ticks emitted in bounded vertical chunks.
        let mut chunk_start = top + tick_step;
        let end_y = bottom - 12.0;
        let mut tick_idx = 1_usize;
        while chunk_start < end_y {
            let chunk_end = (chunk_start + chunk_h).min(end_y);
            path.clear();
            let mut y = chunk_start;
            while y < chunk_end {
                if path.remaining() < 2 {
                    budget.emit_path(path, &tick_style);
                }
                let len = if tick_idx % 5 == 0 { 11.0 } else { 5.0 };
                path.move_to([rail_x + dir * 1.0, y])
                    .line_to([rail_x + dir * (1.0 + len), y]);
                y += tick_step;
                tick_idx += 1;
            }
            budget.emit_path(path, &tick_style);
            chunk_start = y;
        }
    }
}

/// Cut-glass and brass top hopper with suspension wires, live draining
/// stratified sand reservoir, glass facet glints, brass collar, and diamond seal.
fn emit_hopper(bed: &Bed, budget: &mut Budget, path: &mut VectorPathBuilder<128>) {
    let s = bed.hopper_h / 72.0;
    let cx = bed.source_center_x();
    let neck_half = clamp(bed.cell_w * 2.3, 14.0 * s, 26.0 * s);
    let top_half = neck_half + 33.0 * s;
    let rim_half = neck_half + 40.0 * s;
    let wire_x = neck_half + 30.0 * s;

    let bronze = mix_rgba(INK, GOLD, 0.52);
    let brass_lit = mix_rgba(bronze, PEARL, 0.42);
    let brass_mid = mix_rgba(bronze, GOLD, 0.55);

    // 1. Suspension wires from the top cabinet edge.
    let wire_w = (1.4 * s).max(1.0);
    for sign in [-1.0_f32, 1.0_f32] {
        budget.rect(
            Rect::new(cx + sign * wire_x - wire_w * 0.5, 0.0, wire_w, 12.0 * s),
            brass_lit,
        );
    }

    // 2. Cut-glass tapered funnel body (`y = 18*s..64*s`).
    let y_top = 18.0 * s;
    let y_bot = 64.0 * s;
    let glass_left = mix_rgba(LIGHT, INK, 0.52);
    let glass_right = mix_rgba(LIGHT, INK, 0.74);

    path.clear();
    path.move_to([cx - top_half, y_top])
        .line_to([cx + top_half, y_top])
        .line_to([cx + neck_half, y_bot])
        .line_to([cx - neck_half, y_bot])
        .close();
    budget.emit_path(path, &PathStyle::filled(pack_rgba_u32(glass_left)));

    // Darker right glass facet for 3D cut-glass bevel depth.
    path.clear();
    path.move_to([cx, y_top])
        .line_to([cx + top_half, y_top])
        .line_to([cx + neck_half, y_bot])
        .line_to([cx, y_bot])
        .close();
    budget.emit_path(
        path,
        &PathStyle::filled(pack_rgba_u32(with_alpha(glass_right, 0.58))),
    );

    // 3. Live draining stratified sand reservoir inside the glass funnel.
    let fill = bed.hopper_fill();
    if fill > 0.001 {
        let res_bot = 61.5 * s;
        let fill_h = 37.0 * s * fill;
        let res_top = (res_bot - fill_h).max(20.0 * s);
        let half_at = |y: f32| {
            let t = clamp01((y - y_top) / (y_bot - y_top));
            lerp(top_half, neck_half, t) - 1.5 * s
        };

        // Three wavy mineral strata visible through the glass (Gold base,
        // Pearl middle, Coral surface crest — matching legacy `paint.rs::hopper`).
        let y_mid1 = (res_top + 6.0 * s).min(res_bot);
        let y_mid2 = (res_top + 11.5 * s).min(res_bot);

        // Base Gold chamber
        let hw_t = half_at(res_top);
        let hw_b = half_at(res_bot);
        path.clear();
        path.move_to([cx - hw_t, res_top])
            .quad_to([cx, res_top + 2.2 * s], [cx + hw_t, res_top])
            .line_to([cx + hw_b, res_bot])
            .line_to([cx - hw_b, res_bot])
            .close();
        budget.emit_path(
            path,
            &PathStyle::filled(pack_rgba_u32(with_alpha(GOLD, 0.72))),
        );

        // Pearl ribbon near upper chamber
        if y_mid2 > res_top + 0.5 {
            let hw_m2 = half_at(y_mid2);
            path.clear();
            path.move_to([cx - hw_t, res_top])
                .quad_to([cx, res_top + 2.2 * s], [cx + hw_t, res_top])
                .line_to([cx + hw_m2, y_mid2])
                .quad_to([cx, y_mid2 + 1.8 * s], [cx - hw_m2, y_mid2])
                .close();
            budget.emit_path(
                path,
                &PathStyle::filled(pack_rgba_u32(with_alpha(PEARL, 0.68))),
            );
        }

        // Coral upper crest layer
        if y_mid1 > res_top + 0.5 {
            let hw_m1 = half_at(y_mid1);
            path.clear();
            path.move_to([cx - hw_t, res_top])
                .quad_to([cx, res_top + 2.0 * s], [cx + hw_t, res_top])
                .line_to([cx + hw_m1, y_mid1])
                .quad_to([cx, y_mid1 + 1.6 * s], [cx - hw_m1, y_mid1])
                .close();
            budget.emit_path(
                path,
                &PathStyle::filled(pack_rgba_u32(with_alpha(CORAL, 0.72))),
            );
        }
    }

    // 4. Cut-glass specular reflection glints inside the funnel.
    let glint_style = PathStyle::filled(pack_rgba_u32(with_alpha(PEARL, 0.44)));
    path.clear();
    path.move_to([cx - top_half * 0.68, y_top + 2.0 * s])
        .line_to([cx - top_half * 0.54, y_top + 2.0 * s])
        .line_to([cx - neck_half * 0.54, y_bot - 2.0 * s])
        .line_to([cx - neck_half * 0.68, y_bot - 2.0 * s])
        .close();
    budget.emit_path(path, &glint_style);

    let glint_thin = PathStyle::filled(pack_rgba_u32(with_alpha(GLINT, 0.34)));
    path.clear();
    path.move_to([cx + top_half * 0.78, y_top + 2.0 * s])
        .line_to([cx + top_half * 0.85, y_top + 2.0 * s])
        .line_to([cx + neck_half * 0.85, y_bot - 2.0 * s])
        .line_to([cx + neck_half * 0.78, y_bot - 2.0 * s])
        .close();
    budget.emit_path(path, &glint_thin);

    // 5. Tapered brass side rails flanking the glass body.
    let rail_style = PathStyle::stroked(bevel_stroke(brass_lit, (2.6 * s).max(1.5)));
    path.clear();
    path.move_to([cx - top_half, y_top])
        .line_to([cx - neck_half, y_bot])
        .move_to([cx + top_half, y_top])
        .line_to([cx + neck_half, y_bot]);
    budget.emit_path(path, &rail_style);

    // 6. Top brass rim bar (`y = 12*s..18*s`) + paired gold diamond end stops.
    let emit_trim_bar = |budget: &mut Budget, y0: f32, half_w: f32, h: f32| {
        let w = half_w * 2.0;
        let x0 = cx - half_w;
        budget.rect(Rect::new(x0, y0, w, h * 0.18), PEARL);
        budget.rect(Rect::new(x0, y0 + h * 0.18, w, h * 0.24), GOLD);
        budget.rect(Rect::new(x0, y0 + h * 0.42, w, h * 0.34), brass_mid);
        budget.rect(Rect::new(x0, y0 + h * 0.76, w, h * 0.24), INK);
    };
    emit_trim_bar(budget, 12.0 * s, rim_half, 6.0 * s);

    let stop_style = PathStyle::filled(pack_rgba_u32(GOLD));
    let stop_r = 4.0 * s;
    for sign in [-1.0_f32, 1.0_f32] {
        let sx = cx + sign * rim_half;
        let sy = 15.0 * s;
        path.clear();
        path.move_to([sx, sy - stop_r])
            .line_to([sx + stop_r, sy])
            .line_to([sx, sy + stop_r])
            .line_to([sx - stop_r, sy])
            .close();
        budget.emit_path(path, &stop_style);
    }

    // 7. Bottom brass nozzle collar (`y = 64*s..72*s`).
    emit_trim_bar(budget, 64.0 * s, neck_half + 4.0 * s, 8.0 * s);

    // 8. Central inlaid horological diamond medallion at `(cx, 38*s)`.
    let my = 38.0 * s;
    for (r, color) in [(8.0 * s, PEARL), (5.8 * s, INK), (3.0 * s, GOLD)] {
        path.clear();
        path.move_to([cx, my - r])
            .line_to([cx + r, my])
            .line_to([cx, my + r])
            .line_to([cx - r, my])
            .close();
        budget.emit_path(path, &PathStyle::filled(pack_rgba_u32(color)));
    }
}

/// Whether `(x, y)` holds a visible, settled/piled grain (as opposed to an
/// actively falling airborne grain).
#[inline(always)]
fn is_settled(bed: &Bed, x: usize, y: usize) -> bool {
    let i = y * bed.cols + x;
    let c = bed.cells[i];
    if !has_grain(c) || is_covered_cell(c) {
        return false;
    }
    if y + 1 >= bed.rows {
        return true;
    }
    let below = bed.cells[i + bed.cols];
    is_covered_cell(below) || (has_grain(below) && vel_speed(bed.vel[i]) < 6)
}

/// Whether `(x, y)` holds a visible grain still in the air.
#[inline(always)]
fn is_falling(bed: &Bed, x: usize, y: usize) -> bool {
    let c = bed.cells[y * bed.cols + x];
    has_grain(c) && !is_covered_cell(c) && !is_settled(bed, x, y)
}

/// A length on whole logical pixels, the same at every display scale, so
/// neighbouring grains share their edges exactly.
#[inline(always)]
fn snap(value: f32) -> f32 {
    floor(value + 0.5)
}

/// The left edge of column `col`, on whole logical pixels.
#[inline(always)]
fn grid_x(bed: &Bed, col: usize) -> f32 {
    snap(bed.col_x(col))
}

/// The top edge of row `row`, on whole logical pixels.
#[inline(always)]
fn grid_y(bed: &Bed, row: usize) -> f32 {
    snap(bed.row_y(row))
}

/// The face of one grain: its mineral darkened by its own cut, and lit
/// where it lies open to the air.
fn grain_face(cell: u8, exposed: bool) -> [f32; 4] {
    let level = f32::from(grain_facet(cell)) / 31.0;
    let face = mix_rgba(mineral_color(grain_mineral(cell)), INK, 0.04 + 0.18 * level);
    if exposed {
        mix_rgba(face, PEARL, 0.24)
    } else {
        face
    }
}

/// Draws grain `(x, y)` as one block filling its cell, with a glint along
/// the top of an exposed grain as wide as its cut. `held_back` nodes stay
/// free for the grains still to come.
fn emit_grain(bed: &Bed, x: usize, y: usize, exposed: bool, budget: &mut Budget, held_back: usize) {
    let cell = bed.cells[y * bed.cols + x];
    let (x0, x1) = (grid_x(bed, x), grid_x(bed, x + 1));
    let (y0, y1) = (grid_y(bed, y), grid_y(bed, y + 1));
    let (w, h) = (x1 - x0, y1 - y0);
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let face = grain_face(cell, exposed);
    budget.grain(Rect::new(x0, y0, w, h), face, held_back);
    if exposed && h >= 3.0 {
        let cut = f32::from(2 + grain_facet(cell) % 6) / 8.0;
        let shine = snap(w * cut).clamp(1.0, w);
        let lip = snap(h * 0.25).max(1.0);
        budget.grain(
            Rect::new(x0, y0, shine, lip),
            mix_rgba(face, GLINT, 0.76),
            held_back,
        );
    }
}

/// Emits the stepped mineral strata under the settled grains, then every
/// grain, settled and falling, across compact viewport tiles.
fn emit_sand(bed: &Bed, budget: &mut Budget, scratch: &mut PaintScratch, paths: &mut PaintPaths) {
    if bed.issued == 0 {
        return;
    }
    // Scale-independent tile grid guaranteeing every VectorPath stays strictly
    // <= 512 x 360 logical px (<= 1536 dev px at 3x HiDPI, well <= 2048).
    let h_strips = ((bed.vw / 420.0) as usize + 1).clamp(4, 16);
    let v_bands = ((bed.sand_h / 340.0) as usize + 1).clamp(2, 8);
    let strip_cols = bed.cols.div_ceil(h_strips).min(MAX_STRIP_COLS);
    let band_rows = bed.rows.div_ceil(v_bands);

    let mut band_start = 0usize;
    while band_start < bed.rows {
        let band_end = (band_start + band_rows).min(bed.rows);
        // Skip completely empty vertical bands immediately.
        let mut band_min_c = bed.cols;
        let mut band_max_c = 0usize;
        for y in band_start..band_end {
            let (s, e) = bed.spans[y];
            if s < e {
                band_min_c = band_min_c.min(s as usize);
                band_max_c = band_max_c.max(e as usize);
            }
        }
        if band_min_c < band_max_c {
            let mut strip_start = (band_min_c / strip_cols) * strip_cols;
            while strip_start < band_max_c {
                let strip_end = (strip_start + strip_cols).min(bed.cols);
                emit_strata_tile(
                    bed,
                    strip_start,
                    strip_end,
                    band_start,
                    band_end,
                    budget,
                    scratch,
                    paths,
                );
                strip_start = strip_end;
            }
        }
        band_start = band_end;
    }

    emit_grains(bed, budget);
}

/// Every visible grain, settled ones first so falling ones pass in front.
/// Each grain keeps back a node for every grain after it, and an exposed
/// one's glint is only drawn while that still leaves room for them all.
fn emit_grains(bed: &Bed, budget: &mut Budget) {
    let mut remaining = 0usize;
    for y in 0..bed.rows {
        let (s, e) = bed.spans[y];
        let base = y * bed.cols;
        for x in s as usize..e as usize {
            let c = bed.cells[base + x];
            if has_grain(c) && !is_covered_cell(c) {
                remaining += 1;
            }
        }
    }
    for falling in [false, true] {
        for y in 0..bed.rows {
            let (s, e) = bed.spans[y];
            for x in s as usize..e as usize {
                let shown = if falling {
                    is_falling(bed, x, y)
                } else {
                    is_settled(bed, x, y)
                };
                if !shown {
                    continue;
                }
                remaining = remaining.saturating_sub(1);
                let exposed = falling || {
                    y == 0 || {
                        let above = bed.cells[(y - 1) * bed.cols + x];
                        !has_grain(above) || is_covered_cell(above)
                    }
                };
                emit_grain(bed, x, y, exposed, budget, remaining);
            }
        }
    }
}

fn flush_mineral_path(
    mineral_idx: usize,
    budget: &mut Budget,
    scratch: &mut PaintScratch,
    paths: &mut PaintPaths,
) {
    let color = mineral_color((mineral_idx + 1) as u8);
    let style = PathStyle::filled(pack_rgba_u32(color));
    budget.emit_path(&mut paths.mineral_paths[mineral_idx], &style);
    scratch.mineral_ymin[mineral_idx] = f32::INFINITY;
    scratch.mineral_ymax[mineral_idx] = f32::NEG_INFINITY;
}

fn append_ribbon_to_mineral_path(
    bed: &Bed,
    ribbon: &Ribbon,
    budget: &mut Budget,
    scratch: &mut PaintScratch,
    paths: &mut PaintPaths,
) {
    let len = ribbon.len;
    if len == 0 {
        return;
    }
    let m_idx = (ribbon.mineral.saturating_sub(1) as usize).min(2);
    // Compute the exact command count written by this ribbon so the builder
    // flushes cleanly before ever risking overflow (worst case 4*len + 1 <= 113 <= 128).
    let mut exact_cmds = len * 2 + 3;
    for k in 1..len {
        if (ribbon.top_l[k] - ribbon.top_r[k - 1]).abs() > 0.25 {
            exact_cmds += 1;
        }
    }
    for k in 0..len.saturating_sub(1) {
        if (ribbon.bot_r[k] - ribbon.bot_l[k + 1]).abs() > 0.25 {
            exact_cmds += 1;
        }
    }

    // Measure tight vertical bounds of this ribbon so we never combine two
    // vertically distant shelves (e.g. a window ledge and a floor pile) into
    // one path whose bounding box wastes fill budget over empty air.
    let mut r_ymin = f32::INFINITY;
    let mut r_ymax = f32::NEG_INFINITY;
    for k in 0..len {
        r_ymin = r_ymin.min(ribbon.top_l[k]).min(ribbon.top_r[k]);
        r_ymax = r_ymax.max(ribbon.bot_l[k]).max(ribbon.bot_r[k]);
    }
    let gap_limit = bed.cell_h * 5.0;
    let too_far = !paths.mineral_paths[m_idx].is_empty()
        && (r_ymin > scratch.mineral_ymax[m_idx] + gap_limit
            || r_ymax < scratch.mineral_ymin[m_idx] - gap_limit);

    if paths.mineral_paths[m_idx].remaining() < exact_cmds || too_far {
        flush_mineral_path(m_idx, budget, scratch, paths);
    }

    let path = &mut paths.mineral_paths[m_idx];
    let x0 = grid_x(bed, ribbon.start_col);
    // Tiny horizontal seam bleed (0.25 px) when continuing into an adjacent tile.
    let x_end_bleed = if ribbon.start_col + len < bed.cols {
        0.25_f32
    } else {
        0.0
    };

    path.move_to([x0, ribbon.top_l[0]]);
    for k in 0..len {
        let xr =
            grid_x(bed, ribbon.start_col + k + 1) + if k + 1 == len { x_end_bleed } else { 0.0 };
        if k > 0 && (ribbon.top_l[k] - ribbon.top_r[k - 1]).abs() > 0.25 {
            path.line_to([grid_x(bed, ribbon.start_col + k), ribbon.top_l[k]]);
        }
        path.line_to([xr, ribbon.top_r[k]]);
    }
    for k in (0..len).rev() {
        let xl = grid_x(bed, ribbon.start_col + k);
        let xr =
            grid_x(bed, ribbon.start_col + k + 1) + if k + 1 == len { x_end_bleed } else { 0.0 };
        if k + 1 == len {
            path.line_to([xr, ribbon.bot_r[k]]);
        } else if (ribbon.bot_r[k] - ribbon.bot_l[k + 1]).abs() > 0.25 {
            path.line_to([xr, ribbon.bot_r[k]]);
        }
        path.line_to([xl, ribbon.bot_l[k]]);
    }
    path.close();

    scratch.mineral_ymin[m_idx] = scratch.mineral_ymin[m_idx].min(r_ymin);
    scratch.mineral_ymax[m_idx] = scratch.mineral_ymax[m_idx].max(r_ymax);
}

/// Emits the stepped mineral strata of the settled sand in one tile: each
/// column's runs of one mineral, joined into ribbons along the tile, on the
/// same whole-pixel grid as the grains drawn over them.
#[allow(clippy::too_many_arguments)]
fn emit_strata_tile(
    bed: &Bed,
    c0: usize,
    c1: usize,
    r0: usize,
    r1: usize,
    budget: &mut Budget,
    scratch: &mut PaintScratch,
    paths: &mut PaintPaths,
) {
    // Tighten tile bounds to the actual occupied sand span within [c0..c1, r0..r1].
    let mut tile_c0 = c1;
    let mut tile_c1 = c0;
    let mut tile_r0 = r1;
    let mut tile_r1 = r0;
    for y in r0..r1 {
        let (s, e) = bed.spans[y];
        if s < e {
            let cs = (s as usize).max(c0);
            let ce = (e as usize).min(c1);
            if cs < ce {
                tile_c0 = tile_c0.min(cs);
                tile_c1 = tile_c1.max(ce);
                tile_r0 = tile_r0.min(y);
                tile_r1 = tile_r1.max(y + 1);
            }
        }
    }
    if tile_c0 >= tile_c1 || tile_r0 >= tile_r1 {
        return;
    }

    for r in &mut scratch.ribbons {
        r.active = false;
    }
    for m in 0..3 {
        paths.mineral_paths[m].clear();
        scratch.mineral_ymin[m] = f32::INFINITY;
        scratch.mineral_ymax[m] = f32::NEG_INFINITY;
    }

    let cols = bed.cols;
    let rows = bed.rows;

    // Sweep columns left-to-right across the occupied tile region, stitching
    // contiguous mineral runs into stepped ribbons.
    for x in tile_c0..tile_c1 {
        let mut run_count = 0usize;
        let mut y = tile_r0;
        while y < tile_r1 {
            if !is_settled(bed, x, y) {
                y += 1;
                continue;
            }
            let mineral = grain_mineral(bed.cells[y * cols + x]);
            let top_r = y;
            while y + 1 < tile_r1
                && is_settled(bed, x, y + 1)
                && grain_mineral(bed.cells[(y + 1) * cols + x]) == mineral
            {
                y += 1;
            }
            let bot_r = y;
            y += 1;

            // Bleed bottom edge slightly into sand underneath so adjacent
            // mineral strata or vertical bands never show a hairline gap.
            let has_sand_below = bot_r + 1 < rows && is_settled(bed, x, bot_r + 1);
            let bot_y = grid_y(bed, bot_r + 1) + if has_sand_below { 0.45 } else { 0.0 };
            let top_y = grid_y(bed, top_r).min(bot_y);

            if run_count < scratch.col_runs.len() {
                scratch.col_runs[run_count] = ColRun {
                    mineral,
                    top_r: top_r as u8,
                    bot_r: bot_r as u8,
                    top_l: top_y,
                    top_r_y: top_y,
                    bot_l: bot_y,
                    bot_r_y: bot_y,
                };
                run_count += 1;
            }
        }

        // Mark all open ribbons as not yet continued in this column.
        for r in &mut scratch.ribbons {
            r.continued = false;
        }

        // Match each run in column `x` to an overlapping open ribbon of the same mineral.
        for ri in 0..run_count {
            let run = scratch.col_runs[ri];
            let mut matched = None;
            for idx in 0..MAX_RIBBONS {
                let rib = &scratch.ribbons[idx];
                if !rib.active || rib.continued || rib.mineral != run.mineral {
                    continue;
                }
                if rib.len >= MAX_STRIP_COLS {
                    continue;
                }
                // Overlap vertically or touch diagonally by 1 row.
                let touches = run.top_r <= rib.last_bot_r.saturating_add(1)
                    && rib.last_top_r <= run.bot_r.saturating_add(1);
                if touches {
                    matched = Some(idx);
                    break;
                }
            }
            if let Some(idx) = matched {
                let rib = &mut scratch.ribbons[idx];
                let k = rib.len;
                rib.top_l[k] = run.top_l;
                rib.top_r[k] = run.top_r_y;
                rib.bot_l[k] = run.bot_l;
                rib.bot_r[k] = run.bot_r_y;
                rib.len += 1;
                rib.last_top_r = run.top_r;
                rib.last_bot_r = run.bot_r;
                rib.continued = true;
            } else {
                // Allocate a free ribbon slot, flushing one if full.
                let slot = match scratch.ribbons.iter().position(|r| !r.active) {
                    Some(slot) => slot,
                    None => {
                        let victim = scratch
                            .ribbons
                            .iter()
                            .position(|r| !r.continued)
                            .unwrap_or(0);
                        let closed = scratch.ribbons[victim];
                        scratch.ribbons[victim].active = false;
                        append_ribbon_to_mineral_path(bed, &closed, budget, scratch, paths);
                        victim
                    }
                };
                let rib = &mut scratch.ribbons[slot];
                rib.active = true;
                rib.continued = true;
                rib.mineral = run.mineral;
                rib.start_col = x;
                rib.len = 1;
                rib.last_top_r = run.top_r;
                rib.last_bot_r = run.bot_r;
                rib.top_l[0] = run.top_l;
                rib.top_r[0] = run.top_r_y;
                rib.bot_l[0] = run.bot_l;
                rib.bot_r[0] = run.bot_r_y;
            }
        }

        // Flush any open ribbon that ended before column `x`.
        for idx in 0..MAX_RIBBONS {
            if scratch.ribbons[idx].active && !scratch.ribbons[idx].continued {
                let closed = scratch.ribbons[idx];
                scratch.ribbons[idx].active = false;
                append_ribbon_to_mineral_path(bed, &closed, budget, scratch, paths);
            }
        }
    }

    // Flush ribbons remaining at tile right edge.
    for idx in 0..MAX_RIBBONS {
        if scratch.ribbons[idx].active {
            let closed = scratch.ribbons[idx];
            scratch.ribbons[idx].active = false;
            append_ribbon_to_mineral_path(bed, &closed, budget, scratch, paths);
        }
    }

    for m in 0..3 {
        if !paths.mineral_paths[m].is_empty() {
            flush_mineral_path(m, budget, scratch, paths);
        }
    }
}
