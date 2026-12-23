//! Shared GPU data layouts, scene lowering, and effect prep for Tier 1 (GLES 3.0) and Tier 2
//! (Vulkan). Both tiers run the same `crate::shaders` WGSL, so layouts and batching must stay
//! aligned here.

use bytemuck::{Pod, Zeroable};
use seeddesk_scene::{
    BoxFill, BoxShadow, ColorRgba, CornerSpec, EvaluatedNode, EvaluatedScene, ImageSampling,
    MaterialInput, NodeKind, RectF, ResourceId, SurfaceId, Transform3D, Vertex3D,
};

use crate::atlas::{AtlasRegion, TextureAtlas};
use crate::color::{present_lut_lengths, OutputColorTransform};
use crate::effects::{self, BuiltinEffect, EffectUniforms, FrameInputs, Gate};
use crate::engine::SurfaceAlpha;
use crate::group_layers::{GroupLayer, GroupLayers, LayerStep};
use crate::pass3d::{self, CombinedDeformEffectPlan, CustomPassPlan, Pass3dFrame};
use crate::quality::{AccessibilityOverrides, QualityBudget};

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(crate) struct ScreenUniform {
    pub size: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(crate) struct QuadInstance {
    pub rect: [f32; 4],
    pub clip: [f32; 4],
    pub color: [f32; 4],
    pub source: [f32; 4],
    pub options: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(crate) struct SdfBoxInstance {
    pub rect: [f32; 4],
    pub clip: [f32; 4],
    pub bounds: [f32; 4],
    pub corners: [f32; 4],
    pub fill: [f32; 4],
    pub fill_to: [f32; 4],
    pub gradient: [f32; 4],
    pub options: [f32; 4],
    pub edge: [f32; 4],
    pub glow: [f32; 4],
    pub glow_geometry: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(crate) struct BlurUniform {
    pub screen_size: [f32; 4],
    pub direction: [f32; 4],
    pub bounds: [f32; 4],
    pub corners: [f32; 4],
    pub clip: [f32; 4],
    pub tint: [f32; 4],
    pub source_size: [f32; 4],
}

impl BlurUniform {
    pub(crate) fn horizontal(
        blur_size: [u32; 2],
        viewport: [u32; 2],
        linear_flag: f32,
        op: &BackdropBlurOp,
    ) -> Self {
        Self {
            screen_size: [blur_size[0] as f32, blur_size[1] as f32, 0.0, linear_flag],
            direction: [1.0, 0.0, op.radius, 0.0],
            bounds: op.bounds,
            corners: op.corners,
            clip: op.clip,
            tint: op.tint,
            source_size: [viewport[0] as f32, viewport[1] as f32, op.opacity, 0.0],
        }
    }

    pub(crate) fn vertical(
        viewport: [u32; 2],
        blur_size: [u32; 2],
        downsample: u32,
        linear_flag: f32,
        op: &BackdropBlurOp,
    ) -> Self {
        Self {
            screen_size: [viewport[0] as f32, viewport[1] as f32, 0.0, linear_flag],
            direction: [0.0, 1.0, op.radius / downsample as f32, 1.0],
            bounds: op.bounds,
            corners: op.corners,
            clip: op.clip,
            tint: op.tint,
            source_size: [blur_size[0] as f32, blur_size[1] as f32, op.opacity, 0.0],
        }
    }
}

/// Present pass uniform block, laid out as `PresentParams` in
/// [`crate::shaders::PRESENT_WGSL`].
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(crate) struct PresentUniform {
    pub screen_size: [f32; 4],
    pub row_r: [f32; 4],
    pub row_g: [f32; 4],
    pub row_b: [f32; 4],
    pub lut_len: [f32; 4],
    pub src_region: [f32; 4],
}

impl PresentUniform {
    pub(crate) fn for_output(
        viewport: [u32; 2],
        linear: bool,
        transform: &OutputColorTransform,
    ) -> Self {
        let [width, height] = viewport;
        let m = transform.matrix;
        let lut_len = present_lut_lengths(transform.encode_luts.as_ref());
        Self {
            screen_size: [
                width as f32,
                height as f32,
                0.0,
                if linear { 1.0 } else { 0.0 },
            ],
            row_r: [m[0][0], m[0][1], m[0][2], transform.opacity],
            row_g: [
                m[1][0],
                m[1][1],
                m[1][2],
                if transform.is_identity_srgb() {
                    0.0
                } else {
                    1.0
                },
            ],
            row_b: [
                m[2][0],
                m[2][1],
                m[2][2],
                if transform.encode_luts.is_some() {
                    1.0
                } else {
                    0.0
                },
            ],
            lut_len: [lut_len[0], lut_len[1], lut_len[2], 0.0],
            src_region: [0.0, 0.0, 1.0, 1.0],
        }
    }

    pub(crate) fn straight_encoded_input_region(
        src_size: [u32; 2],
        src_origin: [f32; 2],
        inv_scale: [f32; 2],
        linear: bool,
        opaque: bool,
    ) -> Self {
        let [width, height] = src_size;
        Self {
            screen_size: [
                width as f32,
                height as f32,
                0.0,
                if linear { 1.0 } else { 0.0 },
            ],
            row_r: [1.0, 0.0, 0.0, 1.0],
            row_g: [0.0, 1.0, 0.0, 0.0],
            row_b: [0.0, 0.0, 1.0, 0.0],
            lut_len: [0.0, 0.0, 0.0, if opaque { 1.0 } else { 0.0 }],
            src_region: [src_origin[0], src_origin[1], inv_scale[0], inv_scale[1]],
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TextureRef {
    AtlasPage(usize),
    External(SurfaceId),
    ExternalGpu(SurfaceId),
}

#[derive(Clone, Copy)]
pub(crate) struct ResolvedSurface {
    pub width: u32,
    pub height: u32,
    pub alpha: SurfaceAlpha,
    pub y_inverted: bool,
    pub is_gpu: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct BackdropBlurOp {
    pub bounds: [f32; 4],
    pub corners: [f32; 4],
    pub clip: [f32; 4],
    pub radius: f32,
    pub tint: [f32; 4],
    pub opacity: f32,
}

#[derive(Clone, Copy)]
pub(crate) enum BatchOp {
    Quads {
        first: u32,
        end: u32,
        texture: TextureRef,
    },
    SdfBoxes {
        first: u32,
        end: u32,
    },
    BackdropBlur(BackdropBlurOp),
    Effect {
        node: usize,
        effect: BuiltinEffect,
        still: bool,
        plain: bool,
        opacity: f32,
    },
    CombinedDeformEffect {
        node: usize,
        plan: usize,
        opacity: f32,
    },
    Mesh {
        node: usize,
        opacity: f32,
    },
    CustomPass {
        node: usize,
        plan: usize,
        opacity: f32,
    },
    LayerBegin(GroupLayer),
    /// Composites the innermost group layer onto what it was opened over,
    /// through quad instance `quad`.
    LayerEnd {
        quad: u32,
    },
}

pub(crate) struct LoweredScene<'a> {
    pub quads: Vec<QuadInstance>,
    pub sdfs: Vec<SdfBoxInstance>,
    pub ops: Vec<BatchOp>,
    pub custom_plans: Vec<CustomPassPlan<'a>>,
    pub combined_plans: Vec<CombinedDeformEffectPlan<'a>>,
    pub has_mesh: bool,
    pub needed_resources: Vec<ResourceId>,
}

pub(crate) fn cache_scene_vectors(
    evaluated: &EvaluatedScene,
    atlas: &mut TextureAtlas,
    scale_percent: u16,
    viewport: [u32; 2],
) -> Vec<Vec<(AtlasRegion, RectF)>> {
    let mut stats = crate::vector::VectorCacheStats::default();
    let mut regions = Vec::with_capacity(evaluated.nodes.len());
    let output = RectF::new(0.0, 0.0, viewport[0] as f32, viewport[1] as f32);
    for node in &evaluated.nodes {
        if let NodeKind::VectorPath {
            commands,
            fill,
            stroke,
            fill_rule,
            ..
        } = &node.kind
        {
            let shown = node
                .clip
                .map_or(Some(output), |clip| clip.intersect(output));
            let Some(shown) = shown else {
                regions.push(Vec::new());
                continue;
            };
            match crate::vector::cache_scene_vector_tiles(
                atlas,
                commands,
                *fill,
                *stroke,
                *fill_rule,
                scale_percent,
                visible_in_local(node.world_transform, shown),
                &mut stats,
            ) {
                Ok(tiles) => regions.push(
                    tiles
                        .into_iter()
                        .map(|(cached, local)| (cached.region, local))
                        .collect(),
                ),
                Err(error) => {
                    tracing::debug!(error = %error, "vector path skipped");
                    regions.push(Vec::new());
                }
            }
        } else {
            regions.push(Vec::new());
        }
    }
    regions
}

/// What of `shown`, a rectangle on the output, lies in the local units of a
/// node `transform` places: the bounds of its corners carried back, or `None`
/// where a corner cannot be.
pub(crate) fn visible_in_local(transform: Transform3D, shown: RectF) -> Option<RectF> {
    let corners = [
        [shown.x, shown.y],
        [shown.right(), shown.y],
        [shown.x, shown.bottom()],
        [shown.right(), shown.bottom()],
    ];
    let mut bounds = [
        f32::INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NEG_INFINITY,
    ];
    for [x, y] in corners {
        let [lx, ly] = transform.unproject_xy_to_local_plane(x, y)?;
        if !lx.is_finite() || !ly.is_finite() {
            return None;
        }
        bounds = [
            bounds[0].min(lx),
            bounds[1].min(ly),
            bounds[2].max(lx),
            bounds[3].max(ly),
        ];
    }
    Some(RectF::new(
        bounds[0],
        bounds[1],
        bounds[2] - bounds[0],
        bounds[3] - bounds[1],
    ))
}

/// Sorted, deduplicated external surface IDs referenced by `evaluated`.
pub(crate) fn referenced_surfaces(evaluated: &EvaluatedScene) -> Vec<SurfaceId> {
    let mut needed = Vec::new();
    for node in &evaluated.nodes {
        crate::engine::for_each_referenced_surface(&node.kind, |id| needed.push(id));
    }
    needed.sort_unstable();
    needed.dedup();
    needed
}

pub(crate) fn clip_to_viewport(clip: Option<RectF>, viewport: [u32; 2]) -> [f32; 4] {
    let [width, height] = viewport;
    match clip {
        Some(c) => [
            c.x.max(0.0),
            c.y.max(0.0),
            c.right().min(width as f32),
            c.bottom().min(height as f32),
        ],
        None => [0.0, 0.0, width as f32, height as f32],
    }
}

/// Clamps `source_rect` to `[origin, origin + size]`. When clamped size is non-positive, external
/// surfaces use remaining extent (`trim_default_by_origin = true`) while atlas images use full
/// extent to match Tier 0.
pub(crate) fn clamp_source_rect(
    origin: [u32; 2],
    size: [u32; 2],
    source_rect: RectF,
    trim_default_by_origin: bool,
) -> Option<[u32; 4]> {
    let ox = (source_rect.x.max(0.0).floor() as u32).min(size[0]);
    let oy = (source_rect.y.max(0.0).floor() as u32).min(size[1]);
    let sw = if source_rect.width > 0.0 {
        (source_rect.width.round() as u32).min(size[0].saturating_sub(ox))
    } else if trim_default_by_origin {
        size[0].saturating_sub(ox)
    } else {
        size[0]
    };
    let sh = if source_rect.height > 0.0 {
        (source_rect.height.round() as u32).min(size[1].saturating_sub(oy))
    } else if trim_default_by_origin {
        size[1].saturating_sub(oy)
    } else {
        size[1]
    };
    (sw > 0 && sh > 0).then_some([origin[0] + ox, origin[1] + oy, sw, sh])
}

/// How much `transform` scales lengths in the plane it draws on: the mean of what it does to
/// either axis, exactly 1 for a translation.
pub(crate) fn planar_scale(transform: Transform3D) -> f32 {
    let c = transform.to_cols_array();
    let x = c[0].hypot(c[1]);
    let y = c[4].hypot(c[5]);
    let scale = (x * y).sqrt();
    if scale.is_finite() && scale > 0.0 && (scale - 1.0).abs() > 1e-6 {
        scale
    } else {
        1.0
    }
}

/// `corner` as large again as `scale` makes its box.
pub(crate) fn scaled_corner(corner: CornerSpec, scale: f32) -> CornerSpec {
    if scale == 1.0 {
        return corner;
    }
    match corner {
        CornerSpec::Square => CornerSpec::Square,
        CornerSpec::Radius(r) => CornerSpec::Radius(r * scale),
        CornerSpec::Cut(c) => CornerSpec::Cut(c * scale),
        CornerSpec::Scoop(s) => CornerSpec::Scoop(s * scale),
    }
}

/// Lowers `evaluated` into batched GPU draw operations preserving strict
/// painter's z-order and isolated translucent group layers.
#[allow(clippy::too_many_arguments)]
pub(crate) fn lower_scene<'a>(
    evaluated: &EvaluatedScene,
    viewport: [u32; 2],
    use_fp16: bool,
    scale_percent: u16,
    budget: QualityBudget,
    overrides: AccessibilityOverrides,
    atlas: &mut TextureAtlas,
    vector_regions: &[Vec<(AtlasRegion, RectF)>],
    pass3d_frame: &Pass3dFrame<'a>,
    lookup_surface: impl Fn(SurfaceId) -> Option<ResolvedSurface>,
) -> LoweredScene<'a> {
    let [width, height] = viewport;
    let linear_flag = if use_fp16 { 1.0 } else { 0.0 };
    let full_clip = [0.0, 0.0, width as f32, height as f32];

    let group_layers = GroupLayers::new(evaluated, viewport);
    let mut layer_walk = group_layers.walk();

    let mut quads: Vec<QuadInstance> = Vec::new();
    let mut sdfs: Vec<SdfBoxInstance> = Vec::new();
    let mut ops: Vec<BatchOp> = Vec::new();
    let mut custom_plans: Vec<CustomPassPlan<'a>> = Vec::new();
    let mut combined_plans: Vec<CombinedDeformEffectPlan<'a>> = Vec::new();
    let mut needed_resources: Vec<ResourceId> = Vec::new();
    let mut has_mesh = false;

    let push_quad = |quads: &mut Vec<QuadInstance>,
                     ops: &mut Vec<BatchOp>,
                     inst: QuadInstance,
                     tex: TextureRef| {
        let idx = quads.len() as u32;
        quads.push(inst);
        if let Some(BatchOp::Quads { end, texture, .. }) = ops.last_mut() {
            if *texture == tex {
                *end = idx + 1;
                return;
            }
        }
        ops.push(BatchOp::Quads {
            first: idx,
            end: idx + 1,
            texture: tex,
        });
    };

    let push_sdf =
        |sdfs: &mut Vec<SdfBoxInstance>, ops: &mut Vec<BatchOp>, inst: SdfBoxInstance| {
            let idx = sdfs.len() as u32;
            sdfs.push(inst);
            if let Some(BatchOp::SdfBoxes { end, .. }) = ops.last_mut() {
                *end = idx + 1;
                return;
            }
            ops.push(BatchOp::SdfBoxes {
                first: idx,
                end: idx + 1,
            });
        };

    // A layer composites through the quad pipeline: its premultiplied texels
    // scaled by the group's opacity, read exactly pixel for pixel.
    let push_layer_step =
        |quads: &mut Vec<QuadInstance>, ops: &mut Vec<BatchOp>, step: LayerStep| match step {
            LayerStep::Open(layer) => ops.push(BatchOp::LayerBegin(layer)),
            LayerStep::Close(layer) => {
                let [x0, y0, x1, y1] = layer.rect;
                let opacity = layer.opacity;
                let (color, options) = if use_fp16 {
                    ([opacity; 4], [1.0, 0.0, 2.0, 0.0])
                } else {
                    ([1.0, 1.0, 1.0, opacity], [1.0, 0.0, 0.0, 1.0])
                };
                quads.push(QuadInstance {
                    rect: [x0 as f32, y0 as f32, x1 as f32, y1 as f32],
                    clip: full_clip,
                    color,
                    source: [x0 as f32, y0 as f32, (x1 - x0) as f32, (y1 - y0) as f32],
                    options,
                });
                ops.push(BatchOp::LayerEnd {
                    quad: quads.len() as u32 - 1,
                });
            }
        };

    for (node_idx, node) in evaluated.nodes.iter().enumerate() {
        for step in layer_walk.before(node_idx) {
            push_layer_step(&mut quads, &mut ops, step);
        }
        let opacity = layer_walk.leaf_opacity(node.effective_opacity);
        if overrides.strips_node(&node.kind) || opacity <= 0.0 {
            continue;
        }
        let clip_arr = clip_to_viewport(node.clip, viewport);
        if clip_arr[2] <= clip_arr[0] || clip_arr[3] <= clip_arr[1] {
            continue;
        }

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
                let world_box = node.world_transform.transform_rect_aabb(*bounds);
                // The shader measures corners, border and shadow on the output, so a box
                // a group scales (a world module's drawing on a HiDPI display, a window's
                // zoom) has them scaled with it, as Tier 0 measures them in the box's own
                // space: a circle stays a circle at every scale.
                let scale = planar_scale(node.world_transform);
                let corners = corners.map(|corner| scaled_corner(corner, scale));
                let border_width = border_width * scale;
                let shadow = if budget.allow_shadows { *shadow } else { None }.map(|s| BoxShadow {
                    offset: [s.offset[0] * scale, s.offset[1] * scale],
                    blur_radius: s.blur_radius * scale,
                    spread: s.spread * scale,
                    ..s
                });
                let mut quad_bounds = world_box.expand(1.0);
                let (glow, glow_geom) = if let Some(s) = shadow {
                    if s.color.0[3] > 0.0 {
                        let pad = s.spread.max(0.0) + (s.blur_radius.max(1.0) * 1.5).ceil() + 1.0;
                        quad_bounds = quad_bounds
                            .union(world_box.translate(s.offset[0], s.offset[1]).expand(pad));
                        (
                            s.color.0,
                            [s.offset[0], s.offset[1], s.blur_radius, s.spread],
                        )
                    } else {
                        ([0.0; 4], [0.0; 4])
                    }
                } else {
                    ([0.0; 4], [0.0; 4])
                };

                let (fill_mode, fill_from, fill_to, gradient) = match *fill {
                    BoxFill::Solid(c) => (0.0, c.0, [0.0; 4], [0.0; 4]),
                    BoxFill::LinearGradient {
                        start,
                        end,
                        from,
                        to,
                    } => (1.0, from.0, to.0, [start[0], start[1], end[0], end[1]]),
                    BoxFill::RadialGradient {
                        center,
                        radius,
                        from,
                        to,
                    } => (2.0, from.0, to.0, [center[0], center[1], radius, 0.0]),
                };

                push_sdf(
                    &mut sdfs,
                    &mut ops,
                    SdfBoxInstance {
                        rect: [
                            quad_bounds.x,
                            quad_bounds.y,
                            quad_bounds.right(),
                            quad_bounds.bottom(),
                        ],
                        clip: clip_arr,
                        bounds: [
                            world_box.x,
                            world_box.y,
                            world_box.right(),
                            world_box.bottom(),
                        ],
                        corners: corners.map(|c| c.to_signed_f32()),
                        fill: fill_from,
                        fill_to,
                        gradient,
                        options: [fill_mode, border_width.max(0.0), linear_flag, opacity],
                        edge: border_color.0,
                        glow,
                        glow_geometry: glow_geom,
                    },
                );
            }
            NodeKind::SolidRuns { runs, .. } => {
                // Each run is the square, solid, borderless `SdfBox` it stands
                // for, in the same batch of boxes.
                for run in runs {
                    let world_box = node.world_transform.transform_rect_aabb(run.rect);
                    let quad_bounds = world_box.expand(1.0);
                    push_sdf(
                        &mut sdfs,
                        &mut ops,
                        SdfBoxInstance {
                            rect: [
                                quad_bounds.x,
                                quad_bounds.y,
                                quad_bounds.right(),
                                quad_bounds.bottom(),
                            ],
                            clip: clip_arr,
                            bounds: [
                                world_box.x,
                                world_box.y,
                                world_box.right(),
                                world_box.bottom(),
                            ],
                            corners: [CornerSpec::Square; 4].map(|c| c.to_signed_f32()),
                            fill: run.straight_color().0,
                            fill_to: [0.0; 4],
                            gradient: [0.0; 4],
                            options: [0.0, 0.0, linear_flag, opacity],
                            edge: ColorRgba::TRANSPARENT.0,
                            glow: [0.0; 4],
                            glow_geometry: [0.0; 4],
                        },
                    );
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
                let mut glyph_color = color.0;
                glyph_color[3] *= opacity;
                for glyph in glyphs {
                    let pen = [origin[0] + glyph.x, origin[1] + glyph.y];
                    let Some((entry, local_rect)) = atlas.place_glyph(
                        *font_id,
                        glyph.glyph_id,
                        *font_size_px,
                        pen,
                        scale_percent,
                    ) else {
                        continue;
                    };
                    let dst = node.world_transform.transform_rect_aabb(local_rect);
                    push_quad(
                        &mut quads,
                        &mut ops,
                        QuadInstance {
                            rect: [dst.x, dst.y, dst.right(), dst.bottom()],
                            clip: clip_arr,
                            color: glyph_color,
                            source: [
                                entry.region.x as f32,
                                entry.region.y as f32,
                                entry.region.width as f32,
                                entry.region.height as f32,
                            ],
                            options: [1.0, 0.0, linear_flag, 0.0],
                        },
                        TextureRef::AtlasPage(entry.region.page),
                    );
                }
            }
            NodeKind::Image {
                bounds,
                source_rect,
                resource_id,
                tint,
                sampling,
            } => {
                let Some(region) = atlas.get_image(*resource_id) else {
                    continue;
                };
                let Some([sx, sy, sw, sh]) = clamp_source_rect(
                    [region.x, region.y],
                    [region.width, region.height],
                    *source_rect,
                    false,
                ) else {
                    continue;
                };
                let dst = node.world_transform.transform_rect_aabb(*bounds);
                let mut color = tint.0;
                color[3] *= opacity;
                let sample_mode = match sampling {
                    ImageSampling::ExactBox => 1.0,
                    ImageSampling::Bilinear => 2.0,
                };
                let premultiplied = if atlas.image_is_premultiplied(*resource_id) {
                    1.0
                } else {
                    0.0
                };
                push_quad(
                    &mut quads,
                    &mut ops,
                    QuadInstance {
                        rect: [dst.x, dst.y, dst.right(), dst.bottom()],
                        clip: clip_arr,
                        color,
                        source: [sx as f32, sy as f32, sw as f32, sh as f32],
                        options: [sample_mode, 0.0, linear_flag, premultiplied],
                    },
                    TextureRef::AtlasPage(region.page),
                );
            }
            NodeKind::VectorPath { .. } => {
                for &(region, local) in &vector_regions[node_idx] {
                    let dst = node.world_transform.transform_rect_aabb(local);
                    push_quad(
                        &mut quads,
                        &mut ops,
                        QuadInstance {
                            rect: [dst.x, dst.y, dst.right(), dst.bottom()],
                            clip: clip_arr,
                            color: [1.0, 1.0, 1.0, opacity],
                            source: [
                                region.x as f32,
                                region.y as f32,
                                region.width as f32,
                                region.height as f32,
                            ],
                            options: [1.0, 0.0, linear_flag, 1.0],
                        },
                        TextureRef::AtlasPage(region.page),
                    );
                }
            }
            NodeKind::ExternalSurface {
                bounds,
                surface_id,
                source_rect,
                ..
            } => {
                let Some(surf) = lookup_surface(*surface_id) else {
                    continue;
                };
                if surf.width == 0 || surf.height == 0 {
                    continue;
                }
                let Some([sx, sy, sw, sh]) =
                    clamp_source_rect([0, 0], [surf.width, surf.height], *source_rect, true)
                else {
                    continue;
                };
                let tex_sy = if surf.y_inverted {
                    surf.height.saturating_sub(sy.saturating_add(sh))
                } else {
                    sy
                };
                let y_inv_flag = if surf.y_inverted { 1.0 } else { 0.0 };
                let dst = node.world_transform.transform_rect_aabb(*bounds);
                let tex_ref = if surf.is_gpu {
                    TextureRef::ExternalGpu(*surface_id)
                } else {
                    TextureRef::External(*surface_id)
                };
                push_quad(
                    &mut quads,
                    &mut ops,
                    QuadInstance {
                        rect: [dst.x, dst.y, dst.right(), dst.bottom()],
                        clip: clip_arr,
                        color: [1.0, 1.0, 1.0, opacity],
                        source: [sx as f32, tex_sy as f32, sw as f32, sh as f32],
                        options: [2.0, y_inv_flag, linear_flag, surf.alpha.shader_flag()],
                    },
                    tex_ref,
                );
            }
            NodeKind::BackdropBlur {
                bounds,
                corners,
                blur_radius,
                tint,
            } => {
                if budget.allow_backdrop_blur {
                    let wb = node.world_transform.transform_rect_aabb(*bounds);
                    ops.push(BatchOp::BackdropBlur(BackdropBlurOp {
                        bounds: [wb.x, wb.y, wb.right(), wb.bottom()],
                        corners: corners.map(|c| {
                            scaled_corner(c, planar_scale(node.world_transform)).to_signed_f32()
                        }),
                        clip: clip_arr,
                        radius: blur_radius.max(0.0),
                        tint: tint.0,
                        opacity,
                    }));
                }
            }
            NodeKind::Mesh3D { .. } if effects::builtin_of(&node.kind).is_some() => {
                let plain = effects::gate(BuiltinEffect::Deform, overrides) == Gate::Plain;
                if !plain && node.surface_effect.is_some() {
                    if let Some(plan) = pass3d::plan_combined_deform_effect(
                        node,
                        pass3d_frame.registry,
                        budget,
                        overrides,
                    ) {
                        ops.push(BatchOp::CombinedDeformEffect {
                            node: node_idx,
                            plan: combined_plans.len(),
                            opacity,
                        });
                        combined_plans.push(plan);
                        continue;
                    }
                }
                ops.push(BatchOp::Effect {
                    node: node_idx,
                    effect: BuiltinEffect::Deform,
                    still: false,
                    plain,
                    opacity,
                });
            }
            NodeKind::Mesh3D {
                vertices,
                indices,
                material,
                ..
            } => {
                if !pass3d::valid_triangles(indices, vertices.len()).is_empty() {
                    has_mesh = true;
                    needed_resources.extend(material.albedo_texture);
                    needed_resources.extend(material.normal_texture);
                    ops.push(BatchOp::Mesh {
                        node: node_idx,
                        opacity,
                    });
                }
            }
            NodeKind::MaterialPass { inputs, .. } => {
                if let Some((effect, still)) = effects::builtin_of(&node.kind) {
                    let gate =
                        effects::budgeted_gate(effect, overrides, budget.allow_material_passes);
                    if gate != Gate::Skip {
                        if let Some(res_id) = effects::resource_input(inputs) {
                            needed_resources.push(res_id);
                        }
                        ops.push(BatchOp::Effect {
                            node: node_idx,
                            effect,
                            still,
                            plain: gate == Gate::Plain,
                            opacity,
                        });
                    }
                } else if let Some(plan) =
                    pass3d::plan_custom_pass(node, pass3d_frame.registry, budget, viewport)
                {
                    for input in plan.inputs.iter().take(2) {
                        if let MaterialInput::Resource(id) = input {
                            needed_resources.push(*id);
                        }
                    }
                    ops.push(BatchOp::CustomPass {
                        node: node_idx,
                        plan: custom_plans.len(),
                        opacity,
                    });
                    custom_plans.push(plan);
                }
            }
        }
    }

    for step in layer_walk.finish() {
        push_layer_step(&mut quads, &mut ops, step);
    }

    LoweredScene {
        quads,
        sdfs,
        ops,
        custom_plans,
        combined_plans,
        has_mesh,
        needed_resources,
    }
}

pub(crate) fn custom_pass_quad(
    plan: &CustomPassPlan<'_>,
    opacity: f32,
    clip: [f32; 4],
    linear_flag: f32,
) -> Option<QuadInstance> {
    let part = plan.shown()?;
    let [sx, sy, sw, sh] = part.source;
    let dest = part.dest;
    Some(QuadInstance {
        rect: [dest.x, dest.y, dest.right(), dest.bottom()],
        clip,
        color: [1.0, 1.0, 1.0, opacity],
        source: [sx as f32, sy as f32, sw as f32, sh as f32],
        options: [
            if plan.one_to_one() { 1.0 } else { 2.0 },
            0.0,
            linear_flag,
            0.0,
        ],
    })
}

pub(crate) struct PreparedEffect {
    pub uniforms: EffectUniforms,
    pub surface: Option<SurfaceId>,
    pub resource: Option<ResourceId>,
    pub mesh: Option<(Vec<Vertex3D>, Vec<u32>)>,
}

/// Prepares the shared [`EffectUniforms`] and optional deformed mesh geometry
/// for one built-in effect node on either GPU tier.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_effect(
    node: &EvaluatedNode,
    opacity: f32,
    still: bool,
    plain: bool,
    viewport: [u32; 2],
    use_fp16: bool,
    clip: [f32; 4],
    frame: &FrameInputs,
    flip_uv_y: impl FnOnce(Option<SurfaceId>) -> bool,
) -> Option<PreparedEffect> {
    let [width, height] = viewport;
    let opacity = opacity.clamp(0.0, 1.0);
    let mut uniforms = EffectUniforms {
        target: [
            width as f32,
            height as f32,
            0.0,
            if use_fp16 { 1.0 } else { 0.0 },
        ],
        clip,
        ..EffectUniforms::default()
    };
    let mut surface = None;
    let mut resource = None;
    let mut mesh = None;
    match &node.kind {
        NodeKind::MaterialPass {
            bounds,
            uniforms: params,
            inputs,
            ..
        } => {
            let world = node.world_transform.transform_rect_aabb(*bounds);
            uniforms.set_params(*params);
            uniforms.quad = [world.x, world.y, world.right(), world.bottom()];
            uniforms.rect = [world.x, world.y, world.width, world.height];
            let source = effects::surface_input(inputs);
            resource = effects::resource_input(inputs);
            uniforms.clock = [
                frame.clock(still),
                frame.progress_of(source),
                opacity,
                if plain { 1.0 } else { 0.0 },
            ];
        }
        NodeKind::Mesh3D {
            vertices,
            indices,
            material,
            ..
        } => {
            let deform_sid = effects::deform::surface_of(material);
            let flip = flip_uv_y(deform_sid);
            let placed: Vec<Vertex3D> = vertices
                .iter()
                .map(|vertex| {
                    let (at, shade) = if plain {
                        ([vertex.normal[0], vertex.normal[1]], 0.0)
                    } else {
                        ([vertex.pos[0], vertex.pos[1]], vertex.pos[2])
                    };
                    let [x, y, _] = node.world_transform.transform_point(at[0], at[1], 0.0);
                    Vertex3D {
                        pos: [x, y, shade],
                        normal: vertex.normal,
                        uv: [
                            vertex.uv[0],
                            if flip {
                                1.0 - vertex.uv[1]
                            } else {
                                vertex.uv[1]
                            },
                        ],
                    }
                })
                .collect();
            let valid: Vec<u32> = indices
                .as_chunks::<3>()
                .0
                .iter()
                .filter(|tri| tri.iter().all(|i| (*i as usize) < placed.len()))
                .flatten()
                .copied()
                .collect();
            if valid.is_empty() {
                return None;
            }
            uniforms.clock = [0.0, 1.0, opacity, 0.0];
            surface = deform_sid;
            mesh = Some((placed, valid));
        }
        _ => return None,
    }
    Some(PreparedEffect {
        uniforms,
        surface,
        resource,
        mesh,
    })
}

/// Prepares [`EffectUniforms`] and vertex geometry for the `Deform` stage of a combined
/// `Deform` + `WindowEffect` pass, mapping pass-space UVs onto the bounded offscreen image.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_combined_deform_mesh(
    node: &EvaluatedNode,
    plan: &CombinedDeformEffectPlan<'_>,
    opacity: f32,
    viewport: [u32; 2],
    use_fp16: bool,
    clip: [f32; 4],
) -> Option<PreparedEffect> {
    let NodeKind::Mesh3D {
        vertices, indices, ..
    } = &node.kind
    else {
        return None;
    };
    let [width, height] = viewport;
    let [pw, ph] = plan.target_size;
    let placed: Vec<Vertex3D> = vertices
        .iter()
        .map(|vertex| {
            let [x, y, _] = node
                .world_transform
                .transform_point(vertex.pos[0], vertex.pos[1], 0.0);
            Vertex3D {
                pos: [x, y, vertex.pos[2]],
                normal: vertex.normal,
                uv: [
                    plan.uv_offset[0] + vertex.uv[0] * plan.uv_scale[0],
                    plan.uv_offset[1] + vertex.uv[1] * plan.uv_scale[1],
                ],
            }
        })
        .collect();
    let valid: Vec<u32> = indices
        .as_chunks::<3>()
        .0
        .iter()
        .filter(|tri| tri.iter().all(|i| (*i as usize) < placed.len()))
        .flatten()
        .copied()
        .collect();
    if valid.is_empty() {
        return None;
    }
    let uniforms = EffectUniforms {
        target: [
            width as f32,
            height as f32,
            0.0,
            if use_fp16 { 1.0 } else { 0.0 },
        ],
        clip,
        clock: [0.0, 1.0, opacity.clamp(0.0, 1.0), 0.0],
        source: [pw as f32, ph as f32, 0.0, 0.0],
        flags: [1.0, 0.0, SurfaceAlpha::Straight.shader_flag(), 0.0],
        ..EffectUniforms::default()
    };
    Some(PreparedEffect {
        uniforms,
        surface: Some(plan.surface_id),
        resource: None,
        mesh: Some((placed, valid)),
    })
}
