//! Deterministic CPU reference renderer matching `canvas.wgsl`, `reference.rs`, and
//! `reference_linear.rs` pixel math (17-tap separable blur, exact `source_span` glyphs,
//! `ControlAnchorNode` no-op).
//! Supports `EncodedSrgb`/`LinearFp16`, isolated `Group` layers, `TileCache`, and persistent RGBA8
//! ping-pong targets.

use std::collections::BTreeMap;
use std::time::Instant;

use anyhow::ensure;
use seeddesk_scene::{
    BoxFill, BoxShadow, ColorRgba, CornerSpec, EvaluatedGroup, EvaluatedNode, EvaluatedScene,
    FrameEvalContext, ImageSampling, NodeId, NodeKind, PositionedGlyph, RectF, SceneTree,
    SurfaceId, TileCacheHint, Transform3D,
};

use crate::atlas::TextureAtlas;
use crate::color::{
    encoded_straight_to_linear_premul, f64_to_rgba8, linear_premul_to_encoded_straight,
    premultiply, rgba8_to_f64, source_over_encoded, source_over_linear, unpremultiply,
    ColorSpaceMode, OutputColorTransform,
};
use crate::engine::{ExternalSurfaceBuffer, FramePassTimings, SurfaceAlpha};
use crate::group_layers::{isolates, within};
use crate::pass3d::{self, InputImage, Pass3dFrame, PingPongPool};
use crate::quality::{AccessibilityOverrides, QualityBudget};
use crate::tiles::{CachedTile, TileCache, TileKey, TilePixels};

/// Exact integer `source_span` matching `canvas.wgsl` lines 42-46 and
/// `seeddesk-mutator-paint/src/paint.rs::source_span`.
/// Guarantees >=1 source texel per destination pixel and exact 1:1 blits (`count == source`) with
/// zero reciprocal drift.
#[inline]
pub fn source_span(index: u32, count: u32, source: u32) -> (u32, u32) {
    let count = count.max(1);
    let source = source.max(1);
    let first = ((u64::from(index) * u64::from(source)) / u64::from(count)) as u32;
    let first = first.min(source - 1);
    let last = ((u64::from(index + 1) * u64::from(source)) / u64::from(count)) as u32;
    let last = last.max(first + 1).min(source);
    (first, last)
}

/// Signed distance from `point` to an SDF box with independently rounded or cut
/// corners clockwise from top-left, in `f64` matching `reference.rs::box_distance`
/// and `canvas.wgsl::box_distance`.
#[inline]
pub fn sdf_box_distance_f64(bounds: RectF, corners: [CornerSpec; 4], point: [f64; 2]) -> f64 {
    let half_w = (f64::from(bounds.width) * 0.5).max(0.0);
    let half_h = (f64::from(bounds.height) * 0.5).max(0.0);
    let lx = point[0] - (f64::from(bounds.x) + half_w);
    let ly = point[1] - (f64::from(bounds.y) + half_h);
    let corner = match (lx >= 0.0, ly >= 0.0) {
        (false, false) => corners[0],
        (true, false) => corners[1],
        (true, true) => corners[2],
        (false, true) => corners[3],
    };
    let ox = lx.abs() - half_w;
    let oy = ly.abs() - half_h;
    let square = ox.max(0.0).hypot(oy.max(0.0)) + ox.max(oy).min(0.0);
    let reach = half_w.min(half_h);
    match corner {
        CornerSpec::Square => square,
        CornerSpec::Radius(r) => {
            let radius = f64::from(r).clamp(0.0, reach);
            let ix = ox + radius;
            let iy = oy + radius;
            ix.max(0.0).hypot(iy.max(0.0)) + ix.max(iy).min(0.0) - radius
        }
        CornerSpec::Cut(c) => {
            let cut = f64::from(c).clamp(0.0, reach);
            square.max((ox + oy + cut) / std::f64::consts::SQRT_2)
        }
        CornerSpec::Scoop(s) => {
            let scoop = f64::from(s).clamp(0.0, reach);
            if scoop <= 0.0 {
                square
            } else if ox <= 0.0 && oy <= 0.0 {
                square.max(scoop - ox.hypot(oy))
            } else if ox <= -scoop || oy <= -scoop {
                square
            } else {
                (ox + scoop).hypot(oy).min(ox.hypot(oy + scoop))
            }
        }
    }
}

#[inline]
fn shape_coverage(distance: f64) -> f64 {
    (0.5 - distance).clamp(0.0, 1.0)
}

#[inline]
fn mix4(a: [f64; 4], b: [f64; 4], t: f64) -> [f64; 4] {
    [
        a[0] * (1.0 - t) + b[0] * t,
        a[1] * (1.0 - t) + b[1] * t,
        a[2] * (1.0 - t) + b[2] * t,
        a[3] * (1.0 - t) + b[3] * t,
    ]
}

/// Retained CPU frame surface supporting incremental damage updates without
/// re-quantizing linear buffers between frames.
#[derive(Clone, Debug, Default)]
pub struct CpuTargetState {
    pub width: u32,
    pub height: u32,
    pub color_mode: ColorSpaceMode,
    pub encoded_rgba8: Vec<u8>,
    pub linear_premul: Vec<[f64; 4]>,
    /// Persistent RGBA8 ping-pong simulation targets.
    pub ping_pong: PingPongPool<Vec<u8>>,
    /// Persistent CPU wave-field basins by render target key.
    pub wave_sims: BTreeMap<u64, crate::wave_field::WaveSim>,
    /// Cached ray-traced optical-bench geometry reused across stationary frames.
    pub optics_cache: crate::optics::OpticsCache,
}

pub struct CpuRenderContext<'a> {
    pub viewport: [u32; 2],
    pub color_mode: ColorSpaceMode,
    pub output_transform: &'a OutputColorTransform,
    pub budget: QualityBudget,
    pub overrides: AccessibilityOverrides,
    pub background: ColorRgba,
    pub damage: &'a [RectF],
    pub atlas: &'a mut TextureAtlas,
    pub tile_cache: &'a mut TileCache,
    pub external_surfaces: &'a BTreeMap<SurfaceId, ExternalSurfaceBuffer>,
    pub scale_percent: u16,
    pub pass3d: Pass3dFrame<'a>,
    /// Current render target key for persistent per-target wave basins.
    pub render_target_key: u64,
    /// Planned wave-field simulation step for this frame, if active.
    pub wave_plan: Option<&'a crate::wave_field::WaveUpdatePlan>,
}

enum CpuSurface<'a> {
    Encoded {
        width: u32,
        height: u32,
        pixels: &'a mut [u8],
    },
    EncodedFloat {
        width: u32,
        height: u32,
        pixels: &'a mut [[f32; 4]],
    },
    Linear {
        width: u32,
        height: u32,
        pixels: &'a mut [[f64; 4]],
    },
}

impl CpuSurface<'_> {
    fn width(&self) -> u32 {
        match self {
            Self::Encoded { width, .. }
            | Self::EncodedFloat { width, .. }
            | Self::Linear { width, .. } => *width,
        }
    }

    fn height(&self) -> u32 {
        match self {
            Self::Encoded { height, .. }
            | Self::EncodedFloat { height, .. }
            | Self::Linear { height, .. } => *height,
        }
    }

    fn is_linear(&self) -> bool {
        matches!(self, Self::Linear { .. })
    }

    fn clear_rect(&mut self, rect: [u32; 4], bg: ColorRgba) {
        let [x0, y0, x1, y1] = rect;
        match self {
            Self::Encoded { width, pixels, .. } => {
                let w = *width as usize;
                let bg8 = bg.to_rgba8();
                for y in y0..y1 {
                    let row = y as usize * w;
                    for x in x0..x1 {
                        let idx = (row + x as usize) * 4;
                        pixels[idx..idx + 4].copy_from_slice(&bg8);
                    }
                }
            }
            Self::EncodedFloat { width, pixels, .. } => {
                let w = *width as usize;
                let c = bg.0;
                for y in y0..y1 {
                    let row = y as usize * w;
                    for x in x0..x1 {
                        pixels[row + x as usize] = c;
                    }
                }
            }
            Self::Linear { width, pixels, .. } => {
                let w = *width as usize;
                let lin = encoded_straight_to_linear_premul(bg.0.map(f64::from));
                for y in y0..y1 {
                    let row = y as usize * w;
                    for x in x0..x1 {
                        pixels[row + x as usize] = lin;
                    }
                }
            }
        }
    }

    #[inline]
    fn blend_encoded_straight(&mut self, x: u32, y: u32, src: [f64; 4]) {
        if src[3] <= 0.0 {
            return;
        }
        match self {
            Self::Encoded { width, pixels, .. } => {
                let idx = (y as usize * *width as usize + x as usize) * 4;
                let dst = rgba8_to_f64([
                    pixels[idx],
                    pixels[idx + 1],
                    pixels[idx + 2],
                    pixels[idx + 3],
                ]);
                let out = source_over_encoded(src, dst);
                pixels[idx..idx + 4].copy_from_slice(&f64_to_rgba8(out));
            }
            Self::EncodedFloat { width, pixels, .. } => {
                let idx = y as usize * *width as usize + x as usize;
                let dst = pixels[idx].map(f64::from);
                let out = source_over_encoded(src, dst);
                pixels[idx] = out.map(|v| v as f32);
            }
            Self::Linear { width, pixels, .. } => {
                let idx = y as usize * *width as usize + x as usize;
                let lin = encoded_straight_to_linear_premul(src);
                pixels[idx] = source_over_linear(lin, pixels[idx]);
            }
        }
    }

    fn read_encoded_straight(&self, x: u32, y: u32) -> [f64; 4] {
        match self {
            Self::Encoded { width, pixels, .. } => {
                let idx = (y as usize * *width as usize + x as usize) * 4;
                rgba8_to_f64([
                    pixels[idx],
                    pixels[idx + 1],
                    pixels[idx + 2],
                    pixels[idx + 3],
                ])
            }
            Self::EncodedFloat { width, pixels, .. } => {
                pixels[y as usize * *width as usize + x as usize].map(f64::from)
            }
            Self::Linear { width, pixels, .. } => {
                linear_premul_to_encoded_straight(pixels[y as usize * *width as usize + x as usize])
            }
        }
    }

    fn write_encoded_straight(&mut self, x: u32, y: u32, src: [f64; 4]) {
        let src = src.map(|c| c.clamp(0.0, 1.0));
        match self {
            Self::Encoded { width, pixels, .. } => {
                let idx = (y as usize * *width as usize + x as usize) * 4;
                pixels[idx..idx + 4].copy_from_slice(&f64_to_rgba8(src));
            }
            Self::EncodedFloat { width, pixels, .. } => {
                pixels[y as usize * *width as usize + x as usize] = src.map(|v| v as f32);
            }
            Self::Linear { width, pixels, .. } => {
                pixels[y as usize * *width as usize + x as usize] =
                    encoded_straight_to_linear_premul(src);
            }
        }
    }

    /// Composites a premultiplied encoded sRGB colour over `(x, y)`, its
    /// light adding where it is brighter than its opacity, as premultiplied
    /// blending adds it.
    fn blend_encoded_premul(&mut self, x: u32, y: u32, src: [f32; 4]) {
        let src = src.map(|c| f64::from(c).clamp(0.0, 1.0));
        if src.iter().all(|c| *c <= 0.0) {
            return;
        }
        if self.is_linear() {
            if src[3] <= 0.0 {
                return;
            }
            let straight = [0, 1, 2].map(|i| (src[i] / src[3]).clamp(0.0, 1.0));
            let lin =
                encoded_straight_to_linear_premul([straight[0], straight[1], straight[2], src[3]]);
            self.blend_linear_premul(x, y, lin);
            return;
        }
        let dst = self.read_encoded_straight(x, y);
        let out_alpha = src[3] + dst[3] * (1.0 - src[3]);
        if out_alpha <= 0.0 {
            return;
        }
        let out: [f64; 3] =
            std::array::from_fn(|i| (src[i] + dst[i] * dst[3] * (1.0 - src[3])) / out_alpha);
        self.write_encoded_straight(x, y, [out[0], out[1], out[2], out_alpha]);
    }

    #[inline]
    fn blend_linear_premul(&mut self, x: u32, y: u32, src_lin: [f64; 4]) {
        if src_lin[3] <= 0.0 {
            return;
        }
        match self {
            Self::Linear { width, pixels, .. } => {
                let idx = y as usize * *width as usize + x as usize;
                pixels[idx] = source_over_linear(src_lin, pixels[idx]);
            }
            Self::Encoded { .. } | Self::EncodedFloat { .. } => {
                let straight = linear_premul_to_encoded_straight(src_lin);
                self.blend_encoded_straight(x, y, straight);
            }
        }
    }
}

/// Renders `SceneTree`/`EvaluatedScene` to RGBA8 with isolated nested `Group` opacity layers and
/// `TileCache` subtree caching.
/// Reuses untouched pixels outside `ctx.damage` when `state` matches `viewport` and `color_mode`.
pub fn render_tree_cpu(
    tree: &SceneTree,
    eval_ctx: &FrameEvalContext,
    evaluated: &EvaluatedScene,
    state: &mut CpuTargetState,
    ctx: &mut CpuRenderContext<'_>,
) -> anyhow::Result<(Vec<u8>, FramePassTimings)> {
    let [width, height] = ctx.viewport;
    ensure!(
        width > 0 && height > 0,
        "viewport dimensions must be positive"
    );
    let pixel_count = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| anyhow::anyhow!("viewport pixel count overflow"))?;
    let byte_len = pixel_count
        .checked_mul(4)
        .ok_or_else(|| anyhow::anyhow!("viewport byte size overflow"))?;

    // Measurement-only pass duration telemetry (`seeddesk-render` is independent
    // of `seeddesk-core` and does not participate in harness clocks).
    #[allow(clippy::disallowed_methods)]
    let frame_start = Instant::now();
    let mut timings = FramePassTimings::default();

    let state_matches = state.width == width
        && state.height == height
        && state.color_mode == ctx.color_mode
        && match ctx.color_mode {
            ColorSpaceMode::EncodedSrgb => state.encoded_rgba8.len() == byte_len,
            ColorSpaceMode::LinearFp16 => state.linear_premul.len() == pixel_count,
        };

    let damage_rects: Vec<[u32; 4]> = if !state_matches || ctx.damage.is_empty() {
        vec![[0, 0, width, height]]
    } else {
        let clamped: Vec<[u32; 4]> = ctx
            .damage
            .iter()
            .filter_map(|r| clamp_rect_u32(*r, width, height))
            .collect();
        if clamped.is_empty() {
            vec![[0, 0, width, height]]
        } else {
            // Rounding outward can make rectangles that were apart overlap;
            // every pixel is drawn, blended and colour-transformed once.
            coalesce_pixel_rects(clamped)
        }
    };

    if !state_matches {
        state.width = width;
        state.height = height;
        state.color_mode = ctx.color_mode;
        match ctx.color_mode {
            ColorSpaceMode::EncodedSrgb => {
                state.encoded_rgba8.resize(byte_len, 0);
                state.linear_premul.clear();
            }
            ColorSpaceMode::LinearFp16 => {
                state.linear_premul.resize(pixel_count, [0.0; 4]);
                state.encoded_rgba8.resize(byte_len, 0);
            }
        }
    }

    let mut surface = match ctx.color_mode {
        ColorSpaceMode::EncodedSrgb => CpuSurface::Encoded {
            width,
            height,
            pixels: &mut state.encoded_rgba8,
        },
        ColorSpaceMode::LinearFp16 => CpuSurface::Linear {
            width,
            height,
            pixels: &mut state.linear_premul,
        },
    };

    for &rect in &damage_rects {
        surface.clear_rect(rect, ctx.background);
    }

    let mut draw_ctx = DrawEnv {
        budget: ctx.budget,
        overrides: ctx.overrides,
        frame: crate::effects::FrameInputs::of(
            evaluated.present_time_ns,
            Some(eval_ctx),
            ctx.overrides.reduce_motion,
        ),
        atlas: ctx.atlas,
        tile_cache: ctx.tile_cache,
        external_surfaces: ctx.external_surfaces,
        scale_percent: ctx.scale_percent,
        color_mode: ctx.color_mode,
        timings: &mut timings,
        viewport: ctx.viewport,
        pass3d: ctx.pass3d,
        ping_pong: &mut state.ping_pong,
        wave_sims: &mut state.wave_sims,
        optics_cache: &mut state.optics_cache,
        render_target_key: ctx.render_target_key,
        wave_plan: ctx.wave_plan,
        wave_plan_applied: false,
        groups: evaluated
            .groups
            .iter()
            .map(|g| (g.id, (g, isolates(g, &evaluated.nodes))))
            .collect(),
        leaf_groups: leaf_group_fingerprints(evaluated),
    };

    if let Some(root) = tree.root() {
        let mut eval_by_id: BTreeMap<NodeId, Vec<&EvaluatedNode>> = BTreeMap::new();
        for node in &evaluated.nodes {
            eval_by_id.entry(node.id).or_default().push(node);
        }
        let mut eval_cursor: BTreeMap<NodeId, usize> = BTreeMap::new();
        render_tree_node(
            tree,
            root,
            &eval_by_id,
            &mut eval_cursor,
            1.0,
            &damage_rects,
            [0, 0],
            &mut surface,
            &mut draw_ctx,
        )?;
    }

    if ctx.color_mode == ColorSpaceMode::LinearFp16 {
        #[allow(clippy::disallowed_methods)]
        let color_start = Instant::now();
        for &rect in &damage_rects {
            let [x0, y0, x1, y1] = rect;
            for y in y0..y1 {
                let row = y as usize * width as usize;
                for x in x0..x1 {
                    let idx = row + x as usize;
                    let encoded = ctx
                        .output_transform
                        .encode_linear_premul(state.linear_premul[idx]);
                    let out = f64_to_rgba8(encoded);
                    let byte_idx = idx * 4;
                    state.encoded_rgba8[byte_idx..byte_idx + 4].copy_from_slice(&out);
                }
            }
        }
        #[allow(clippy::disallowed_methods)]
        {
            timings.color_transform_us = timings
                .color_transform_us
                .saturating_add(color_start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64);
        }
    } else if !ctx.output_transform.is_identity_srgb() {
        #[allow(clippy::disallowed_methods)]
        let color_start = Instant::now();
        for &rect in &damage_rects {
            let [x0, y0, x1, y1] = rect;
            for y in y0..y1 {
                let row = y as usize * width as usize;
                for x in x0..x1 {
                    let byte_idx = (row + x as usize) * 4;
                    let srgb = rgba8_to_f64([
                        state.encoded_rgba8[byte_idx],
                        state.encoded_rgba8[byte_idx + 1],
                        state.encoded_rgba8[byte_idx + 2],
                        state.encoded_rgba8[byte_idx + 3],
                    ]);
                    let lin = encoded_straight_to_linear_premul(srgb);
                    let encoded = ctx.output_transform.encode_linear_premul(lin);
                    state.encoded_rgba8[byte_idx..byte_idx + 4]
                        .copy_from_slice(&f64_to_rgba8(encoded));
                }
            }
        }
        #[allow(clippy::disallowed_methods)]
        {
            timings.color_transform_us = timings
                .color_transform_us
                .saturating_add(color_start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64);
        }
    }

    #[allow(clippy::disallowed_methods)]
    {
        timings.total_us = frame_start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
    }

    Ok((state.encoded_rgba8.clone(), timings))
}

struct DrawEnv<'a> {
    budget: QualityBudget,
    overrides: AccessibilityOverrides,
    frame: crate::effects::FrameInputs,
    atlas: &'a mut TextureAtlas,
    tile_cache: &'a mut TileCache,
    external_surfaces: &'a BTreeMap<SurfaceId, ExternalSurfaceBuffer>,
    scale_percent: u16,
    color_mode: ColorSpaceMode,
    timings: &'a mut FramePassTimings,
    viewport: [u32; 2],
    pass3d: Pass3dFrame<'a>,
    ping_pong: &'a mut PingPongPool<Vec<u8>>,
    wave_sims: &'a mut BTreeMap<u64, crate::wave_field::WaveSim>,
    optics_cache: &'a mut crate::optics::OpticsCache,
    render_target_key: u64,
    wave_plan: Option<&'a crate::wave_field::WaveUpdatePlan>,
    wave_plan_applied: bool,
    /// The scene's translucent groups by node, with whether they draw as
    /// one layer (`group_layers::isolates`).
    groups: BTreeMap<NodeId, (&'a EvaluatedGroup, bool)>,
    /// For every leaf inside a translucent group, a fingerprint of those
    /// groups: their ids, opacities and whether they draw as one layer. A
    /// picture tile drawn inside a layer differs from one drawn straight.
    leaf_groups: BTreeMap<NodeId, u64>,
}

#[allow(clippy::too_many_arguments)]
fn render_tree_node(
    tree: &SceneTree,
    node_id: NodeId,
    eval_by_id: &BTreeMap<NodeId, Vec<&EvaluatedNode>>,
    eval_cursor: &mut BTreeMap<NodeId, usize>,
    opacity_divisor: f32,
    damage_rects: &[[u32; 4]],
    surface_origin: [i32; 2],
    surface: &mut CpuSurface<'_>,
    env: &mut DrawEnv<'_>,
) -> anyhow::Result<()> {
    let Some(scene_node) = tree.node(node_id) else {
        return Ok(());
    };
    if !scene_node.visible {
        return Ok(());
    }

    match &scene_node.kind {
        NodeKind::Group {
            tile_cache,
            children,
            ..
        } => {
            let leaves = collect_subtree_evaluated_leaves(tree, node_id, eval_by_id, eval_cursor);
            if leaves.is_empty() {
                return Ok(());
            }

            // The evaluation records the group's opacity this frame, its
            // animation included; every tier isolates the same groups.
            let group = env.groups.get(&node_id).copied();
            let effective_group_opacity = group.map_or(1.0, |(g, _)| g.opacity);
            if effective_group_opacity <= 0.0 {
                advance_subtree_cursors(&leaves, eval_cursor);
                return Ok(());
            }

            // ExternalSurface pixels change without node invalidation, so exclude from tile cache.
            let contains_backdrop_dependent = leaves.iter().any(|n| match &n.kind {
                NodeKind::BackdropBlur { .. }
                | NodeKind::MaterialPass { .. }
                | NodeKind::WaveField { .. }
                | NodeKind::Optics { .. }
                | NodeKind::ExternalSurface { .. } => true,
                NodeKind::Mesh3D { lights, .. } => pass3d::has_pointer_light(lights),
                _ => false,
            });

            let wants_tile_cache = env.budget.tile_cache_enabled
                && !contains_backdrop_dependent
                && effective_group_opacity >= 1.0 - 1e-6
                && match tile_cache {
                    TileCacheHint::Cache => true,
                    TileCacheHint::Auto => leaves.len() >= 2,
                    TileCacheHint::Dynamic => false,
                };

            if wants_tile_cache {
                if let Some(tile_bounds) =
                    subtree_world_bounds(&leaves, surface_origin, surface.width(), surface.height())
                {
                    let [tx0, ty0, tx1, ty1] = tile_bounds;
                    let tw = tx1 - tx0;
                    let th = ty1 - ty0;
                    if tw > 0
                        && th > 0
                        && (tw as usize).saturating_mul(th as usize).saturating_mul(16)
                            <= env.tile_cache.stats().max_bytes
                    {
                        let fp = compute_subtree_fingerprint(
                            &leaves,
                            opacity_divisor,
                            &env.leaf_groups,
                            env.budget,
                            env.overrides,
                        );
                        let key = TileKey {
                            node_id,
                            content_fingerprint: fp,
                            scale_percent: env.scale_percent,
                        };
                        let tile_origin = [
                            surface_origin[0] + tx0 as i32,
                            surface_origin[1] + ty0 as i32,
                        ];
                        if let Some(cached) = env
                            .tile_cache
                            .get_placed(key, env.color_mode, tile_origin, [tw, th])
                            .cloned()
                        {
                            advance_subtree_cursors(&leaves, eval_cursor);
                            composite_cached_tile(
                                &cached,
                                1.0,
                                damage_rects,
                                surface_origin,
                                surface,
                            );
                            return Ok(());
                        }

                        let tile_damage = [[0, 0, tw, th]];
                        let tile = match env.color_mode {
                            ColorSpaceMode::EncodedSrgb => {
                                let mut buf = vec![[0.0f32; 4]; tw as usize * th as usize];
                                let mut tile_surface = CpuSurface::EncodedFloat {
                                    width: tw,
                                    height: th,
                                    pixels: &mut buf,
                                };
                                for &child in children {
                                    render_tree_node(
                                        tree,
                                        child,
                                        eval_by_id,
                                        eval_cursor,
                                        opacity_divisor,
                                        &tile_damage,
                                        tile_origin,
                                        &mut tile_surface,
                                        env,
                                    )?;
                                }
                                CachedTile {
                                    origin: tile_origin,
                                    width: tw,
                                    height: th,
                                    color_mode: ColorSpaceMode::EncodedSrgb,
                                    pixels: TilePixels::EncodedStraightF32(buf),
                                }
                            }
                            ColorSpaceMode::LinearFp16 => {
                                let mut buf = vec![[0.0f64; 4]; tw as usize * th as usize];
                                let mut tile_surface = CpuSurface::Linear {
                                    width: tw,
                                    height: th,
                                    pixels: &mut buf,
                                };
                                for &child in children {
                                    render_tree_node(
                                        tree,
                                        child,
                                        eval_by_id,
                                        eval_cursor,
                                        opacity_divisor,
                                        &tile_damage,
                                        tile_origin,
                                        &mut tile_surface,
                                        env,
                                    )?;
                                }
                                let f32_buf: Vec<[f32; 4]> =
                                    buf.into_iter().map(|p| p.map(|v| v as f32)).collect();
                                CachedTile {
                                    origin: tile_origin,
                                    width: tw,
                                    height: th,
                                    color_mode: ColorSpaceMode::LinearFp16,
                                    pixels: TilePixels::LinearPremulF32(f32_buf),
                                }
                            }
                        };
                        composite_cached_tile(&tile, 1.0, damage_rects, surface_origin, surface);
                        env.tile_cache.insert(key, tile);
                        return Ok(());
                    }
                }
            }

            // Leaves draw divided by folded opacity and composite at group/enclosing opacity so
            // each group's opacity applies once.
            if let Some((layer_group, true)) = group {
                if let Some(layer_bounds) =
                    subtree_world_bounds(&leaves, surface_origin, surface.width(), surface.height())
                {
                    let [lx0, ly0, lx1, ly1] = layer_bounds;
                    let lw = lx1 - lx0;
                    let lh = ly1 - ly0;
                    if lw > 0 && lh > 0 {
                        let layer_origin = [
                            surface_origin[0] + lx0 as i32,
                            surface_origin[1] + ly0 as i32,
                        ];
                        let layer_damage = [[0, 0, lw, lh]];
                        let child_divisor = layer_group.effective_opacity;
                        let layer_opacity = within(layer_group.effective_opacity, opacity_divisor);
                        match env.color_mode {
                            ColorSpaceMode::EncodedSrgb => {
                                let mut buf = vec![[0.0f32; 4]; lw as usize * lh as usize];
                                let mut layer_surface = CpuSurface::EncodedFloat {
                                    width: lw,
                                    height: lh,
                                    pixels: &mut buf,
                                };
                                for &child in children {
                                    render_tree_node(
                                        tree,
                                        child,
                                        eval_by_id,
                                        eval_cursor,
                                        child_divisor,
                                        &layer_damage,
                                        layer_origin,
                                        &mut layer_surface,
                                        env,
                                    )?;
                                }
                                let layer_tile = CachedTile {
                                    origin: layer_origin,
                                    width: lw,
                                    height: lh,
                                    color_mode: ColorSpaceMode::EncodedSrgb,
                                    pixels: TilePixels::EncodedStraightF32(buf),
                                };
                                composite_cached_tile(
                                    &layer_tile,
                                    layer_opacity,
                                    damage_rects,
                                    surface_origin,
                                    surface,
                                );
                            }
                            ColorSpaceMode::LinearFp16 => {
                                let mut buf = vec![[0.0f64; 4]; lw as usize * lh as usize];
                                let mut layer_surface = CpuSurface::Linear {
                                    width: lw,
                                    height: lh,
                                    pixels: &mut buf,
                                };
                                for &child in children {
                                    render_tree_node(
                                        tree,
                                        child,
                                        eval_by_id,
                                        eval_cursor,
                                        child_divisor,
                                        &layer_damage,
                                        layer_origin,
                                        &mut layer_surface,
                                        env,
                                    )?;
                                }
                                let f32_buf: Vec<[f32; 4]> =
                                    buf.into_iter().map(|p| p.map(|v| v as f32)).collect();
                                let layer_tile = CachedTile {
                                    origin: layer_origin,
                                    width: lw,
                                    height: lh,
                                    color_mode: ColorSpaceMode::LinearFp16,
                                    pixels: TilePixels::LinearPremulF32(f32_buf),
                                };
                                composite_cached_tile(
                                    &layer_tile,
                                    layer_opacity,
                                    damage_rects,
                                    surface_origin,
                                    surface,
                                );
                            }
                        }
                        return Ok(());
                    }
                }
            }

            for &child in children {
                render_tree_node(
                    tree,
                    child,
                    eval_by_id,
                    eval_cursor,
                    opacity_divisor,
                    damage_rects,
                    surface_origin,
                    surface,
                    env,
                )?;
            }
            Ok(())
        }
        _ => {
            let cursor = eval_cursor.entry(node_id).or_insert(0);
            let Some(node) = eval_by_id.get(&node_id).and_then(|list| list.get(*cursor)) else {
                return Ok(());
            };
            *cursor += 1;
            draw_evaluated_node(
                node,
                opacity_divisor,
                damage_rects,
                surface_origin,
                surface,
                env,
            )
        }
    }
}

fn collect_subtree_evaluated_leaves<'e>(
    tree: &SceneTree,
    root_id: NodeId,
    eval_by_id: &BTreeMap<NodeId, Vec<&'e EvaluatedNode>>,
    eval_cursor: &BTreeMap<NodeId, usize>,
) -> Vec<&'e EvaluatedNode> {
    let mut local_cursor = eval_cursor.clone();
    let mut out = Vec::new();
    collect_leaves_rec(tree, root_id, eval_by_id, &mut local_cursor, &mut out);
    out
}

fn collect_leaves_rec<'e>(
    tree: &SceneTree,
    node_id: NodeId,
    eval_by_id: &BTreeMap<NodeId, Vec<&'e EvaluatedNode>>,
    local_cursor: &mut BTreeMap<NodeId, usize>,
    out: &mut Vec<&'e EvaluatedNode>,
) {
    let Some(scene_node) = tree.node(node_id) else {
        return;
    };
    if !scene_node.visible {
        return;
    }
    match &scene_node.kind {
        NodeKind::Group { children, .. } => {
            for &child in children {
                collect_leaves_rec(tree, child, eval_by_id, local_cursor, out);
            }
        }
        _ => {
            let slot = local_cursor.entry(node_id).or_insert(0);
            if let Some(&eval) = eval_by_id.get(&node_id).and_then(|list| list.get(*slot)) {
                *slot += 1;
                out.push(eval);
            }
        }
    }
}

fn advance_subtree_cursors(leaves: &[&EvaluatedNode], eval_cursor: &mut BTreeMap<NodeId, usize>) {
    for leaf in leaves {
        *eval_cursor.entry(leaf.id).or_insert(0) += 1;
    }
}

fn leaf_group_fingerprints(evaluated: &EvaluatedScene) -> BTreeMap<NodeId, u64> {
    let mut out: BTreeMap<NodeId, u64> = BTreeMap::new();
    for group in &evaluated.groups {
        let isolated = isolates(group, &evaluated.nodes);
        let Some(leaves) = evaluated.nodes.get(group.first..group.end) else {
            continue;
        };
        for leaf in leaves {
            let h = out.entry(leaf.id).or_insert(0xcbf2_9ce4_8422_2325);
            for v in [
                group.id.0,
                u64::from(group.opacity.to_bits()),
                u64::from(group.effective_opacity.to_bits()),
                u64::from(isolated),
            ] {
                for b in v.to_le_bytes() {
                    *h ^= u64::from(b);
                    *h = h.wrapping_mul(0x0000_0100_0000_01b3);
                }
            }
        }
    }
    out
}

/// Computes a picture tile key from its leaves, layer `opacity_divisor`, and `leaf_groups`.
/// Prevents a tile rendered inside an isolated layer from being served unisolated or vice versa.
fn compute_subtree_fingerprint(
    leaves: &[&EvaluatedNode],
    opacity_divisor: f32,
    leaf_groups: &BTreeMap<NodeId, u64>,
    budget: QualityBudget,
    overrides: AccessibilityOverrides,
) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |v: u64| {
        for b in v.to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    mix(leaves.len() as u64);
    mix(u64::from(budget.allow_shadows));
    mix(u64::from(budget.allow_backdrop_blur));
    mix(u64::from(budget.allow_mesh_lighting));
    mix(budget.max_lights as u64);
    mix(u64::from(overrides.high_contrast));
    mix(u64::from(overrides.reduce_motion));
    mix(u64::from(overrides.screen_effects_off));
    mix(u64::from(overrides.protected_wallpaper));
    mix(u64::from(opacity_divisor.to_bits()));
    for leaf in leaves {
        mix(leaf.id.0);
        mix(leaf.content_fingerprint);
        mix(leaf_groups.get(&leaf.id).copied().unwrap_or(0));
    }
    h
}

fn subtree_world_bounds(
    leaves: &[&EvaluatedNode],
    surface_origin: [i32; 2],
    surface_w: u32,
    surface_h: u32,
) -> Option<[u32; 4]> {
    let viewport = RectF::new(
        surface_origin[0] as f32,
        surface_origin[1] as f32,
        surface_w as f32,
        surface_h as f32,
    );
    let mut union = RectF::EMPTY;
    for leaf in leaves {
        if let Some(vb) = seeddesk_scene::visual_bounds(leaf, viewport) {
            union = union.union(vb);
        }
    }
    if union.is_empty() {
        return None;
    }
    let local = union.translate(-surface_origin[0] as f32, -surface_origin[1] as f32);
    clamp_rect_u32(local, surface_w, surface_h)
}

fn composite_cached_tile(
    tile: &CachedTile,
    opacity: f32,
    damage_rects: &[[u32; 4]],
    surface_origin: [i32; 2],
    surface: &mut CpuSurface<'_>,
) {
    if opacity <= 0.0 || tile.width == 0 || tile.height == 0 {
        return;
    }
    let op = f64::from(opacity.clamp(0.0, 1.0));
    let dx0 = tile.origin[0] - surface_origin[0];
    let dy0 = tile.origin[1] - surface_origin[1];
    let tile_rect = RectF::new(
        dx0 as f32,
        dy0 as f32,
        tile.width as f32,
        tile.height as f32,
    );
    let Some(clamped) = clamp_rect_u32(tile_rect, surface.width(), surface.height()) else {
        return;
    };

    for &dmg in damage_rects {
        let Some([x0, y0, x1, y1]) = intersect_u32(clamped, dmg) else {
            continue;
        };
        for y in y0..y1 {
            let ty = (y as i32 - dy0) as u32;
            let trow = ty as usize * tile.width as usize;
            for x in x0..x1 {
                let tx = (x as i32 - dx0) as u32;
                let tidx = trow + tx as usize;
                match &tile.pixels {
                    TilePixels::Rgba8 {
                        pixels,
                        premultiplied,
                    } => {
                        let bi = tidx * 4;
                        let mut c = rgba8_to_f64([
                            pixels[bi],
                            pixels[bi + 1],
                            pixels[bi + 2],
                            pixels[bi + 3],
                        ]);
                        if *premultiplied {
                            c = unpremultiply(c);
                        }
                        c[3] *= op;
                        surface.blend_encoded_straight(x, y, c);
                    }
                    TilePixels::EncodedStraightF32(pixels) => {
                        let mut c = pixels[tidx].map(f64::from);
                        c[3] *= op;
                        surface.blend_encoded_straight(x, y, c);
                    }
                    TilePixels::LinearPremulF32(pixels) => {
                        let c = pixels[tidx].map(|v| f64::from(v) * op);
                        surface.blend_linear_premul(x, y, c);
                    }
                }
            }
        }
    }
}

fn draw_evaluated_node(
    node: &EvaluatedNode,
    opacity_divisor: f32,
    damage_rects: &[[u32; 4]],
    surface_origin: [i32; 2],
    surface: &mut CpuSurface<'_>,
    env: &mut DrawEnv<'_>,
) -> anyhow::Result<()> {
    if env.overrides.strips_node(&node.kind) {
        return Ok(());
    }
    let effective_opacity = within(node.effective_opacity, opacity_divisor);
    if effective_opacity <= 0.0 {
        return Ok(());
    }

    #[allow(clippy::disallowed_methods)]
    let started = Instant::now();

    match &node.kind {
        NodeKind::Group { .. } | NodeKind::ControlAnchorNode { .. } => {}
        NodeKind::SdfBox {
            bounds,
            corners,
            fill,
            border_width,
            border_color,
            shadow,
        } => {
            let shadow = if env.budget.allow_shadows {
                *shadow
            } else {
                None
            };
            draw_sdf_box_cpu(
                *bounds,
                *corners,
                *fill,
                *border_width,
                *border_color,
                shadow,
                node.world_transform,
                node.clip,
                effective_opacity,
                damage_rects,
                surface_origin,
                surface,
            );
            #[allow(clippy::disallowed_methods)]
            {
                env.timings.shell_us = env
                    .timings
                    .shell_us
                    .saturating_add(started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64);
            }
        }
        NodeKind::GlyphRun {
            origin,
            color,
            font_id,
            font_size_px,
            glyphs,
            ..
        } => {
            draw_glyph_run_cpu(
                *origin,
                *color,
                *font_id,
                *font_size_px,
                glyphs,
                node.world_transform,
                node.clip,
                effective_opacity,
                damage_rects,
                surface_origin,
                surface,
                env.atlas,
                env.scale_percent,
            );
            #[allow(clippy::disallowed_methods)]
            {
                env.timings.shell_us = env
                    .timings
                    .shell_us
                    .saturating_add(started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64);
            }
        }
        NodeKind::Image {
            bounds,
            source_rect,
            resource_id,
            tint,
            sampling,
        } => {
            if let Some(region) = env.atlas.get_image(*resource_id) {
                let src_x = region.x + (source_rect.x.max(0.0).floor() as u32).min(region.width);
                let src_y = region.y + (source_rect.y.max(0.0).floor() as u32).min(region.height);
                let src_w = if source_rect.width > 0.0 {
                    (source_rect.width.round() as u32)
                        .min(region.width.saturating_sub(src_x - region.x))
                } else {
                    region.width
                };
                let src_h = if source_rect.height > 0.0 {
                    (source_rect.height.round() as u32)
                        .min(region.height.saturating_sub(src_y - region.y))
                } else {
                    region.height
                };
                if src_w > 0 && src_h > 0 {
                    let dst_world = node.world_transform.transform_rect_aabb(*bounds);
                    let premultiplied = env.atlas.image_is_premultiplied(*resource_id);
                    draw_atlas_quad_cpu(
                        dst_world,
                        region.page,
                        [src_x, src_y, src_w, src_h],
                        *tint,
                        *sampling,
                        premultiplied,
                        node.clip,
                        effective_opacity,
                        damage_rects,
                        surface_origin,
                        surface,
                        env.atlas,
                    );
                }
            }
            #[allow(clippy::disallowed_methods)]
            {
                env.timings.shell_us = env
                    .timings
                    .shell_us
                    .saturating_add(started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64);
            }
        }
        NodeKind::VectorPath {
            commands,
            fill,
            stroke,
            fill_rule,
            ..
        } => {
            let mut stats = crate::vector::VectorCacheStats::default();
            match crate::vector::cache_scene_vector(
                env.atlas,
                commands,
                *fill,
                *stroke,
                *fill_rule,
                env.scale_percent,
                &mut stats,
            ) {
                Ok((cached, local)) => {
                    let region = cached.region;
                    let dst_world = node.world_transform.transform_rect_aabb(local);
                    draw_atlas_quad_cpu(
                        dst_world,
                        region.page,
                        [region.x, region.y, region.width, region.height],
                        ColorRgba::WHITE,
                        ImageSampling::ExactBox,
                        true,
                        node.clip,
                        effective_opacity,
                        damage_rects,
                        surface_origin,
                        surface,
                        env.atlas,
                    );
                }
                Err(error) => {
                    tracing::debug!(error = %error, "vector path skipped");
                }
            }
            #[allow(clippy::disallowed_methods)]
            {
                env.timings.shell_us = env
                    .timings
                    .shell_us
                    .saturating_add(started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64);
            }
        }
        NodeKind::SolidRuns { runs, .. } => {
            for run in runs {
                draw_sdf_box_cpu(
                    run.rect,
                    [CornerSpec::Square; 4],
                    BoxFill::Solid(run.straight_color()),
                    0.0,
                    ColorRgba::TRANSPARENT,
                    None,
                    node.world_transform,
                    node.clip,
                    effective_opacity,
                    damage_rects,
                    surface_origin,
                    surface,
                );
            }
            #[allow(clippy::disallowed_methods)]
            {
                env.timings.shell_us = env
                    .timings
                    .shell_us
                    .saturating_add(started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64);
            }
        }
        NodeKind::BackdropBlur {
            bounds,
            corners,
            blur_radius,
            tint,
        } => {
            if env.budget.allow_backdrop_blur {
                draw_backdrop_blur_cpu(
                    *bounds,
                    *corners,
                    *blur_radius,
                    *tint,
                    env.budget.blur_downsample.max(1),
                    node.world_transform,
                    node.clip,
                    effective_opacity,
                    damage_rects,
                    surface_origin,
                    surface,
                );
            }
            #[allow(clippy::disallowed_methods)]
            {
                env.timings.backdrop_blur_us = env
                    .timings
                    .backdrop_blur_us
                    .saturating_add(started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64);
            }
        }
        NodeKind::ExternalSurface {
            bounds,
            surface_id,
            source_rect,
            ..
        } => {
            if let Some(ext) = env.external_surfaces.get(surface_id) {
                let dst_world = node.world_transform.transform_rect_aabb(*bounds);
                draw_external_surface_cpu(
                    dst_world,
                    ext,
                    *source_rect,
                    node.clip,
                    effective_opacity,
                    damage_rects,
                    surface_origin,
                    surface,
                );
            }
            #[allow(clippy::disallowed_methods)]
            {
                env.timings.windows_us = env
                    .timings
                    .windows_us
                    .saturating_add(started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64);
            }
        }
        NodeKind::Mesh3D {
            vertices,
            indices,
            material,
            ..
        } if crate::effects::builtin_of(&node.kind).is_some() => {
            draw_deform_cpu(
                vertices,
                indices,
                material,
                node.world_transform,
                node.clip,
                effective_opacity,
                damage_rects,
                surface_origin,
                surface,
                env,
            );
            #[allow(clippy::disallowed_methods)]
            {
                env.timings.window_effect_us = env
                    .timings
                    .window_effect_us
                    .saturating_add(started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64);
            }
        }
        NodeKind::Mesh3D {
            vertices,
            indices,
            material,
            lights,
            ..
        } => {
            draw_mesh3d_cpu(
                node,
                vertices,
                indices,
                material,
                lights,
                effective_opacity,
                damage_rects,
                surface_origin,
                surface,
                env,
            );
            #[allow(clippy::disallowed_methods)]
            {
                env.timings.shell_us = env
                    .timings
                    .shell_us
                    .saturating_add(started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64);
            }
        }
        NodeKind::MaterialPass {
            bounds,
            shader_id,
            uniforms,
            inputs,
            ..
        } if crate::effects::builtin_of(&node.kind).is_some() => {
            let (effect, still) = crate::effects::BuiltinEffect::from_shader_id(*shader_id)
                .expect("builtin_of found it");
            draw_builtin_pass_cpu(
                BuiltinPass {
                    effect,
                    still,
                    ground: crate::effects::ground_only(*shader_id),
                    bounds: *bounds,
                    uniforms,
                    surface: crate::effects::surface_input(inputs),
                    world_transform: node.world_transform,
                    clip: node.clip,
                    opacity: effective_opacity,
                },
                damage_rects,
                surface_origin,
                surface,
                env,
            );
            #[allow(clippy::disallowed_methods)]
            let elapsed = started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
            let slot = match effect.family() {
                crate::effects::EffectFamily::Screen => &mut env.timings.screen_effect_us,
                crate::effects::EffectFamily::Background => &mut env.timings.living_background_us,
                crate::effects::EffectFamily::Particles => &mut env.timings.particles_us,
                crate::effects::EffectFamily::Window | crate::effects::EffectFamily::Deform => {
                    &mut env.timings.window_effect_us
                }
            };
            *slot = slot.saturating_add(elapsed);
        }
        NodeKind::MaterialPass { .. } => {
            if let Some(plan) =
                pass3d::plan_custom_pass(node, env.pass3d.registry, env.budget, env.viewport)
            {
                draw_custom_pass_cpu(
                    &plan,
                    node.clip,
                    effective_opacity,
                    damage_rects,
                    surface_origin,
                    surface,
                    env,
                );
                #[allow(clippy::disallowed_methods)]
                {
                    env.timings.screen_effect_us = env.timings.screen_effect_us.saturating_add(
                        started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64,
                    );
                }
            }
        }
        NodeKind::WaveField { .. } => {
            draw_wave_field_cpu(
                node,
                effective_opacity,
                damage_rects,
                surface_origin,
                surface,
                env,
            );
            #[allow(clippy::disallowed_methods)]
            {
                env.timings.living_background_us = env
                    .timings
                    .living_background_us
                    .saturating_add(started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64);
            }
        }
        NodeKind::Optics { .. } => {
            draw_optics_cpu(
                node,
                effective_opacity,
                damage_rects,
                surface_origin,
                surface,
                env,
            );
            #[allow(clippy::disallowed_methods)]
            {
                env.timings.living_background_us = env
                    .timings
                    .living_background_us
                    .saturating_add(started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64);
            }
        }
        NodeKind::ContourChart { .. } => {
            if crate::contour_chart::contour_chart_allowed(env.overrides) {
                draw_contour_chart_cpu(
                    node,
                    effective_opacity,
                    damage_rects,
                    surface_origin,
                    surface,
                    env,
                );
            }
            #[allow(clippy::disallowed_methods)]
            {
                env.timings.living_background_us = env
                    .timings
                    .living_background_us
                    .saturating_add(started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64);
            }
        }
        NodeKind::MagneticField { .. } => {
            if crate::magnetic_field::magnetic_field_allowed(env.overrides) {
                draw_magnetic_field_cpu(
                    node,
                    effective_opacity,
                    damage_rects,
                    surface_origin,
                    surface,
                    env,
                );
            }
            #[allow(clippy::disallowed_methods)]
            {
                env.timings.living_background_us = env
                    .timings
                    .living_background_us
                    .saturating_add(started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64);
            }
        }
    }

    Ok(())
}

/// Draws one [`NodeKind::Optics`] node on Tier 0 CPU by rasterizing its beams
/// into a per-damage `RGBA8` buffer and compositing straight-alpha onto `surface`.
fn draw_optics_cpu(
    node: &EvaluatedNode,
    effective_opacity: f32,
    damage_rects: &[[u32; 4]],
    surface_origin: [i32; 2],
    surface: &mut CpuSurface<'_>,
    env: &mut DrawEnv<'_>,
) {
    if !crate::optics::optics_allowed(env.overrides) {
        return;
    }
    let Some(active) = crate::optics::active_from_node(node, env.viewport, effective_opacity)
    else {
        return;
    };
    let geom = env.optics_cache.get_or_build(&active);
    if geom.is_empty() {
        return;
    }

    let origin = [surface_origin[0] as f32, surface_origin[1] as f32];
    let clip_rect = RectF::new(
        active.clip[0],
        active.clip[1],
        active.clip[2] - active.clip[0],
        active.clip[3] - active.clip[1],
    );
    let Some(clamped) = clamp_rect_u32(
        clip_rect.translate(-origin[0], -origin[1]),
        surface.width(),
        surface.height(),
    ) else {
        return;
    };
    let regions: Vec<[u32; 4]> = damage_rects
        .iter()
        .filter_map(|dmg| intersect_u32(clamped, *dmg))
        .collect();
    if regions.is_empty() {
        return;
    }

    let opacity = f64::from(active.opacity);
    for region in regions {
        let [x0, y0, x1, y1] = region;
        let rw = (x1 - x0) as usize;
        let pixels =
            crate::optics::rasterize_region_cpu(&geom, active.clip, region, surface_origin);
        for y in y0..y1 {
            let row = (y - y0) as usize * rw;
            for x in x0..x1 {
                let px = pixels[row + (x - x0) as usize];
                if px[3] == 0 {
                    continue;
                }
                let a = f64::from(px[3]) / 255.0;
                let inv_a = 1.0 / a;
                let straight = [
                    (f64::from(px[0]) / 255.0 * inv_a).clamp(0.0, 1.0),
                    (f64::from(px[1]) / 255.0 * inv_a).clamp(0.0, 1.0),
                    (f64::from(px[2]) / 255.0 * inv_a).clamp(0.0, 1.0),
                    (a * opacity).clamp(0.0, 1.0),
                ];
                surface.blend_encoded_straight(x, y, straight);
            }
        }
    }
}

/// Steps (once per frame) and shades one [`NodeKind::WaveField`] on Tier 0 CPU.
fn draw_wave_field_cpu(
    node: &EvaluatedNode,
    effective_opacity: f32,
    damage_rects: &[[u32; 4]],
    surface_origin: [i32; 2],
    surface: &mut CpuSurface<'_>,
    env: &mut DrawEnv<'_>,
) {
    let Some(plan) = env.wave_plan else {
        return;
    };
    if node.id != plan.node_id {
        return;
    }
    let Some(active) = crate::wave_field::active_from_node(node, env.viewport, effective_opacity)
    else {
        return;
    };
    let sim = if let Some(existing) = env.wave_sims.get_mut(&env.render_target_key) {
        if !env.wave_plan_applied {
            existing.apply_plan(plan, &active);
            env.wave_plan_applied = true;
        }
        existing
    } else {
        env.wave_plan_applied = true;
        env.wave_sims
            .entry(env.render_target_key)
            .or_insert_with(|| crate::wave_field::WaveSim::new(plan.sim_size, &plan.wall_cells))
    };

    let origin = [surface_origin[0] as f32, surface_origin[1] as f32];
    let mut drawn = active.world_rect;
    if let Some(c) = node.clip {
        let Some(inter) = drawn.intersect(c) else {
            return;
        };
        drawn = inter;
    }
    let Some(clamped) = clamp_rect_u32(
        drawn.translate(-origin[0], -origin[1]),
        surface.width(),
        surface.height(),
    ) else {
        return;
    };
    let regions: Vec<[u32; 4]> = damage_rects
        .iter()
        .filter_map(|dmg| intersect_u32(clamped, *dmg))
        .collect();
    if regions.is_empty() {
        return;
    }

    let uniform = crate::wave_field::display_uniform(
        env.viewport,
        false,
        &active,
        plan.sim_size,
        plan.fraction,
    );
    let in_clip = |x: u32, y: u32| {
        node.clip
            .is_none_or(|c| c.contains(origin[0] + x as f32 + 0.5, origin[1] + y as f32 + 0.5))
    };
    for [x0, y0, x1, y1] in regions {
        for y in y0..y1 {
            let py = origin[1] + y as f32 + 0.5;
            for x in x0..x1 {
                if !in_clip(x, y) {
                    continue;
                }
                let px = origin[0] + x as f32 + 0.5;
                let rgba = sim.shade_pixel(&uniform, px, py);
                surface.blend_encoded_straight(x, y, rgba.map(f64::from));
            }
        }
    }
}

/// Shades one [`NodeKind::ContourChart`] at native pixel resolution on Tier 0 CPU.
fn draw_contour_chart_cpu(
    node: &EvaluatedNode,
    effective_opacity: f32,
    damage_rects: &[[u32; 4]],
    surface_origin: [i32; 2],
    surface: &mut CpuSurface<'_>,
    env: &DrawEnv<'_>,
) {
    let Some(active) =
        crate::contour_chart::active_from_node(node, env.viewport, effective_opacity)
    else {
        return;
    };
    let origin = [surface_origin[0] as f32, surface_origin[1] as f32];
    let mut drawn = active.world_rect;
    if let Some(c) = node.clip {
        let Some(inter) = drawn.intersect(c) else {
            return;
        };
        drawn = inter;
    }
    let Some(clamped) = clamp_rect_u32(
        drawn.translate(-origin[0], -origin[1]),
        surface.width(),
        surface.height(),
    ) else {
        return;
    };
    let regions: Vec<[u32; 4]> = damage_rects
        .iter()
        .filter_map(|dmg| intersect_u32(clamped, *dmg))
        .collect();
    if regions.is_empty() {
        return;
    }
    let uniform = crate::contour_chart::chart_uniform(env.viewport, false, &active);
    let in_clip = |x: u32, y: u32| {
        node.clip
            .is_none_or(|c| c.contains(origin[0] + x as f32 + 0.5, origin[1] + y as f32 + 0.5))
    };
    for [x0, y0, x1, y1] in regions {
        for y in y0..y1 {
            let py = origin[1] + y as f32 + 0.5;
            for x in x0..x1 {
                if !in_clip(x, y) {
                    continue;
                }
                let px = origin[0] + x as f32 + 0.5;
                let rgba = crate::contour_chart::shade_pixel(&uniform, px, py);
                surface.blend_encoded_straight(x, y, rgba.map(f64::from));
            }
        }
    }
}

/// Shades one [`NodeKind::MagneticField`] (iron filings + glowing flux ribbons) on Tier 0 CPU.
fn draw_magnetic_field_cpu(
    node: &EvaluatedNode,
    effective_opacity: f32,
    damage_rects: &[[u32; 4]],
    surface_origin: [i32; 2],
    surface: &mut CpuSurface<'_>,
    env: &DrawEnv<'_>,
) {
    let Some(active) =
        crate::magnetic_field::active_from_node(node, env.viewport, effective_opacity)
    else {
        return;
    };
    let origin = [surface_origin[0] as f32, surface_origin[1] as f32];
    let mut drawn = active.world_rect;
    if let Some(c) = node.clip {
        let Some(inter) = drawn.intersect(c) else {
            return;
        };
        drawn = inter;
    }
    let Some(clamped) = clamp_rect_u32(
        drawn.translate(-origin[0], -origin[1]),
        surface.width(),
        surface.height(),
    ) else {
        return;
    };
    let regions: Vec<[u32; 4]> = damage_rects
        .iter()
        .filter_map(|dmg| intersect_u32(clamped, *dmg))
        .collect();
    if regions.is_empty() {
        return;
    }

    let filings_u = crate::magnetic_field::filings_uniform(env.viewport, false, &active);
    let in_clip = |px: f32, py: f32| {
        px >= filings_u.clip[0]
            && py >= filings_u.clip[1]
            && px < filings_u.clip[2]
            && py < filings_u.clip[3]
            && px >= filings_u.rect[0]
            && py >= filings_u.rect[1]
            && px < filings_u.rect[2]
            && py < filings_u.rect[3]
    };

    for &[x0, y0, x1, y1] in &regions {
        for y in y0..y1 {
            let py = origin[1] + y as f32 + 0.5;
            for x in x0..x1 {
                let px = origin[0] + x as f32 + 0.5;
                if !in_clip(px, py) {
                    continue;
                }
                let rgba = crate::magnetic_field::shade_filings_pixel(&filings_u, px, py);
                surface.blend_encoded_straight(x, y, rgba.map(f64::from));
            }
        }
    }

    let vertices = crate::magnetic_field::build_flux_ribbons(&active);
    if vertices.is_empty() {
        return;
    }
    let flux_u = crate::magnetic_field::flux_uniform(env.viewport, false, &active);
    let edge_fn = |a: [f32; 2], b: [f32; 2], px: f32, py: f32| -> f32 {
        (b[0] - a[0]) * (py - a[1]) - (b[1] - a[1]) * (px - a[0])
    };
    let top_left =
        |a: [f32; 2], b: [f32; 2]| -> bool { b[1] < a[1] || (b[1] == a[1] && b[0] > a[0]) };

    for tri in vertices.as_chunks::<3>().0 {
        let v0 = tri[0];
        let mut v1 = tri[1];
        let mut v2 = tri[2];
        let mut area = edge_fn(v0.pos, v1.pos, v2.pos[0], v2.pos[1]);
        if area.abs() < 1e-6 {
            continue;
        }
        if area < 0.0 {
            std::mem::swap(&mut v1, &mut v2);
            area = -area;
        }
        let inv_area = area.recip();
        let min_x = v0.pos[0].min(v1.pos[0]).min(v2.pos[0]);
        let max_x = v0.pos[0].max(v1.pos[0]).max(v2.pos[0]);
        let min_y = v0.pos[1].min(v1.pos[1]).min(v2.pos[1]);
        let max_y = v0.pos[1].max(v1.pos[1]).max(v2.pos[1]);
        let tri_box = RectF::new(
            min_x - origin[0],
            min_y - origin[1],
            (max_x - min_x).max(0.0),
            (max_y - min_y).max(0.0),
        );
        let Some(tri_clamped) = clamp_rect_u32(tri_box, surface.width(), surface.height()) else {
            continue;
        };
        let tl0 = top_left(v1.pos, v2.pos);
        let tl1 = top_left(v2.pos, v0.pos);
        let tl2 = top_left(v0.pos, v1.pos);
        for &region in &regions {
            let Some([x0, y0, x1, y1]) = intersect_u32(tri_clamped, region) else {
                continue;
            };
            for y in y0..y1 {
                let py = origin[1] + y as f32 + 0.5;
                for x in x0..x1 {
                    let px = origin[0] + x as f32 + 0.5;
                    if !in_clip(px, py) {
                        continue;
                    }
                    let e0 = edge_fn(v1.pos, v2.pos, px, py);
                    let e1 = edge_fn(v2.pos, v0.pos, px, py);
                    let e2 = edge_fn(v0.pos, v1.pos, px, py);
                    if (e0 > 0.0 || (e0 == 0.0 && tl0))
                        && (e1 > 0.0 || (e1 == 0.0 && tl1))
                        && (e2 > 0.0 || (e2 == 0.0 && tl2))
                    {
                        let w0 = e0 * inv_area;
                        let w1 = e1 * inv_area;
                        let w2 = e2 * inv_area;
                        let across = v0.uv[0] * w0 + v1.uv[0] * w1 + v2.uv[0] * w2;
                        let energy = v0.uv[1] * w0 + v1.uv[1] * w1 + v2.uv[1] * w2;
                        if let Some(rgba) =
                            crate::magnetic_field::shade_flux_fragment(&flux_u, across, energy)
                        {
                            surface.blend_encoded_straight(x, y, rgba.map(f64::from));
                        }
                    }
                }
            }
        }
    }
}

/// Draws one PBR-lite mesh through [`pass3d::cpu::rasterize_mesh3d`].
#[allow(clippy::too_many_arguments)]
fn draw_mesh3d_cpu(
    node: &EvaluatedNode,
    vertices: &[seeddesk_scene::Vertex3D],
    indices: &[u32],
    material: &seeddesk_scene::MaterialRef,
    lights: &[seeddesk_scene::LightSource],
    effective_opacity: f32,
    damage_rects: &[[u32; 4]],
    surface_origin: [i32; 2],
    surface: &mut CpuSurface<'_>,
    env: &mut DrawEnv<'_>,
) {
    let triangles = pass3d::valid_triangles(indices, vertices.len());
    if triangles.is_empty() {
        return;
    }
    let albedo = material
        .albedo_texture
        .and_then(|id| env.pass3d.resources.get(id));
    let normal = material
        .normal_texture
        .and_then(|id| env.pass3d.resources.get(id));
    let [vw, vh] = env.viewport;
    let clip = match node.clip {
        Some(c) => [
            c.x.max(0.0),
            c.y.max(0.0),
            c.right().min(vw as f32),
            c.bottom().min(vh as f32),
        ],
        None => [0.0, 0.0, vw as f32, vh as f32],
    };
    let shading = pass3d::shading_for(
        env.budget,
        &env.pass3d,
        env.viewport,
        surface.is_linear(),
        effective_opacity,
        clip,
    );
    let uniforms = pass3d::mesh_uniforms(
        node.world_transform,
        material,
        lights,
        albedo.map(|t| [t.width, t.height]),
        normal.map(|t| [t.width, t.height]),
        &shading,
    );
    let raster = pass3d::cpu::MeshRaster {
        vertices,
        indices: &triangles,
        uniforms: &uniforms,
        albedo: albedo.map(|t| t.image()),
        normal: normal.map(|t| t.image()),
    };
    let (sw, sh) = (surface.width(), surface.height());
    let regions: Vec<[i32; 4]> = damage_rects
        .iter()
        .map(|r| {
            [
                r[0].min(sw) as i32 + surface_origin[0],
                r[1].min(sh) as i32 + surface_origin[1],
                r[2].min(sw) as i32 + surface_origin[0],
                r[3].min(sh) as i32 + surface_origin[1],
            ]
        })
        .collect();
    let linear = surface.is_linear();
    pass3d::cpu::rasterize_mesh3d(&raster, &regions, |x, y, color| {
        let sx = x - surface_origin[0];
        let sy = y - surface_origin[1];
        if sx < 0 || sy < 0 || sx as u32 >= sw || sy as u32 >= sh {
            return;
        }
        let c = color.map(f64::from);
        if linear {
            surface.blend_linear_premul(sx as u32, sy as u32, c);
        } else {
            surface.blend_encoded_straight(sx as u32, sy as u32, c);
        }
    });
}

/// The straight encoded sRGB RGBA8 of a CPU surface over `size` pixels of
/// viewport (`origin` at the surface's top left), for a pass reading its
/// backdrop.
fn snapshot_surface(surface: &CpuSurface<'_>, origin: [i32; 2], size: [u32; 2]) -> Vec<u8> {
    let [w, h] = size;
    let mut out = vec![0u8; w as usize * h as usize * 4];
    for y in 0..h {
        for x in 0..w {
            let sx = x as i32 - origin[0];
            let sy = y as i32 - origin[1];
            if sx < 0 || sy < 0 || sx as u32 >= surface.width() || sy as u32 >= surface.height() {
                continue;
            }
            let c = surface.read_encoded_straight(sx as u32, sy as u32);
            let at = (y as usize * w as usize + x as usize) * 4;
            out[at..at + 4].copy_from_slice(&f64_to_rgba8(c));
        }
    }
    out
}

/// Converts an external surface to straight encoded sRGB RGBA8 matching GPU tiers: premultiplied
/// pixels are un-premultiplied and rounded, and opaque padding bytes are forced to 255.
fn straight_texels(ext: &ExternalSurfaceBuffer) -> Vec<u8> {
    match ext.alpha {
        SurfaceAlpha::Straight => ext.rgba.to_vec(),
        SurfaceAlpha::Opaque => {
            let mut out = ext.rgba.to_vec();
            for pixel in out.as_chunks_mut::<4>().0 {
                pixel[3] = u8::MAX;
            }
            out
        }
        SurfaceAlpha::Premultiplied => ext
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|&[r, g, b, a]| {
                let alpha = u32::from(a);
                let straight = |c: u8| {
                    (u32::from(c) * 255 + alpha / 2)
                        .checked_div(alpha)
                        .map_or(0, |v| v.min(255) as u8)
                };
                [straight(r), straight(g), straight(b), a]
            })
            .collect(),
    }
}

/// Runs one custom material pass on the CPU, advancing its ping-pong
/// simulation, and shows its target over the node's bounds.
#[allow(clippy::too_many_arguments)]
fn draw_custom_pass_cpu(
    plan: &pass3d::CustomPassPlan<'_>,
    clip: Option<RectF>,
    effective_opacity: f32,
    damage_rects: &[[u32; 4]],
    surface_origin: [i32; 2],
    surface: &mut CpuSurface<'_>,
    env: &mut DrawEnv<'_>,
) {
    let size = plan.target_size;
    let bytes = size[0] as usize * size[1] as usize * 4;
    // Owned copies of inputs that cannot be borrowed beside the target written.
    let mut owned: [Option<(u32, u32, Vec<u8>)>; 2] = [None, None];
    let mut own_prev = [false; 2];
    for (slot, input) in plan.inputs.iter().take(2).enumerate() {
        match *input {
            seeddesk_scene::MaterialInput::PingPong(id) if Some(id) == plan.ping_pong => {
                own_prev[slot] = true;
            }
            seeddesk_scene::MaterialInput::PingPong(id) => {
                if let Some(entry) = env.ping_pong.peek(id) {
                    owned[slot] = Some((entry.size[0], entry.size[1], entry.read_prev().clone()));
                }
            }
            seeddesk_scene::MaterialInput::Backdrop => {
                let snapshot = snapshot_surface(surface, surface_origin, env.viewport);
                owned[slot] = Some((env.viewport[0], env.viewport[1], snapshot));
            }
            seeddesk_scene::MaterialInput::Resource(id) => {
                if let Some(t) = env.pass3d.resources.get(id) {
                    owned[slot] = Some((t.width, t.height, t.rgba.as_ref().clone()));
                }
            }
            seeddesk_scene::MaterialInput::Surface(id) => {
                if let Some(ext) = env.external_surfaces.get(&id) {
                    owned[slot] = Some((ext.width, ext.height, straight_texels(ext)));
                }
            }
        }
    }
    let kinds: Vec<f32> = plan.inputs.iter().map(|i| pass3d::input_kind(*i)).collect();
    let hook = plan.shader.cpu_hook.clone();

    let mut scratch = Vec::new();
    let shown: &[u8] = if let Some(id) = plan.ping_pong {
        if env.ping_pong.get_mut(id, size).is_none() {
            // Replaced or evicted CPU targets are plain buffers, freed on drop.
            drop(
                env.ping_pong
                    .insert(id, size, [vec![0u8; bytes], vec![0u8; bytes]]),
            );
        }
        let entry = env.ping_pong.get_mut(id, size).expect("inserted above");
        if plan.advances(env.overrides, entry.iterations) {
            let iteration = entry.iterations;
            let (prev, next) = entry.pair_mut();
            let prev: &Vec<u8> = prev;
            let images: [Option<InputImage<'_>>; 2] = std::array::from_fn(|slot| {
                if own_prev[slot] {
                    Some(InputImage {
                        width: size[0],
                        height: size[1],
                        rgba: prev,
                    })
                } else {
                    owned[slot].as_ref().map(|(w, h, rgba)| InputImage {
                        width: *w,
                        height: *h,
                        rgba,
                    })
                }
            });
            let sizes = std::array::from_fn(|slot| {
                images[slot].map(|i| [i.width as f32, i.height as f32, kinds[slot]])
            });
            let uniforms = plan.uniforms(
                env.frame.seconds,
                iteration,
                effective_opacity,
                &env.pass3d,
                sizes,
            );
            pass3d::cpu::run_material_pass_cpu(next, size, &uniforms, images, hook.as_ref());
            entry.swap();
        }
        env.ping_pong
            .peek(id)
            .expect("inserted above")
            .read_prev()
            .as_slice()
    } else {
        scratch.resize(bytes, 0);
        let images: [Option<InputImage<'_>>; 2] = std::array::from_fn(|slot| {
            owned[slot].as_ref().map(|(w, h, rgba)| InputImage {
                width: *w,
                height: *h,
                rgba,
            })
        });
        let sizes = std::array::from_fn(|slot| {
            images[slot].map(|i| [i.width as f32, i.height as f32, kinds[slot]])
        });
        let uniforms = plan.uniforms(env.frame.seconds, 0, effective_opacity, &env.pass3d, sizes);
        pass3d::cpu::run_material_pass_cpu(&mut scratch, size, &uniforms, images, hook.as_ref());
        &scratch
    };
    let Some(part) = plan.shown() else {
        return;
    };
    let sampling = if plan.one_to_one() {
        ImageSampling::ExactBox
    } else {
        ImageSampling::Bilinear
    };
    draw_rgba_quad_cpu(
        part.dest,
        shown,
        size[0],
        size[1],
        part.source,
        ColorRgba::WHITE,
        sampling,
        SurfaceAlpha::Straight,
        clip,
        effective_opacity,
        damage_rects,
        surface_origin,
        surface,
    );
}

struct BuiltinPass<'a> {
    effect: crate::effects::BuiltinEffect,
    still: bool,
    ground: bool,
    bounds: RectF,
    uniforms: &'a [f32; 16],
    surface: Option<SurfaceId>,
    world_transform: Transform3D,
    clip: Option<RectF>,
    opacity: f32,
}

/// The straight encoded texels of an RGBA8 buffer, for the effect mirrors:
/// a premultiplied surface's colour is divided by its alpha, as the effect
/// shaders' `source_texel` divides it.
fn texels_of(buffer: Option<&ExternalSurfaceBuffer>) -> (u32, u32, Vec<[f32; 4]>) {
    match buffer {
        Some(ext) if ext.width > 0 && ext.height > 0 => (
            ext.width,
            ext.height,
            ext.rgba
                .as_chunks::<4>()
                .0
                .iter()
                .map(|px| {
                    let texel = px.map(|channel| f32::from(channel) / 255.0);
                    match ext.alpha {
                        SurfaceAlpha::Straight => texel,
                        SurfaceAlpha::Opaque => [texel[0], texel[1], texel[2], 1.0],
                        SurfaceAlpha::Premultiplied => {
                            let a = texel[3];
                            if a <= 0.0 {
                                [0.0; 4]
                            } else {
                                [texel[0] / a, texel[1] / a, texel[2] / a, a]
                            }
                        }
                    }
                })
                .collect(),
        ),
        _ => (1, 1, vec![[0.0; 4]]),
    }
}

/// Draws one built-in effect pass ([`crate::effects`]) on the CPU, in the
/// arithmetic of its WGSL shader.
fn draw_builtin_pass_cpu(
    pass: BuiltinPass<'_>,
    damage_rects: &[[u32; 4]],
    surface_origin: [i32; 2],
    surface: &mut CpuSurface<'_>,
    env: &mut DrawEnv<'_>,
) {
    use crate::effects::{self, EffectFamily, Gate};

    let effect = pass.effect;
    let gate = effects::budgeted_gate(effect, env.overrides, env.budget.allow_material_passes);
    if gate == Gate::Skip {
        return;
    }
    let origin = [surface_origin[0] as f32, surface_origin[1] as f32];
    let mut drawn = pass.world_transform.transform_rect_aabb(pass.bounds);
    if let Some(c) = pass.clip {
        let Some(inter) = drawn.intersect(c) else {
            return;
        };
        drawn = inter;
    }
    let Some(clamped) = clamp_rect_u32(
        drawn.translate(-origin[0], -origin[1]),
        surface.width(),
        surface.height(),
    ) else {
        return;
    };
    let regions: Vec<[u32; 4]> = damage_rects
        .iter()
        .filter_map(|dmg| intersect_u32(clamped, *dmg))
        .collect();
    if regions.is_empty() {
        return;
    }
    let v = pass.uniforms;
    let opacity = pass.opacity.clamp(0.0, 1.0);
    let seconds = env.frame.clock(pass.still);
    let in_clip = |x: u32, y: u32| {
        pass.clip
            .is_none_or(|c| c.contains(origin[0] + x as f32 + 0.5, origin[1] + y as f32 + 0.5))
    };
    match effect.family() {
        EffectFamily::Screen => {
            let rect = pass
                .world_transform
                .transform_rect_aabb(pass.bounds)
                .translate(-origin[0], -origin[1]);
            if rect.width <= 0.0 || rect.height <= 0.0 {
                return;
            }
            let (w, h) = (surface.width(), surface.height());
            let mut snapshot = Vec::with_capacity(w as usize * h as usize);
            for y in 0..h {
                for x in 0..w {
                    snapshot.push(surface.read_encoded_straight(x, y).map(|c| c as f32));
                }
            }
            let texels = effects::Texels {
                width: w,
                height: h,
                texels: &snapshot,
            };
            let size = [rect.width, rect.height];
            for [x0, y0, x1, y1] in regions {
                for y in y0..y1 {
                    for x in x0..x1 {
                        if !in_clip(x, y) {
                            continue;
                        }
                        let composed = snapshot[y as usize * w as usize + x as usize];
                        let p = [x as f32 + 0.5, y as f32 + 0.5];
                        let point = effects::screen::ScreenPoint {
                            uv: [(p[0] - rect.x) / size[0], (p[1] - rect.y) / size[1]],
                            size,
                            time: seconds,
                        };
                        let shown = effects::screen::layer(effect, v, &point, composed, &|uv| {
                            effects::screen::screen_at(&texels, rect, [0.0, 0.0], uv)
                        })
                        .map(|c| c.clamp(0.0, 1.0));
                        let out: [f64; 4] = std::array::from_fn(|i| {
                            f64::from(composed[i] * (1.0 - opacity) + shown[i] * opacity)
                        });
                        surface.write_encoded_straight(x, y, out);
                    }
                }
            }
        }
        EffectFamily::Background => {
            let rect = pass
                .world_transform
                .transform_rect_aabb(pass.bounds)
                .translate(-origin[0], -origin[1]);
            if rect.width <= 0.0 || rect.height <= 0.0 {
                return;
            }
            let size = [rect.width, rect.height];
            for [x0, y0, x1, y1] in regions {
                for y in y0..y1 {
                    for x in x0..x1 {
                        if !in_clip(x, y) {
                            continue;
                        }
                        let p = [x as f32 + 0.5, y as f32 + 0.5];
                        let uv = [(p[0] - rect.x) / size[0], (p[1] - rect.y) / size[1]];
                        let c =
                            effects::background::draw(effect, v, uv, size, seconds, !pass.ground);
                        surface.blend_encoded_premul(
                            x,
                            y,
                            [c[0] * opacity, c[1] * opacity, c[2] * opacity, opacity],
                        );
                    }
                }
            }
        }
        EffectFamily::Window => {
            let frame = effects::window::frame_of(effect, pass.bounds, v);
            let rect = pass
                .world_transform
                .transform_rect_aabb(frame)
                .translate(-origin[0], -origin[1]);
            if rect.width <= 0.0 || rect.height <= 0.0 {
                return;
            }
            let (tw, th, texels) =
                texels_of(pass.surface.and_then(|id| env.external_surfaces.get(&id)));
            let source = effects::Texels {
                width: tw,
                height: th,
                texels: &texels,
            };
            let moment = effects::window::WindowMoment {
                size: [frame.width, frame.height],
                progress: env.frame.progress_of(pass.surface),
                seconds,
            };
            for [x0, y0, x1, y1] in regions {
                for y in y0..y1 {
                    for x in x0..x1 {
                        if !in_clip(x, y) {
                            continue;
                        }
                        let p = [x as f32 + 0.5, y as f32 + 0.5];
                        let point = [(p[0] - rect.x) / rect.width, (p[1] - rect.y) / rect.height];
                        let shown = effects::window::shade_pixel(
                            effect,
                            v,
                            point,
                            moment,
                            gate == Gate::Plain,
                            &source,
                        );
                        surface.blend_encoded_premul(x, y, shown.map(|c| c * opacity));
                    }
                }
            }
        }
        EffectFamily::Particles => {
            let rect = pass
                .world_transform
                .transform_rect_aabb(pass.bounds)
                .translate(-origin[0], -origin[1]);
            let centre = [rect.x + v[0], rect.y + v[1]];
            for [x0, y0, x1, y1] in regions {
                for y in y0..y1 {
                    for x in x0..x1 {
                        if !in_clip(x, y) {
                            continue;
                        }
                        let p = [x as f32 + 0.5, y as f32 + 0.5];
                        let shown = effects::particles::shade_pixel(v, centre, p);
                        surface.blend_encoded_premul(x, y, shown.map(|c| c * opacity));
                    }
                }
            }
        }
        EffectFamily::Deform => {}
    }
}

/// Draws a window bent through its lattice mesh ([`crate::effects::deform`])
/// on the CPU, in the arithmetic of its WGSL shader.
#[allow(clippy::too_many_arguments)]
fn draw_deform_cpu(
    vertices: &[seeddesk_scene::Vertex3D],
    indices: &[u32],
    material: &seeddesk_scene::MaterialRef,
    world_transform: Transform3D,
    clip: Option<RectF>,
    effective_opacity: f32,
    damage_rects: &[[u32; 4]],
    surface_origin: [i32; 2],
    surface: &mut CpuSurface<'_>,
    env: &mut DrawEnv<'_>,
) {
    use crate::effects::{self, deform, BuiltinEffect, Gate};

    let plain = effects::gate(BuiltinEffect::Deform, env.overrides) == Gate::Plain;
    let origin = [surface_origin[0] as f32, surface_origin[1] as f32];
    let points: Vec<deform::MeshPoint> = vertices
        .iter()
        .map(|vertex| {
            let (place, shade) = if plain {
                ([vertex.normal[0], vertex.normal[1]], 0.0)
            } else {
                ([vertex.pos[0], vertex.pos[1]], vertex.pos[2])
            };
            let [x, y, _] = world_transform.transform_point(place[0], place[1], 0.0);
            deform::MeshPoint {
                at: [x - origin[0], y - origin[1]],
                uv: vertex.uv,
                shade,
            }
        })
        .collect();
    let (tw, th, texels) =
        texels_of(deform::surface_of(material).and_then(|id| env.external_surfaces.get(&id)));
    let source = effects::Texels {
        width: tw,
        height: th,
        texels: &texels,
    };
    let mut region = [0, 0, surface.width(), surface.height()];
    if let Some(c) = clip {
        let Some(clipped) = clamp_rect_u32(
            c.translate(-origin[0], -origin[1]),
            surface.width(),
            surface.height(),
        ) else {
            return;
        };
        region = clipped;
    }
    let opacity = effective_opacity.clamp(0.0, 1.0);
    for dmg in damage_rects {
        let Some(area) = intersect_u32(region, *dmg) else {
            continue;
        };
        deform::rasterize(&points, indices, area, |x, y, uv, shade| {
            let shown = deform::shade_pixel(&source, uv, shade);
            surface.blend_encoded_premul(x, y, shown.map(|c| c * opacity));
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_sdf_box_cpu(
    bounds: RectF,
    corners: [CornerSpec; 4],
    fill: BoxFill,
    border_width: f32,
    border_color: ColorRgba,
    shadow: Option<BoxShadow>,
    world_transform: Transform3D,
    clip: Option<RectF>,
    effective_opacity: f32,
    damage_rects: &[[u32; 4]],
    surface_origin: [i32; 2],
    surface: &mut CpuSurface<'_>,
) {
    if bounds.is_empty() && shadow.is_none() {
        return;
    }

    let mut local_footprint = bounds;
    if let Some(s) = shadow {
        if s.color.0[3] > 0.0 {
            // Cover 4.5*sigma + spread + 1px AA margin so linear-light tails stay 0-LSB exact.
            let pad = s.spread.max(0.0) + (s.blur_radius.max(1.0) * 1.5).ceil() + 1.0;
            let shadow_rect = bounds.translate(s.offset[0], s.offset[1]).expand(pad);
            local_footprint = local_footprint.union(shadow_rect);
        }
    } else {
        local_footprint = local_footprint.expand(1.0);
    }

    let mut world_footprint = world_transform.transform_rect_aabb(local_footprint);
    if let Some(c) = clip {
        let Some(inter) = world_footprint.intersect(c) else {
            return;
        };
        world_footprint = inter;
    }

    let local_surface_rect =
        world_footprint.translate(-surface_origin[0] as f32, -surface_origin[1] as f32);
    let Some(clamped) = clamp_rect_u32(local_surface_rect, surface.width(), surface.height())
    else {
        return;
    };

    let is_identity_or_translate = is_pure_translation(world_transform);
    let tx = f64::from(world_transform.to_cols_array()[12]);
    let ty = f64::from(world_transform.to_cols_array()[13]);
    let border_w = f64::from(border_width.max(0.0));
    let border_rgba = border_color.0.map(f64::from);
    let opacity = f64::from(effective_opacity);
    let is_linear = surface.is_linear();

    for &dmg in damage_rects {
        let Some([x0, y0, x1, y1]) = intersect_u32(clamped, dmg) else {
            continue;
        };
        for py in y0..y1 {
            let world_y = f64::from(surface_origin[1] + py as i32) + 0.5;
            for px in x0..x1 {
                let world_x = f64::from(surface_origin[0] + px as i32) + 0.5;
                if let Some(c) = clip {
                    if !c.contains(world_x as f32, world_y as f32) {
                        continue;
                    }
                }
                let local_pt = if is_identity_or_translate {
                    [world_x - tx, world_y - ty]
                } else {
                    match world_transform
                        .unproject_xy_to_local_plane(world_x as f32, world_y as f32)
                    {
                        Some([lx, ly]) => [f64::from(lx), f64::from(ly)],
                        None => continue,
                    }
                };

                let distance = sdf_box_distance_f64(bounds, corners, local_pt);
                let body = shape_coverage(distance);
                let inner = if border_w > 0.0 {
                    shape_coverage(distance + border_w)
                } else {
                    body
                };
                let fill_rgba = eval_box_fill_f64(fill, bounds, local_pt);

                if is_linear {
                    let mut shadow_lin = [0.0; 4];
                    if let Some(s) = shadow {
                        if s.color.0[3] > 0.0 {
                            let d = (sdf_box_distance_f64(
                                bounds,
                                corners,
                                [
                                    local_pt[0] - f64::from(s.offset[0]),
                                    local_pt[1] - f64::from(s.offset[1]),
                                ],
                            ) - f64::from(s.spread))
                            .max(0.0);
                            let sigma = f64::from(s.blur_radius).max(1.0) / 3.0;
                            let factor = (-0.5 * (d / sigma).powi(2)).exp();
                            shadow_lin =
                                encoded_straight_to_linear_premul(s.color.0.map(f64::from))
                                    .map(|v| v * factor);
                        }
                    }
                    let ink = encoded_straight_to_linear_premul(fill_rgba).map(|v| v * inner);
                    let border = encoded_straight_to_linear_premul(border_rgba)
                        .map(|v| v * (body - inner).max(0.0));
                    let body_lin = [
                        ink[0] + border[0],
                        ink[1] + border[1],
                        ink[2] + border[2],
                        ink[3] + border[3],
                    ];
                    let combined = source_over_linear(body_lin, shadow_lin).map(|v| v * opacity);
                    if combined[3] > 0.0 {
                        surface.blend_linear_premul(px, py, combined);
                    }
                } else {
                    let mut shadow_straight = [0.0; 4];
                    if let Some(s) = shadow {
                        if s.color.0[3] > 0.0 {
                            let d = (sdf_box_distance_f64(
                                bounds,
                                corners,
                                [
                                    local_pt[0] - f64::from(s.offset[0]),
                                    local_pt[1] - f64::from(s.offset[1]),
                                ],
                            ) - f64::from(s.spread))
                            .max(0.0);
                            let sigma = f64::from(s.blur_radius).max(1.0) / 3.0;
                            let mut sc = s.color.0.map(f64::from);
                            sc[3] *= (-0.5 * (d / sigma).powi(2)).exp();
                            shadow_straight = sc;
                        }
                    }
                    let mut ink = fill_rgba;
                    ink[3] *= inner;
                    let mut border = border_rgba;
                    border[3] *= (body - inner).max(0.0);
                    let ink_p = premultiply(ink);
                    let border_p = premultiply(border);
                    let body_straight = unpremultiply([
                        ink_p[0] + border_p[0],
                        ink_p[1] + border_p[1],
                        ink_p[2] + border_p[2],
                        ink_p[3] + border_p[3],
                    ]);
                    let mut combined = source_over_encoded(body_straight, shadow_straight);
                    combined[3] = (combined[3] * opacity).clamp(0.0, 1.0);
                    if combined[3] > 0.0 {
                        surface.blend_encoded_straight(px, py, combined);
                    }
                }
            }
        }
    }
}

fn eval_box_fill_f64(fill: BoxFill, bounds: RectF, point: [f64; 2]) -> [f64; 4] {
    match fill {
        BoxFill::Solid(c) => c.0.map(f64::from),
        BoxFill::LinearGradient {
            start,
            end,
            from,
            to,
        } => {
            let bw = f64::from(bounds.width).max(1e-30);
            let bh = f64::from(bounds.height).max(1e-30);
            let uv = [
                (point[0] - f64::from(bounds.x)) / bw,
                (point[1] - f64::from(bounds.y)) / bh,
            ];
            let dx = f64::from(end[0] - start[0]);
            let dy = f64::from(end[1] - start[1]);
            let len2 = dx * dx + dy * dy;
            let t = if len2 > 0.0 {
                ((uv[0] - f64::from(start[0])) * dx + (uv[1] - f64::from(start[1])) * dy) / len2
            } else {
                0.0
            };
            mix4(
                from.0.map(f64::from),
                to.0.map(f64::from),
                t.clamp(0.0, 1.0),
            )
        }
        BoxFill::RadialGradient {
            center,
            radius,
            from,
            to,
        } => {
            let bw = f64::from(bounds.width).max(1e-30);
            let bh = f64::from(bounds.height).max(1e-30);
            let uv = [
                (point[0] - f64::from(bounds.x)) / bw,
                (point[1] - f64::from(bounds.y)) / bh,
            ];
            let r = f64::from(radius);
            let t = if r > 0.0 {
                ((uv[0] - f64::from(center[0])).hypot(uv[1] - f64::from(center[1])) / r)
                    .clamp(0.0, 1.0)
            } else {
                1.0
            };
            mix4(from.0.map(f64::from), to.0.map(f64::from), t)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_glyph_run_cpu(
    origin: [f32; 2],
    color: ColorRgba,
    font_id: u32,
    font_size_px: f32,
    glyphs: &[PositionedGlyph],
    world_transform: Transform3D,
    clip: Option<RectF>,
    effective_opacity: f32,
    damage_rects: &[[u32; 4]],
    surface_origin: [i32; 2],
    surface: &mut CpuSurface<'_>,
    atlas: &mut TextureAtlas,
    scale_percent: u16,
) {
    for glyph in glyphs {
        let pen = [origin[0] + glyph.x, origin[1] + glyph.y];
        let Some((entry, local_rect)) =
            atlas.place_glyph(font_id, glyph.glyph_id, font_size_px, pen, scale_percent)
        else {
            continue;
        };
        let dst_world = world_transform.transform_rect_aabb(local_rect);
        draw_atlas_quad_cpu(
            dst_world,
            entry.region.page,
            [
                entry.region.x,
                entry.region.y,
                entry.region.width,
                entry.region.height,
            ],
            color,
            ImageSampling::ExactBox,
            false,
            clip,
            effective_opacity,
            damage_rects,
            surface_origin,
            surface,
            atlas,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_atlas_quad_cpu(
    dst_world: RectF,
    page: usize,
    src_rect: [u32; 4],
    tint: ColorRgba,
    sampling: ImageSampling,
    src_premultiplied: bool,
    clip: Option<RectF>,
    effective_opacity: f32,
    damage_rects: &[[u32; 4]],
    surface_origin: [i32; 2],
    surface: &mut CpuSurface<'_>,
    atlas: &TextureAtlas,
) {
    let Some((page_pixels, page_w, page_h)) = atlas.page_pixels(page) else {
        return;
    };
    draw_rgba_quad_cpu(
        dst_world,
        page_pixels,
        page_w,
        page_h,
        src_rect,
        tint,
        sampling,
        if src_premultiplied {
            SurfaceAlpha::Premultiplied
        } else {
            SurfaceAlpha::Straight
        },
        clip,
        effective_opacity,
        damage_rects,
        surface_origin,
        surface,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_external_surface_cpu(
    dst_world: RectF,
    ext: &ExternalSurfaceBuffer,
    source_rect: RectF,
    clip: Option<RectF>,
    effective_opacity: f32,
    damage_rects: &[[u32; 4]],
    surface_origin: [i32; 2],
    surface: &mut CpuSurface<'_>,
) {
    if ext.width == 0 || ext.height == 0 {
        return;
    }
    let sx = (source_rect.x.max(0.0).floor() as u32).min(ext.width);
    let sy = (source_rect.y.max(0.0).floor() as u32).min(ext.height);
    let sw = if source_rect.width > 0.0 {
        (source_rect.width.round() as u32).min(ext.width.saturating_sub(sx))
    } else {
        ext.width.saturating_sub(sx)
    };
    let sh = if source_rect.height > 0.0 {
        (source_rect.height.round() as u32).min(ext.height.saturating_sub(sy))
    } else {
        ext.height.saturating_sub(sy)
    };
    if sw == 0 || sh == 0 {
        return;
    }
    let exact_1to1 = (dst_world.width - sw as f32).abs() < 1e-3
        && (dst_world.height - sh as f32).abs() < 1e-3
        && dst_world.x.fract().abs() < 1e-3
        && dst_world.y.fract().abs() < 1e-3;
    let sampling = if exact_1to1 {
        ImageSampling::ExactBox
    } else {
        ImageSampling::Bilinear
    };
    draw_rgba_quad_cpu(
        dst_world,
        &ext.rgba,
        ext.width,
        ext.height,
        [sx, sy, sw, sh],
        ColorRgba::WHITE,
        sampling,
        ext.alpha,
        clip,
        effective_opacity,
        damage_rects,
        surface_origin,
        surface,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_rgba_quad_cpu(
    dst_world: RectF,
    tex_pixels: &[u8],
    tex_w: u32,
    tex_h: u32,
    src_rect: [u32; 4],
    tint: ColorRgba,
    sampling: ImageSampling,
    src_alpha: SurfaceAlpha,
    clip: Option<RectF>,
    effective_opacity: f32,
    damage_rects: &[[u32; 4]],
    surface_origin: [i32; 2],
    surface: &mut CpuSurface<'_>,
) {
    if dst_world.is_empty() || src_rect[2] == 0 || src_rect[3] == 0 || tex_w == 0 || tex_h == 0 {
        return;
    }
    let clipped_world = match clip {
        Some(c) => match dst_world.intersect(c) {
            Some(r) => r,
            None => return,
        },
        None => dst_world,
    };
    let local_rect = clipped_world.translate(-surface_origin[0] as f32, -surface_origin[1] as f32);
    let Some(mut clamped) = clamp_rect_u32(local_rect, surface.width(), surface.height()) else {
        return;
    };

    // Round edges like GPU tiers: at fractional scale, floor() shifts columns and ceil() repeats
    // the last column.
    let dst_x0 = dst_world.x.round() as i32;
    let dst_y0 = dst_world.y.round() as i32;
    let dst_w = (dst_world.right().round() - dst_world.x.round()).max(1.0) as u32;
    let dst_h = (dst_world.bottom().round() - dst_world.y.round()).max(1.0) as u32;
    if sampling == ImageSampling::ExactBox {
        let local = |start: i32, len: u32, origin: i32, limit: u32| {
            let from = i64::from(start) - i64::from(origin);
            let clamp = |v: i64| v.clamp(0, i64::from(limit)) as u32;
            (clamp(from), clamp(from + i64::from(len)))
        };
        let (x0, x1) = local(dst_x0, dst_w, surface_origin[0], surface.width());
        let (y0, y1) = local(dst_y0, dst_h, surface_origin[1], surface.height());
        let Some(exact) = intersect_u32(clamped, [x0, y0, x1, y1]) else {
            return;
        };
        clamped = exact;
    }
    let [sx0, sy0, sw, sh] = src_rect;
    let tint_f = tint.0.map(f64::from);
    let op = f64::from(effective_opacity);
    let is_linear = surface.is_linear();

    let read_texel = |tx: u32, ty: u32| -> [f64; 4] {
        let cx = tx.min(tex_w - 1) as usize;
        let cy = ty.min(tex_h - 1) as usize;
        let idx = (cy * tex_w as usize + cx) * 4;
        let mut texel = rgba8_to_f64([
            tex_pixels[idx],
            tex_pixels[idx + 1],
            tex_pixels[idx + 2],
            tex_pixels[idx + 3],
        ]);
        if src_alpha.is_opaque() {
            texel[3] = 1.0;
        }
        texel
    };

    for &dmg in damage_rects {
        let Some([x0, y0, x1, y1]) = intersect_u32(clamped, dmg) else {
            continue;
        };
        for py in y0..y1 {
            let world_y = surface_origin[1] + py as i32;
            let local_y = (world_y - dst_y0).clamp(0, (dst_h - 1) as i32) as u32;
            for px in x0..x1 {
                let world_x = surface_origin[0] + px as i32;
                let local_x = (world_x - dst_x0).clamp(0, (dst_w - 1) as i32) as u32;

                match sampling {
                    ImageSampling::ExactBox => {
                        let (fx, lx) = source_span(local_x, dst_w, sw);
                        let (fy, ly) = source_span(local_y, dst_h, sh);
                        let mut sum = [0.0f64; 4];
                        let mut count = 0.0f64;
                        for y in fy..ly {
                            for x in fx..lx {
                                let t = read_texel(sx0 + x, sy0 + y);
                                for c in 0..4 {
                                    sum[c] += t[c];
                                }
                                count += 1.0;
                            }
                        }
                        let mut sampled = sum.map(|v| v / count.max(1.0));
                        if src_alpha.is_premultiplied() {
                            sampled = unpremultiply(sampled);
                        }
                        let combined = [
                            sampled[0] * tint_f[0],
                            sampled[1] * tint_f[1],
                            sampled[2] * tint_f[2],
                            (sampled[3] * tint_f[3] * op).clamp(0.0, 1.0),
                        ];
                        if combined[3] > 0.0 {
                            surface.blend_encoded_straight(px, py, combined);
                        }
                    }
                    ImageSampling::Bilinear => {
                        let uv_x = (f64::from(world_x) + 0.5 - f64::from(dst_world.x))
                            / f64::from(dst_world.width.max(1e-6));
                        let uv_y = (f64::from(world_y) + 0.5 - f64::from(dst_world.y))
                            / f64::from(dst_world.height.max(1e-6));
                        let p = [uv_x * f64::from(sw) - 0.5, uv_y * f64::from(sh) - 0.5];
                        let low = [p[0].floor(), p[1].floor()];
                        let w = [p[0] - low[0], p[1] - low[1]];
                        let tap = |dx: f64, dy: f64| -> [f64; 4] {
                            let tx = (low[0] + dx).clamp(0.0, f64::from(sw - 1)) as u32;
                            let ty = (low[1] + dy).clamp(0.0, f64::from(sh - 1)) as u32;
                            let mut raw = read_texel(sx0 + tx, sy0 + ty);
                            if src_alpha.is_premultiplied() {
                                raw = unpremultiply(raw);
                            }
                            if is_linear {
                                encoded_straight_to_linear_premul(raw)
                            } else {
                                premultiply(raw)
                            }
                        };
                        let top = mix4(tap(0.0, 0.0), tap(1.0, 0.0), w[0]);
                        let bot = mix4(tap(0.0, 1.0), tap(1.0, 1.0), w[0]);
                        let sampled = mix4(top, bot, w[1]);
                        if is_linear {
                            let tint_lin = [
                                crate::color::srgb_to_linear(tint_f[0]),
                                crate::color::srgb_to_linear(tint_f[1]),
                                crate::color::srgb_to_linear(tint_f[2]),
                            ];
                            let alpha_scale = tint_f[3] * op;
                            let out = [
                                sampled[0] * tint_lin[0] * alpha_scale,
                                sampled[1] * tint_lin[1] * alpha_scale,
                                sampled[2] * tint_lin[2] * alpha_scale,
                                sampled[3] * alpha_scale,
                            ];
                            if out[3] > 0.0 {
                                surface.blend_linear_premul(px, py, out);
                            }
                        } else {
                            let straight = unpremultiply(sampled);
                            let combined = [
                                straight[0] * tint_f[0],
                                straight[1] * tint_f[1],
                                straight[2] * tint_f[2],
                                (straight[3] * tint_f[3] * op).clamp(0.0, 1.0),
                            ];
                            if combined[3] > 0.0 {
                                surface.blend_encoded_straight(px, py, combined);
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Bilinear sample of an RGBA8 buffer matching `reference.rs::sample_rgba`.
fn sample_rgba8_bilinear(pixels: &[u8], size: [u32; 2], uv: [f64; 2]) -> [f64; 4] {
    if size[0] == 0 || size[1] == 0 {
        return [0.0; 4];
    }
    let p = [
        uv[0] * f64::from(size[0]) - 0.5,
        uv[1] * f64::from(size[1]) - 0.5,
    ];
    let low_x = p[0].floor();
    let low_y = p[1].floor();
    let fx = p[0].fract().rem_euclid(1.0);
    let fy = p[1].fract().rem_euclid(1.0);
    let texel = |x: f64, y: f64| {
        let cx = x.clamp(0.0, f64::from(size[0] - 1)) as usize;
        let cy = y.clamp(0.0, f64::from(size[1] - 1)) as usize;
        let idx = (cy * size[0] as usize + cx) * 4;
        premultiply(rgba8_to_f64([
            pixels[idx],
            pixels[idx + 1],
            pixels[idx + 2],
            pixels[idx + 3],
        ]))
    };
    let a = mix4(texel(low_x, low_y), texel(low_x + 1.0, low_y), fx);
    let b = mix4(
        texel(low_x, low_y + 1.0),
        texel(low_x + 1.0, low_y + 1.0),
        fx,
    );
    unpremultiply(mix4(a, b, fy))
}

/// Bilinear sample of a premultiplied linear `f64` buffer matching `reference_linear.rs::sample`.
fn sample_linear_bilinear(pixels: &[[f64; 4]], size: [u32; 2], uv: [f64; 2]) -> [f64; 4] {
    if size[0] == 0 || size[1] == 0 {
        return [0.0; 4];
    }
    let p = [
        uv[0] * f64::from(size[0]) - 0.5,
        uv[1] * f64::from(size[1]) - 0.5,
    ];
    let low = [p[0].floor(), p[1].floor()];
    let w = [p[0] - low[0], p[1] - low[1]];
    let tap = |dx: f64, dy: f64| {
        let x = (low[0] + dx).clamp(0.0, f64::from(size[0] - 1)) as usize;
        let y = (low[1] + dy).clamp(0.0, f64::from(size[1] - 1)) as usize;
        pixels[y * size[0] as usize + x]
    };
    mix4(
        mix4(tap(0.0, 0.0), tap(1.0, 0.0), w[0]),
        mix4(tap(0.0, 1.0), tap(1.0, 1.0), w[0]),
        w[1],
    )
}

#[allow(clippy::too_many_arguments)]
fn draw_backdrop_blur_cpu(
    bounds: RectF,
    corners: [CornerSpec; 4],
    blur_radius: f32,
    tint: ColorRgba,
    downsample: u32,
    world_transform: Transform3D,
    clip: Option<RectF>,
    effective_opacity: f32,
    damage_rects: &[[u32; 4]],
    surface_origin: [i32; 2],
    surface: &mut CpuSurface<'_>,
) {
    if bounds.is_empty() {
        return;
    }
    let w = surface.width();
    let h = surface.height();
    let size = [w, h];
    let radius = f64::from(blur_radius.max(0.0));
    let ds = downsample.max(1);
    let tint_f = tint.0.map(f64::from);
    let opacity = f64::from(effective_opacity);
    let is_identity_or_translate = is_pure_translation(world_transform);
    let tx = f64::from(world_transform.to_cols_array()[12]);
    let ty = f64::from(world_transform.to_cols_array()[13]);

    let mut world_footprint = world_transform.transform_rect_aabb(bounds.expand(1.0));
    if let Some(c) = clip {
        let Some(inter) = world_footprint.intersect(c) else {
            return;
        };
        world_footprint = inter;
    }
    let local_rect =
        world_footprint.translate(-surface_origin[0] as f32, -surface_origin[1] as f32);
    let Some(clamped) = clamp_rect_u32(local_rect, w, h) else {
        return;
    };

    match surface {
        CpuSurface::Encoded { pixels, .. } => {
            let source = pixels.to_vec();
            let (work_src, work_size, work_radius) = if ds == 1 {
                (source.clone(), size, radius)
            } else {
                downsample_rgba8(&source, size, ds, radius)
            };

            let mut horizontal = vec![0u8; work_src.len()];
            let blur_1d = |buf: &[u8], buf_size: [u32; 2], x: u32, y: u32, axis: usize| {
                let mut sum = [0.0; 4];
                let mut weights = 0.0;
                for tap in -8..=8 {
                    let d = f64::from(tap) / 8.0;
                    let weight = (-4.5 * d * d).exp();
                    let mut uv = [
                        (f64::from(x) + 0.5) / f64::from(buf_size[0]),
                        (f64::from(y) + 0.5) / f64::from(buf_size[1]),
                    ];
                    uv[axis] += d * work_radius / f64::from(buf_size[axis]);
                    let color = premultiply(sample_rgba8_bilinear(buf, buf_size, uv));
                    for c in 0..4 {
                        sum[c] += color[c] * weight;
                    }
                    weights += weight;
                }
                unpremultiply(sum.map(|v| v / weights))
            };

            for y in 0..work_size[1] {
                for x in 0..work_size[0] {
                    let idx = (y as usize * work_size[0] as usize + x as usize) * 4;
                    horizontal[idx..idx + 4]
                        .copy_from_slice(&f64_to_rgba8(blur_1d(&work_src, work_size, x, y, 0)));
                }
            }

            let vertical_downsampled = if ds > 1 {
                let mut vert = vec![0u8; work_src.len()];
                for y in 0..work_size[1] {
                    for x in 0..work_size[0] {
                        let idx = (y as usize * work_size[0] as usize + x as usize) * 4;
                        vert[idx..idx + 4].copy_from_slice(&f64_to_rgba8(blur_1d(
                            &horizontal,
                            work_size,
                            x,
                            y,
                            1,
                        )));
                    }
                }
                Some(vert)
            } else {
                None
            };

            for &dmg in damage_rects {
                let Some([x0, y0, x1, y1]) = intersect_u32(clamped, dmg) else {
                    continue;
                };
                for y in y0..y1 {
                    let world_y = f64::from(surface_origin[1] + y as i32) + 0.5;
                    for x in x0..x1 {
                        let world_x = f64::from(surface_origin[0] + x as i32) + 0.5;
                        if let Some(c) = clip {
                            if !c.contains(world_x as f32, world_y as f32) {
                                continue;
                            }
                        }
                        let local_pt = if is_identity_or_translate {
                            [world_x - tx, world_y - ty]
                        } else {
                            match world_transform
                                .unproject_xy_to_local_plane(world_x as f32, world_y as f32)
                            {
                                Some([lx, ly]) => [f64::from(lx), f64::from(ly)],
                                None => continue,
                            }
                        };
                        let amount =
                            shape_coverage(sdf_box_distance_f64(bounds, corners, local_pt))
                                * opacity;
                        if amount <= 0.0 {
                            continue;
                        }
                        let blurred = if let Some(ref vert) = vertical_downsampled {
                            let uv = [
                                (f64::from(x) + 0.5) / f64::from(w),
                                (f64::from(y) + 0.5) / f64::from(h),
                            ];
                            sample_rgba8_bilinear(vert, work_size, uv)
                        } else {
                            blur_1d(&horizontal, size, x, y, 1)
                        };
                        let color = source_over_encoded(tint_f, blurred);
                        let i = (y as usize * w as usize + x as usize) * 4;
                        let orig =
                            rgba8_to_f64([source[i], source[i + 1], source[i + 2], source[i + 3]]);
                        let mixed =
                            unpremultiply(mix4(premultiply(orig), premultiply(color), amount));
                        pixels[i..i + 4].copy_from_slice(&f64_to_rgba8(mixed));
                    }
                }
            }
        }
        CpuSurface::Linear { pixels, .. } => {
            let source = pixels.to_vec();
            let (work_src, work_size, work_radius) = if ds == 1 {
                (source.clone(), size, radius)
            } else {
                downsample_linear(&source, size, ds, radius)
            };

            let mut horizontal = vec![[0.0; 4]; work_src.len()];
            let blur_1d = |buf: &[[f64; 4]], buf_size: [u32; 2], x: u32, y: u32, axis: usize| {
                let mut sum = [0.0; 4];
                let mut total = 0.0;
                for tap in -8..=8 {
                    let d = f64::from(tap) / 8.0;
                    let weight = (-4.5 * d * d).exp();
                    let mut uv = [
                        (f64::from(x) + 0.5) / f64::from(buf_size[0]),
                        (f64::from(y) + 0.5) / f64::from(buf_size[1]),
                    ];
                    uv[axis] += d * work_radius / f64::from(buf_size[axis]);
                    let c = sample_linear_bilinear(buf, buf_size, uv);
                    for ch in 0..4 {
                        sum[ch] += c[ch] * weight;
                    }
                    total += weight;
                }
                sum.map(|v| v / total)
            };

            for y in 0..work_size[1] {
                for x in 0..work_size[0] {
                    horizontal[y as usize * work_size[0] as usize + x as usize] =
                        blur_1d(&work_src, work_size, x, y, 0);
                }
            }

            let vertical_downsampled = if ds > 1 {
                let mut vert = vec![[0.0; 4]; work_src.len()];
                for y in 0..work_size[1] {
                    for x in 0..work_size[0] {
                        vert[y as usize * work_size[0] as usize + x as usize] =
                            blur_1d(&horizontal, work_size, x, y, 1);
                    }
                }
                Some(vert)
            } else {
                None
            };

            let tint_lin = encoded_straight_to_linear_premul(tint_f);
            for &dmg in damage_rects {
                let Some([x0, y0, x1, y1]) = intersect_u32(clamped, dmg) else {
                    continue;
                };
                for y in y0..y1 {
                    let world_y = f64::from(surface_origin[1] + y as i32) + 0.5;
                    for x in x0..x1 {
                        let world_x = f64::from(surface_origin[0] + x as i32) + 0.5;
                        if let Some(c) = clip {
                            if !c.contains(world_x as f32, world_y as f32) {
                                continue;
                            }
                        }
                        let local_pt = if is_identity_or_translate {
                            [world_x - tx, world_y - ty]
                        } else {
                            match world_transform
                                .unproject_xy_to_local_plane(world_x as f32, world_y as f32)
                            {
                                Some([lx, ly]) => [f64::from(lx), f64::from(ly)],
                                None => continue,
                            }
                        };
                        let amount =
                            shape_coverage(sdf_box_distance_f64(bounds, corners, local_pt))
                                * opacity;
                        if amount <= 0.0 {
                            continue;
                        }
                        let blurred = if let Some(ref vert) = vertical_downsampled {
                            let uv = [
                                (f64::from(x) + 0.5) / f64::from(w),
                                (f64::from(y) + 0.5) / f64::from(h),
                            ];
                            sample_linear_bilinear(vert, work_size, uv)
                        } else {
                            blur_1d(&horizontal, size, x, y, 1)
                        };
                        let color = source_over_linear(tint_lin, blurred).map(|v| v * amount);
                        let at = y as usize * w as usize + x as usize;
                        pixels[at] = source_over_linear(color, source[at]);
                    }
                }
            }
        }
        CpuSurface::EncodedFloat { .. } => {
            // BackdropBlur is never rasterized inside an isolated static tile cache.
        }
    }
}

fn downsample_rgba8(src: &[u8], size: [u32; 2], ds: u32, radius: f64) -> (Vec<u8>, [u32; 2], f64) {
    let dw = (size[0] / ds).max(1);
    let dh = (size[1] / ds).max(1);
    let mut out = vec![0u8; dw as usize * dh as usize * 4];
    for y in 0..dh {
        let (fy, ly) = source_span(y, dh, size[1]);
        for x in 0..dw {
            let (fx, lx) = source_span(x, dw, size[0]);
            let mut sum = [0.0f64; 4];
            let mut count = 0.0f64;
            for sy in fy..ly {
                for sx in fx..lx {
                    let idx = (sy as usize * size[0] as usize + sx as usize) * 4;
                    let c = rgba8_to_f64([src[idx], src[idx + 1], src[idx + 2], src[idx + 3]]);
                    for ch in 0..4 {
                        sum[ch] += c[ch];
                    }
                    count += 1.0;
                }
            }
            let out_idx = (y as usize * dw as usize + x as usize) * 4;
            out[out_idx..out_idx + 4]
                .copy_from_slice(&f64_to_rgba8(sum.map(|v| v / count.max(1.0))));
        }
    }
    (out, [dw, dh], radius / f64::from(ds))
}

fn downsample_linear(
    src: &[[f64; 4]],
    size: [u32; 2],
    ds: u32,
    radius: f64,
) -> (Vec<[f64; 4]>, [u32; 2], f64) {
    let dw = (size[0] / ds).max(1);
    let dh = (size[1] / ds).max(1);
    let mut out = vec![[0.0; 4]; dw as usize * dh as usize];
    for y in 0..dh {
        let (fy, ly) = source_span(y, dh, size[1]);
        for x in 0..dw {
            let (fx, lx) = source_span(x, dw, size[0]);
            let mut sum = [0.0f64; 4];
            let mut count = 0.0f64;
            for sy in fy..ly {
                for sx in fx..lx {
                    let c = src[sy as usize * size[0] as usize + sx as usize];
                    for ch in 0..4 {
                        sum[ch] += c[ch];
                    }
                    count += 1.0;
                }
            }
            out[y as usize * dw as usize + x as usize] = sum.map(|v| v / count.max(1.0));
        }
    }
    (out, [dw, dh], radius / f64::from(ds))
}

fn is_pure_translation(t: Transform3D) -> bool {
    let c = t.to_cols_array();
    (c[0] - 1.0).abs() < 1e-6
        && c[1].abs() < 1e-6
        && c[2].abs() < 1e-6
        && c[3].abs() < 1e-6
        && c[4].abs() < 1e-6
        && (c[5] - 1.0).abs() < 1e-6
        && c[6].abs() < 1e-6
        && c[7].abs() < 1e-6
        && c[8].abs() < 1e-6
        && c[9].abs() < 1e-6
        && (c[10] - 1.0).abs() < 1e-6
        && c[11].abs() < 1e-6
        && (c[15] - 1.0).abs() < 1e-6
}

fn clamp_rect_u32(rect: RectF, width: u32, height: u32) -> Option<[u32; 4]> {
    if rect.is_empty() {
        return None;
    }
    let x0 = rect.x.floor().clamp(0.0, width as f32) as u32;
    let y0 = rect.y.floor().clamp(0.0, height as f32) as u32;
    let x1 = rect.right().ceil().clamp(0.0, width as f32) as u32;
    let y1 = rect.bottom().ceil().clamp(0.0, height as f32) as u32;
    if x1 > x0 && y1 > y0 {
        Some([x0, y0, x1, y1])
    } else {
        None
    }
}

/// Merges whole-pixel rectangles until no two share a pixel, so a frame
/// drawn rectangle by rectangle touches each pixel once.
fn coalesce_pixel_rects(mut rects: Vec<[u32; 4]>) -> Vec<[u32; 4]> {
    loop {
        let mut merged = false;
        let mut i = 0;
        while i < rects.len() {
            let mut j = i + 1;
            while j < rects.len() {
                if intersect_u32(rects[i], rects[j]).is_some() {
                    let [a0, a1, a2, a3] = rects[i];
                    let [b0, b1, b2, b3] = rects.remove(j);
                    rects[i] = [a0.min(b0), a1.min(b1), a2.max(b2), a3.max(b3)];
                    merged = true;
                } else {
                    j += 1;
                }
            }
            i += 1;
        }
        if !merged {
            return rects;
        }
    }
}

fn intersect_u32(a: [u32; 4], b: [u32; 4]) -> Option<[u32; 4]> {
    let x0 = a[0].max(b[0]);
    let y0 = a[1].max(b[1]);
    let x1 = a[2].min(b[2]);
    let y1 = a[3].min(b[3]);
    if x1 > x0 && y1 > y0 {
        Some([x0, y0, x1, y1])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use seeddesk_scene::{
        BoxFill, ColorRgba, CornerSpec, FrameEvalContext, NodeId, NodeKind, RectF, SceneId,
        SceneNode, SceneTree, TileCacheHint, Transform3D,
    };

    use crate::color::{OutputColorTransform, TransferLut};
    use crate::engine::{SceneRenderer, SceneRendererConfig};
    use crate::RenderTier;

    fn translucent(id: u64, bounds: RectF, color: [f32; 4]) -> SceneNode {
        SceneNode::new(
            NodeId(id),
            NodeKind::SdfBox {
                bounds,
                corners: [CornerSpec::Square; 4],
                fill: BoxFill::Solid(ColorRgba(color)),
                border_width: 0.0,
                border_color: ColorRgba::TRANSPARENT,
                shadow: None,
            },
        )
    }

    fn split_boxes(colors: [[f32; 4]; 2]) -> SceneTree {
        let mut tree = SceneTree::new(SceneId(1));
        tree.upsert_node(translucent(1, RectF::new(0.0, 0.0, 10.3, 8.0), colors[0]))
            .unwrap();
        tree.upsert_node(translucent(2, RectF::new(10.6, 0.0, 9.4, 8.0), colors[1]))
            .unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(3),
            NodeKind::Group {
                transform: Transform3D::IDENTITY,
                clip: None,
                opacity: 1.0,
                tile_cache: TileCacheHint::Dynamic,
                children: vec![NodeId(1), NodeId(2)],
            },
        ))
        .unwrap();
        tree.set_root(Some(NodeId(3))).unwrap();
        tree
    }

    /// Damage rectangles apart by less than a pixel round out to rectangles
    /// sharing a pixel column. That column is drawn, blended and colour
    /// transformed once, exactly as a full redraw draws it.
    #[test]
    fn damage_rectangles_sharing_a_pixel_once_rounded_draw_it_once() {
        let ctx = FrameEvalContext::default();
        let config = SceneRendererConfig {
            background: ColorRgba::WHITE,
            output_transform: OutputColorTransform {
                matrix: [[0.9, 0.1, 0.0], [0.0, 0.9, 0.1], [0.1, 0.0, 0.9]],
                encode_luts: Some([
                    TransferLut::compile(|x| x.powf(1.0 / 2.2)),
                    TransferLut::compile(|x| x.powf(1.0 / 2.0)),
                    TransferLut::compile(|x| x.powf(1.0 / 2.4)),
                ]),
                opacity: 1.0,
            },
            ..SceneRendererConfig::default()
        };
        let before = split_boxes([[0.2, 0.4, 0.9, 0.6], [0.9, 0.3, 0.1, 0.6]]);
        let after = split_boxes([[0.1, 0.8, 0.3, 0.6], [0.6, 0.1, 0.7, 0.6]]);

        let mut incremental = SceneRenderer::with_tier(RenderTier::Cpu, config.clone()).unwrap();
        incremental.render_scene(&before, &ctx, [24, 8]).unwrap();
        let frame = incremental.render_scene(&after, &ctx, [24, 8]).unwrap();
        assert!(
            frame.damage.len() >= 2 && frame.damage.iter().all(|r| r.width < 24.0),
            "the frame redraws two separate rectangles: {:?}",
            frame.damage
        );

        let mut full = SceneRenderer::with_tier(RenderTier::Cpu, config).unwrap();
        let reference = full.render_scene(&after, &ctx, [24, 8]).unwrap();
        assert_eq!(
            frame.pixels, reference.pixels,
            "an incremental frame matches a full redraw"
        );
    }

    fn wide_cached_group() -> SceneTree {
        let mut tree = SceneTree::new(SceneId(2));
        tree.upsert_node(translucent(
            1,
            RectF::new(0.0, 0.0, 30.0, 4.0),
            [0.9, 0.2, 0.1, 1.0],
        ))
        .unwrap();
        tree.upsert_node(translucent(
            2,
            RectF::new(0.0, 4.0, 30.0, 4.0),
            [0.1, 0.2, 0.9, 1.0],
        ))
        .unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(3),
            NodeKind::Group {
                transform: Transform3D::IDENTITY,
                clip: None,
                opacity: 1.0,
                tile_cache: TileCacheHint::Cache,
                children: vec![NodeId(1), NodeId(2)],
            },
        ))
        .unwrap();
        tree.set_root(Some(NodeId(3))).unwrap();
        tree
    }

    /// A picture tile rasterized clipped to a narrow output is not served
    /// to a wider one, or to the same output once it grows: the group draws
    /// whole, as a renderer that never cached it draws it.
    #[test]
    fn a_tile_clipped_to_a_smaller_viewport_is_never_served_truncated() {
        let ctx = FrameEvalContext::default();
        let tree = wide_cached_group();
        let mut renderer =
            SceneRenderer::with_tier(RenderTier::Cpu, SceneRendererConfig::default()).unwrap();
        renderer.set_render_target_key(1);
        renderer.render_scene(&tree, &ctx, [16, 8]).unwrap();
        assert_eq!(renderer.tile_cache().stats().entry_count, 1);

        let mut fresh =
            SceneRenderer::with_tier(RenderTier::Cpu, SceneRendererConfig::default()).unwrap();
        let reference = fresh.render_scene(&tree, &ctx, [32, 8]).unwrap();

        renderer.set_render_target_key(2);
        let wider = renderer.render_scene(&tree, &ctx, [32, 8]).unwrap();
        assert_eq!(wider.pixels, reference.pixels, "a wider output");

        renderer.set_render_target_key(3);
        renderer.render_scene(&tree, &ctx, [16, 8]).unwrap();
        let grown = renderer.render_scene(&tree, &ctx, [32, 8]).unwrap();
        assert_eq!(grown.pixels, reference.pixels, "a grown output");

        // An unclipped tile still serves every output it fits.
        let hits = renderer.tile_cache().stats().hits;
        renderer.set_render_target_key(4);
        renderer.render_scene(&tree, &ctx, [32, 8]).unwrap();
        assert_eq!(renderer.tile_cache().stats().hits, hits + 1);
    }
}
