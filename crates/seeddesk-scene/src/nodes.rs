//! Retained scene node types, budgets, geometry helpers, and validation.

use serde::{Deserialize, Serialize};

use crate::{
    AnimationBinding, AnimationTrack, ColorRgba, ControlAnchor, Keyframe, NodeId, RectF,
    SceneError, ShownTextMeta, Transform3D, VectorPathCommand,
};

/// Resource limits on retained scenes and delta batches; defaults protect the render daemon from
/// malformed or hostile clients and untrusted Theme Bundles 2.0.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SceneBudget {
    pub max_nodes: usize,
    pub max_depth: usize,
    pub max_glyphs_per_run: usize,
    pub max_vector_commands: usize,
    pub max_mesh_vertices: usize,
    pub max_mesh_indices: usize,
    pub max_animations_per_node: usize,
    pub max_delta_bytes: usize,
    /// The most a retained tree may hold, counted by [`SceneNode::approx_bytes`].
    /// The other limits bound one node or one batch; this bounds what many
    /// batches pile up.
    pub max_total_bytes: usize,
}

impl Default for SceneBudget {
    fn default() -> Self {
        Self {
            max_nodes: 16_384,
            max_depth: 64,
            max_glyphs_per_run: 16_384,
            max_vector_commands: 32_768,
            max_mesh_vertices: 65_536,
            max_mesh_indices: 196_608,
            max_animations_per_node: 32,
            max_delta_bytes: 4 * 1024 * 1024,
            max_total_bytes: 256 * 1024 * 1024,
        }
    }
}

/// An opaque texture or atlas resource identifier within a scene session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ResourceId(pub u64);

/// An external Wayland or compositor surface identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SurfaceId(pub u64);

/// A compiled WGSL material or pass shader identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ShaderId(pub u64);

/// Advisory tile-caching policy for a group subtree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TileCacheHint {
    #[default]
    Auto,
    Cache,
    Dynamic,
}

/// Offset matching canvas.wgsl signed corner packing: >0 radius, (-offset..0) cut, <-offset scoop.
pub const SCOOP_ENCODING_OFFSET: f32 = 65536.0;

/// The shape of one corner of an SDF box or rounded clip, clockwise from top-left.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum CornerSpec {
    #[default]
    Square,
    Radius(f32),
    Cut(f32),
    Scoop(f32),
}

impl CornerSpec {
    /// Encodes the corner as a signed scalar matching `canvas.wgsl`: `> 0` rounded radius, `0`
    /// square, `(-SCOOP_ENCODING_OFFSET, 0)` chamfered cut, `< -SCOOP_ENCODING_OFFSET` concave
    /// scoop.
    pub fn to_signed_f32(self) -> f32 {
        match self {
            Self::Square => 0.0,
            Self::Radius(r) => r,
            Self::Cut(c) => -c,
            Self::Scoop(s) if s > 0.0 => -(s + SCOOP_ENCODING_OFFSET),
            Self::Scoop(_) => 0.0,
        }
    }

    pub(crate) fn validate(self) -> Result<(), SceneError> {
        match self {
            Self::Square => Ok(()),
            Self::Radius(r) => check_non_negative(r, "corner.radius"),
            Self::Cut(c) => check_non_negative(c, "corner.cut"),
            Self::Scoop(s) => check_non_negative(s, "corner.scoop"),
        }
    }
}

/// A clip applied in a group's local coordinate space.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum ClipShape {
    Rect(RectF),
    RoundedRect {
        rect: RectF,
        corners: [CornerSpec; 4],
    },
}

impl ClipShape {
    pub fn bounds(self) -> RectF {
        match self {
            Self::Rect(rect) | Self::RoundedRect { rect, .. } => rect,
        }
    }

    pub fn contains(self, x: f32, y: f32) -> bool {
        match self {
            Self::Rect(rect) => rect.contains(x, y),
            Self::RoundedRect { rect, corners } => {
                rect.contains(x, y) && sdf_box_distance(rect, corners, [x, y]) <= 0.0
            }
        }
    }

    pub(crate) fn validate(self) -> Result<(), SceneError> {
        match self {
            Self::Rect(rect) => rect.validate("clip.rect"),
            Self::RoundedRect { rect, corners } => {
                rect.validate("clip.rect")?;
                for corner in corners {
                    corner.validate()?;
                }
                Ok(())
            }
        }
    }
}

/// Fill style for an [`NodeKind::SdfBox`], matching `canvas.wgsl` and `reference.rs`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum BoxFill {
    Solid(ColorRgba),
    LinearGradient {
        start: [f32; 2],
        end: [f32; 2],
        from: ColorRgba,
        to: ColorRgba,
    },
    RadialGradient {
        center: [f32; 2],
        radius: f32,
        from: ColorRgba,
        to: ColorRgba,
    },
}

impl BoxFill {
    pub(crate) fn validate(self) -> Result<(), SceneError> {
        match self {
            Self::Solid(color) => color.validate("box_fill.solid"),
            Self::LinearGradient {
                start,
                end,
                from,
                to,
            } => {
                check_vec2(start, "box_fill.linear.start")?;
                check_vec2(end, "box_fill.linear.end")?;
                from.validate("box_fill.linear.from")?;
                to.validate("box_fill.linear.to")
            }
            Self::RadialGradient {
                center,
                radius,
                from,
                to,
            } => {
                check_vec2(center, "box_fill.radial.center")?;
                check_non_negative(radius, "box_fill.radial.radius")?;
                from.validate("box_fill.radial.from")?;
                to.validate("box_fill.radial.to")
            }
        }
    }
}

/// Analytical outer shadow or glow for an [`NodeKind::SdfBox`].
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct BoxShadow {
    pub offset: [f32; 2],
    pub blur_radius: f32,
    pub spread: f32,
    pub color: ColorRgba,
}

impl BoxShadow {
    pub(crate) fn validate(self) -> Result<(), SceneError> {
        check_vec2(self.offset, "box_shadow.offset")?;
        check_non_negative(self.blur_radius, "box_shadow.blur_radius")?;
        check_finite(self.spread, "box_shadow.spread")?;
        self.color.validate("box_shadow.color")
    }
}

pub const MAX_SOLID_RUNS_PER_NODE: usize = 4096;

/// The most ordinary window wall rectangles one [`NodeKind::WaveField`] node carries.
pub const MAX_WAVE_FIELD_WALLS: usize = 256;

/// The most ordinary window mirror rectangles one [`NodeKind::Optics`] node carries.
pub const MAX_OPTICS_WALLS: usize = 24;

/// The most altitude bands one [`NodeKind::ContourChart`] node carries.
pub const MAX_CONTOUR_CHART_BANDS: usize = 10;

/// The most window influence rectangles one [`NodeKind::ContourChart`] node carries.
pub const MAX_CONTOUR_CHART_WALLS: usize = 16;

/// The most dipole pairs (one per ordinary window) one [`NodeKind::MagneticField`] node carries.
pub const MAX_MAGNETIC_DIPOLES: usize = 8;

/// One altitude colour band of a [`NodeKind::ContourChart`].
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContourBand {
    /// Lower edge of the band (`-48.0..=144.0`; `0.0` is the coastline).
    pub level: f32,
    pub fill: ColorRgba,
}

impl ContourBand {
    pub(crate) fn validate(self) -> Result<(), SceneError> {
        check_finite(self.level, "contour_band.level")?;
        if !(-48.0..=144.0).contains(&self.level) {
            return Err(SceneError::InvalidGeometry {
                field: "contour_band.level",
            });
        }
        self.fill.validate("contour_band.fill")
    }
}

/// One window's opposing north/south poles in a [`NodeKind::MagneticField`], in
/// output-local logical coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct MagneticDipole {
    pub north: [f32; 2],
    pub south: [f32; 2],
}

impl MagneticDipole {
    pub(crate) fn validate(self) -> Result<(), SceneError> {
        check_vec2(self.north, "magnetic_dipole.north")?;
        check_vec2(self.south, "magnetic_dipole.south")
    }
}

/// One axis-aligned rectangle of a [`NodeKind::SolidRuns`], filled with one
/// premultiplied 8-bit colour: what an anti-aliased coverage run is.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SolidRun {
    pub rect: RectF,
    pub rgba: [u8; 4],
}

impl SolidRun {
    /// This run's colour as straight alpha, as an [`BoxFill::Solid`] takes it.
    #[must_use]
    pub fn straight_color(self) -> ColorRgba {
        let a = f32::from(self.rgba[3]) / 255.0;
        if a <= 0.0 {
            return ColorRgba::TRANSPARENT;
        }
        ColorRgba([
            (f32::from(self.rgba[0]) / 255.0 / a).clamp(0.0, 1.0),
            (f32::from(self.rgba[1]) / 255.0 / a).clamp(0.0, 1.0),
            (f32::from(self.rgba[2]) / 255.0 / a).clamp(0.0, 1.0),
            a.clamp(0.0, 1.0),
        ])
    }

    pub(crate) fn validate(self) -> Result<(), SceneError> {
        self.rect.validate("solid_run.rect")?;
        let [red, green, blue, alpha] = self.rgba;
        if red.max(green).max(blue) > alpha {
            return Err(SceneError::NotPremultiplied {
                field: "solid_run.rgba",
            });
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PositionedGlyph {
    pub glyph_id: u32,
    pub x: f32,
    pub y: f32,
    pub advance: f32,
}

impl PositionedGlyph {
    pub(crate) fn validate(self) -> Result<(), SceneError> {
        check_finite(self.x, "glyph.x")?;
        check_finite(self.y, "glyph.y")?;
        check_finite(self.advance, "glyph.advance")
    }
}

/// Host-owned copyable-text metadata carried alongside a [`NodeKind::GlyphRun`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ShownLine {
    pub text: String,
    pub baseline: f32,
    pub bounds: RectF,
    pub language: Option<String>,
}

impl ShownLine {
    pub(crate) fn validate(&self) -> Result<(), SceneError> {
        check_finite(self.baseline, "shown_line.baseline")?;
        self.bounds.validate("shown_line.bounds")
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FillRule {
    #[default]
    NonZero,
    EvenOdd,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum VectorFill {
    Solid(ColorRgba),
    LinearGradient {
        start: [f32; 2],
        end: [f32; 2],
        from: ColorRgba,
        to: ColorRgba,
    },
    RadialGradient {
        center: [f32; 2],
        radius: f32,
        from: ColorRgba,
        to: ColorRgba,
    },
}

impl VectorFill {
    pub(crate) fn validate(self) -> Result<(), SceneError> {
        match self {
            Self::Solid(color) => color.validate("vector_fill.solid"),
            Self::LinearGradient {
                start,
                end,
                from,
                to,
            } => {
                check_vec2(start, "vector_fill.linear.start")?;
                check_vec2(end, "vector_fill.linear.end")?;
                from.validate("vector_fill.linear.from")?;
                to.validate("vector_fill.linear.to")
            }
            Self::RadialGradient {
                center,
                radius,
                from,
                to,
            } => {
                check_vec2(center, "vector_fill.radial.center")?;
                check_non_negative(radius, "vector_fill.radial.radius")?;
                from.validate("vector_fill.radial.from")?;
                to.validate("vector_fill.radial.to")
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StrokeCap {
    #[default]
    Butt,
    Round,
    Square,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StrokeJoin {
    #[default]
    Miter,
    Round,
    Bevel,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct VectorStroke {
    pub color: ColorRgba,
    pub width: f32,
    pub cap: StrokeCap,
    pub join: StrokeJoin,
    pub miter_limit: f32,
}

impl VectorStroke {
    pub(crate) fn validate(self) -> Result<(), SceneError> {
        self.color.validate("vector_stroke.color")?;
        check_non_negative(self.width, "vector_stroke.width")?;
        check_non_negative(self.miter_limit, "vector_stroke.miter_limit")
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ImageSampling {
    /// Exact integer-span box filtering matching `canvas.wgsl`.
    #[default]
    ExactBox,
    Bilinear,
}

#[repr(C)]
#[derive(
    Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable, Serialize, Deserialize,
)]
pub struct Vertex3D {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
}

impl Vertex3D {
    pub(crate) fn validate(self) -> Result<(), SceneError> {
        check_vec3(self.pos, "vertex3d.pos")?;
        check_vec3(self.normal, "vertex3d.normal")?;
        check_vec2(self.uv, "vertex3d.uv")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct MaterialRef {
    pub shader_id: Option<ShaderId>,
    pub base_color: ColorRgba,
    pub roughness: f32,
    pub metallic: f32,
    pub albedo_texture: Option<ResourceId>,
    pub normal_texture: Option<ResourceId>,
}

impl Default for MaterialRef {
    fn default() -> Self {
        Self {
            shader_id: None,
            base_color: ColorRgba::WHITE,
            roughness: 0.5,
            metallic: 0.0,
            albedo_texture: None,
            normal_texture: None,
        }
    }
}

impl MaterialRef {
    pub fn solid(base_color: ColorRgba) -> Self {
        Self {
            base_color,
            ..Self::default()
        }
    }

    pub(crate) fn validate(self) -> Result<(), SceneError> {
        self.base_color.validate("material.base_color")?;
        check_unit_interval(self.roughness, "material.roughness")?;
        check_unit_interval(self.metallic, "material.metallic")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum LightSource {
    Directional {
        direction: [f32; 3],
        color: ColorRgba,
        intensity: f32,
    },
    Point {
        position: [f32; 3],
        color: ColorRgba,
        intensity: f32,
        radius: f32,
    },
    PointerBound {
        z_height: f32,
        color: ColorRgba,
        intensity: f32,
        radius: f32,
    },
}

impl LightSource {
    pub(crate) fn validate(self) -> Result<(), SceneError> {
        match self {
            Self::Directional {
                direction,
                color,
                intensity,
            } => {
                check_vec3(direction, "light.directional.direction")?;
                color.validate("light.directional.color")?;
                check_non_negative(intensity, "light.directional.intensity")
            }
            Self::Point {
                position,
                color,
                intensity,
                radius,
            } => {
                check_vec3(position, "light.point.position")?;
                color.validate("light.point.color")?;
                check_non_negative(intensity, "light.point.intensity")?;
                check_non_negative(radius, "light.point.radius")
            }
            Self::PointerBound {
                z_height,
                color,
                intensity,
                radius,
            } => {
                check_finite(z_height, "light.pointer_bound.z_height")?;
                color.validate("light.pointer_bound.color")?;
                check_non_negative(intensity, "light.pointer_bound.intensity")?;
                check_non_negative(radius, "light.pointer_bound.radius")
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MaterialInput {
    Resource(ResourceId),
    Surface(SurfaceId),
    Backdrop,
    PingPong(u64),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SourceLocation {
    pub file: String,
    pub line: u32,
    pub col: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum NodeKind {
    Group {
        transform: Transform3D,
        clip: Option<ClipShape>,
        opacity: f32,
        tile_cache: TileCacheHint,
        children: Vec<NodeId>,
    },
    SdfBox {
        bounds: RectF,
        corners: [CornerSpec; 4],
        fill: BoxFill,
        border_width: f32,
        border_color: ColorRgba,
        shadow: Option<BoxShadow>,
    },
    GlyphRun {
        bounds: RectF,
        origin: [f32; 2],
        color: ColorRgba,
        font_id: u32,
        font_size_px: f32,
        glyphs: Vec<PositionedGlyph>,
        shown_line: Option<ShownLine>,
    },
    VectorPath {
        bounds: RectF,
        commands: Vec<VectorPathCommand>,
        fill: Option<VectorFill>,
        stroke: Option<VectorStroke>,
        fill_rule: FillRule,
    },
    Image {
        bounds: RectF,
        source_rect: RectF,
        resource_id: ResourceId,
        tint: ColorRgba,
        sampling: ImageSampling,
    },
    ExternalSurface {
        bounds: RectF,
        surface_id: SurfaceId,
        buffer_id: u64,
        source_rect: RectF,
        opacity: f32,
        color_description_id: Option<u64>,
    },
    Mesh3D {
        bounds: RectF,
        vertices: Vec<Vertex3D>,
        indices: Vec<u32>,
        material: MaterialRef,
        lights: Vec<LightSource>,
    },
    MaterialPass {
        bounds: RectF,
        shader_id: ShaderId,
        uniforms: [f32; 16],
        inputs: Vec<MaterialInput>,
        ping_pong_id: Option<u64>,
        quality_cost: u16,
    },
    BackdropBlur {
        bounds: RectF,
        corners: [CornerSpec; 4],
        blur_radius: f32,
        tint: ColorRgba,
    },
    ControlAnchorNode {
        control_id: String,
        role: String,
        name: String,
        bounds: RectF,
        source: Option<SourceLocation>,
    },
    /// Paints ordered solid rectangles (e.g. AA coverage runs for shell text, marks, and pictures)
    /// as one node instead of one per run; `bounds` covers every rectangle.
    SolidRuns { bounds: RectF, runs: Vec<SolidRun> },
    /// A GPU-simulated reactive water surface displaced by ordinary window
    /// boundaries (`walls`, clipped to `bounds`). Simulated and shaded inside
    /// the renderer at native display resolution, settling to idle once damped.
    WaveField {
        bounds: RectF,
        base: ColorRgba,
        crest: ColorRgba,
        swell: ColorRgba,
        trough: ColorRgba,
        speed: f32,
        damping: f32,
        displacement: f32,
        walls: Vec<RectF>,
    },
    /// GPU/CPU-rendered dispersed prism beams and window-edge mirror reflections
    /// for a built-in optical bench theme, bounded to one output (`bounds`) with
    /// output-local logical mirror rectangles (`walls`).
    Optics {
        bounds: RectF,
        centre: [u16; 2],
        height: u16,
        apex: u8,
        rise: u8,
        red_index: u16,
        dispersion: u16,
        bounces: u8,
        warm: ColorRgba,
        walls: Vec<RectF>,
    },
    /// A GPU-shaded nautical contour chart whose elevation rises smoothly around
    /// ordinary visible windows (`walls`, output-local logical coordinates),
    /// shaded analytically at native display resolution.
    ContourChart {
        bounds: RectF,
        /// Extra influence radius as a percent of the shorter display side (`12..=48`).
        reach: f32,
        /// Coordinate-grid warp roughness (`0..=100`).
        roughness: f32,
        deep: ColorRgba,
        ink: ColorRgba,
        coast: ColorRgba,
        bands: Vec<ContourBand>,
        walls: Vec<RectF>,
    },
    /// A GPU-shaded magnetic field under smoky glass with native-resolution iron
    /// filings and glowing flux ribbons driven by ordinary window dipoles.
    MagneticField {
        bounds: RectF,
        /// Filing grid spacing in logical pixels (`10..=24`).
        pitch: f32,
        /// Pole softening core radius in logical pixels (`8..=48`).
        core: f32,
        /// Field strength in percent (`25..=200`).
        strength: f32,
        /// Integration step in logical pixels (`2..=32`) for flux tracing.
        step: f32,
        glass: ColorRgba,
        iron: ColorRgba,
        filament: ColorRgba,
        dipoles: Vec<MagneticDipole>,
    },
}

impl NodeKind {
    pub fn local_bounds(&self) -> Option<RectF> {
        match self {
            Self::Group { .. } => None,
            Self::SdfBox { bounds, .. }
            | Self::GlyphRun { bounds, .. }
            | Self::VectorPath { bounds, .. }
            | Self::Image { bounds, .. }
            | Self::ExternalSurface { bounds, .. }
            | Self::Mesh3D { bounds, .. }
            | Self::MaterialPass { bounds, .. }
            | Self::BackdropBlur { bounds, .. }
            | Self::ControlAnchorNode { bounds, .. }
            | Self::SolidRuns { bounds, .. }
            | Self::WaveField { bounds, .. }
            | Self::Optics { bounds, .. }
            | Self::ContourChart { bounds, .. }
            | Self::MagneticField { bounds, .. } => Some(*bounds),
        }
    }

    pub(crate) fn local_bounds_mut(&mut self) -> Option<&mut RectF> {
        match self {
            Self::Group { .. } => None,
            Self::SdfBox { bounds, .. }
            | Self::GlyphRun { bounds, .. }
            | Self::VectorPath { bounds, .. }
            | Self::Image { bounds, .. }
            | Self::ExternalSurface { bounds, .. }
            | Self::Mesh3D { bounds, .. }
            | Self::MaterialPass { bounds, .. }
            | Self::BackdropBlur { bounds, .. }
            | Self::ControlAnchorNode { bounds, .. }
            | Self::SolidRuns { bounds, .. }
            | Self::WaveField { bounds, .. }
            | Self::Optics { bounds, .. }
            | Self::ContourChart { bounds, .. }
            | Self::MagneticField { bounds, .. } => Some(bounds),
        }
    }

    /// Whether drawing this node reads the pixels already drawn beneath it. The damage pass redraws such a
    /// node when anything under it changes. Every kind and input is named, so a new one must decide.
    pub fn reads_backdrop(&self) -> bool {
        match self {
            NodeKind::BackdropBlur { .. } => true,
            NodeKind::MaterialPass { inputs, .. } => inputs.iter().any(|input| match input {
                MaterialInput::Backdrop => true,
                MaterialInput::Resource(_)
                | MaterialInput::Surface(_)
                | MaterialInput::PingPong(_) => false,
            }),
            NodeKind::Group { .. }
            | NodeKind::SdfBox { .. }
            | NodeKind::GlyphRun { .. }
            | NodeKind::VectorPath { .. }
            | NodeKind::Image { .. }
            | NodeKind::ExternalSurface { .. }
            | NodeKind::Mesh3D { .. }
            | NodeKind::ControlAnchorNode { .. }
            | NodeKind::SolidRuns { .. }
            | NodeKind::WaveField { .. }
            | NodeKind::Optics { .. }
            | NodeKind::ContourChart { .. }
            | NodeKind::MagneticField { .. } => false,
        }
    }

    pub fn validate(&self, budget: &SceneBudget) -> Result<(), SceneError> {
        match self {
            Self::Group {
                transform,
                clip,
                opacity,
                tile_cache: _,
                children,
            } => {
                if !transform.is_finite() {
                    return Err(SceneError::NonFiniteValue {
                        field: "group.transform",
                    });
                }
                if let Some(clip) = clip {
                    clip.validate()?;
                }
                check_unit_interval(*opacity, "group.opacity")?;
                if children.len() > budget.max_nodes {
                    return Err(SceneError::BudgetExceeded {
                        resource: "max_nodes",
                        limit: budget.max_nodes,
                        actual: children.len(),
                    });
                }
                Ok(())
            }
            Self::SdfBox {
                bounds,
                corners,
                fill,
                border_width,
                border_color,
                shadow,
            } => {
                bounds.validate("sdf_box.bounds")?;
                for corner in corners {
                    corner.validate()?;
                }
                fill.validate()?;
                check_non_negative(*border_width, "sdf_box.border_width")?;
                border_color.validate("sdf_box.border_color")?;
                if let Some(shadow) = shadow {
                    shadow.validate()?;
                }
                Ok(())
            }
            Self::GlyphRun {
                bounds,
                origin,
                color,
                font_id: _,
                font_size_px,
                glyphs,
                shown_line,
            } => {
                bounds.validate("glyph_run.bounds")?;
                check_vec2(*origin, "glyph_run.origin")?;
                color.validate("glyph_run.color")?;
                check_non_negative(*font_size_px, "glyph_run.font_size_px")?;
                if glyphs.len() > budget.max_glyphs_per_run {
                    return Err(SceneError::BudgetExceeded {
                        resource: "max_glyphs_per_run",
                        limit: budget.max_glyphs_per_run,
                        actual: glyphs.len(),
                    });
                }
                for glyph in glyphs {
                    glyph.validate()?;
                }
                if let Some(line) = shown_line {
                    line.validate()?;
                }
                Ok(())
            }
            Self::VectorPath {
                bounds,
                commands,
                fill,
                stroke,
                fill_rule: _,
            } => {
                bounds.validate("vector_path.bounds")?;
                if commands.len() > budget.max_vector_commands {
                    return Err(SceneError::BudgetExceeded {
                        resource: "max_vector_commands",
                        limit: budget.max_vector_commands,
                        actual: commands.len(),
                    });
                }
                for command in commands {
                    validate_vector_command(*command)?;
                }
                if let Some(fill) = fill {
                    fill.validate()?;
                }
                if let Some(stroke) = stroke {
                    stroke.validate()?;
                }
                Ok(())
            }
            Self::Image {
                bounds,
                source_rect,
                resource_id: _,
                tint,
                sampling: _,
            } => {
                bounds.validate("image.bounds")?;
                source_rect.validate("image.source_rect")?;
                tint.validate("image.tint")
            }
            Self::ExternalSurface {
                bounds,
                surface_id: _,
                buffer_id: _,
                source_rect,
                opacity,
                color_description_id: _,
            } => {
                bounds.validate("external_surface.bounds")?;
                source_rect.validate("external_surface.source_rect")?;
                check_unit_interval(*opacity, "external_surface.opacity")
            }
            Self::Mesh3D {
                bounds,
                vertices,
                indices,
                material,
                lights,
            } => {
                bounds.validate("mesh3d.bounds")?;
                if vertices.len() > budget.max_mesh_vertices {
                    return Err(SceneError::BudgetExceeded {
                        resource: "max_mesh_vertices",
                        limit: budget.max_mesh_vertices,
                        actual: vertices.len(),
                    });
                }
                if indices.len() > budget.max_mesh_indices {
                    return Err(SceneError::BudgetExceeded {
                        resource: "max_mesh_indices",
                        limit: budget.max_mesh_indices,
                        actual: indices.len(),
                    });
                }
                for vertex in vertices {
                    vertex.validate()?;
                }
                for &index in indices {
                    if (index as usize) >= vertices.len() {
                        return Err(SceneError::InvalidMeshIndex {
                            index,
                            vertex_count: vertices.len(),
                        });
                    }
                }
                material.validate()?;
                for light in lights {
                    light.validate()?;
                }
                Ok(())
            }
            Self::MaterialPass {
                bounds,
                shader_id: _,
                uniforms,
                inputs: _,
                ping_pong_id: _,
                quality_cost: _,
            } => {
                bounds.validate("material_pass.bounds")?;
                for &u in uniforms {
                    check_finite(u, "material_pass.uniforms")?;
                }
                Ok(())
            }
            Self::BackdropBlur {
                bounds,
                corners,
                blur_radius,
                tint,
            } => {
                bounds.validate("backdrop_blur.bounds")?;
                for corner in corners {
                    corner.validate()?;
                }
                check_non_negative(*blur_radius, "backdrop_blur.blur_radius")?;
                tint.validate("backdrop_blur.tint")
            }
            Self::ControlAnchorNode {
                control_id: _,
                role: _,
                name: _,
                bounds,
                source: _,
            } => bounds.validate("control_anchor_node.bounds"),
            Self::SolidRuns { bounds, runs } => {
                bounds.validate("solid_runs.bounds")?;
                if runs.len() > MAX_SOLID_RUNS_PER_NODE {
                    return Err(SceneError::BudgetExceeded {
                        resource: "max_solid_runs_per_node",
                        limit: MAX_SOLID_RUNS_PER_NODE,
                        actual: runs.len(),
                    });
                }
                for run in runs {
                    run.validate()?;
                }
                Ok(())
            }
            Self::WaveField {
                bounds,
                base,
                crest,
                swell,
                trough,
                speed,
                damping,
                displacement,
                walls,
            } => {
                bounds.validate("wave_field.bounds")?;
                base.validate("wave_field.base")?;
                crest.validate("wave_field.crest")?;
                swell.validate("wave_field.swell")?;
                trough.validate("wave_field.trough")?;
                check_finite(*speed, "wave_field.speed")?;
                if !(20.0..=60.0).contains(speed) {
                    return Err(SceneError::InvalidGeometry {
                        field: "wave_field.speed",
                    });
                }
                check_finite(*damping, "wave_field.damping")?;
                if !(1.0..=4.0).contains(damping) {
                    return Err(SceneError::InvalidGeometry {
                        field: "wave_field.damping",
                    });
                }
                check_finite(*displacement, "wave_field.displacement")?;
                if !(0.1..=1.0).contains(displacement) {
                    return Err(SceneError::InvalidGeometry {
                        field: "wave_field.displacement",
                    });
                }
                if walls.len() > MAX_WAVE_FIELD_WALLS {
                    return Err(SceneError::BudgetExceeded {
                        resource: "max_wave_field_walls",
                        limit: MAX_WAVE_FIELD_WALLS,
                        actual: walls.len(),
                    });
                }
                for wall in walls {
                    wall.validate("wave_field.wall")?;
                }
                Ok(())
            }
            Self::Optics {
                bounds,
                centre,
                height,
                apex,
                rise,
                red_index,
                dispersion,
                bounces,
                warm,
                walls,
            } => {
                bounds.validate("optics.bounds")?;
                if !(220..=520).contains(&centre[0]) || !(280..=650).contains(&centre[1]) {
                    return Err(SceneError::InvalidGeometry {
                        field: "optics.centre",
                    });
                }
                if !(160..=360).contains(height) {
                    return Err(SceneError::InvalidGeometry {
                        field: "optics.height",
                    });
                }
                if !(44..=68).contains(apex) {
                    return Err(SceneError::InvalidGeometry {
                        field: "optics.apex",
                    });
                }
                if !(15..=35).contains(rise) {
                    return Err(SceneError::InvalidGeometry {
                        field: "optics.rise",
                    });
                }
                if !(1350..=1700).contains(red_index) {
                    return Err(SceneError::InvalidGeometry {
                        field: "optics.red_index",
                    });
                }
                if !(20..=160).contains(dispersion) {
                    return Err(SceneError::InvalidGeometry {
                        field: "optics.dispersion",
                    });
                }
                if !(1..=3).contains(bounces) {
                    return Err(SceneError::InvalidGeometry {
                        field: "optics.bounces",
                    });
                }
                warm.validate("optics.warm")?;
                if walls.len() > MAX_OPTICS_WALLS {
                    return Err(SceneError::BudgetExceeded {
                        resource: "max_optics_walls",
                        limit: MAX_OPTICS_WALLS,
                        actual: walls.len(),
                    });
                }
                for wall in walls {
                    wall.validate("optics.wall")?;
                }
                Ok(())
            }
            Self::ContourChart {
                bounds,
                reach,
                roughness,
                deep,
                ink,
                coast,
                bands,
                walls,
            } => {
                bounds.validate("contour_chart.bounds")?;
                check_finite(*reach, "contour_chart.reach")?;
                if !(12.0..=48.0).contains(reach) {
                    return Err(SceneError::InvalidGeometry {
                        field: "contour_chart.reach",
                    });
                }
                check_finite(*roughness, "contour_chart.roughness")?;
                if !(0.0..=100.0).contains(roughness) {
                    return Err(SceneError::InvalidGeometry {
                        field: "contour_chart.roughness",
                    });
                }
                deep.validate("contour_chart.deep")?;
                ink.validate("contour_chart.ink")?;
                coast.validate("contour_chart.coast")?;
                if bands.len() > MAX_CONTOUR_CHART_BANDS {
                    return Err(SceneError::BudgetExceeded {
                        resource: "max_contour_chart_bands",
                        limit: MAX_CONTOUR_CHART_BANDS,
                        actual: bands.len(),
                    });
                }
                if bands.len() < 5 {
                    return Err(SceneError::InvalidGeometry {
                        field: "contour_chart.bands",
                    });
                }
                for (i, band) in bands.iter().enumerate() {
                    band.validate()?;
                    if i > 0 && band.level <= bands[i - 1].level {
                        return Err(SceneError::InvalidGeometry {
                            field: "contour_chart.bands",
                        });
                    }
                }
                if walls.len() > MAX_CONTOUR_CHART_WALLS {
                    return Err(SceneError::BudgetExceeded {
                        resource: "max_contour_chart_walls",
                        limit: MAX_CONTOUR_CHART_WALLS,
                        actual: walls.len(),
                    });
                }
                for wall in walls {
                    wall.validate("contour_chart.wall")?;
                }
                Ok(())
            }
            Self::MagneticField {
                bounds,
                pitch,
                core,
                strength,
                step,
                glass,
                iron,
                filament,
                dipoles,
            } => {
                bounds.validate("magnetic_field.bounds")?;
                check_finite(*pitch, "magnetic_field.pitch")?;
                if !(10.0..=24.0).contains(pitch) {
                    return Err(SceneError::InvalidGeometry {
                        field: "magnetic_field.pitch",
                    });
                }
                check_finite(*core, "magnetic_field.core")?;
                if !(8.0..=48.0).contains(core) {
                    return Err(SceneError::InvalidGeometry {
                        field: "magnetic_field.core",
                    });
                }
                check_finite(*strength, "magnetic_field.strength")?;
                if !(25.0..=200.0).contains(strength) {
                    return Err(SceneError::InvalidGeometry {
                        field: "magnetic_field.strength",
                    });
                }
                check_finite(*step, "magnetic_field.step")?;
                if !(2.0..=32.0).contains(step) {
                    return Err(SceneError::InvalidGeometry {
                        field: "magnetic_field.step",
                    });
                }
                glass.validate("magnetic_field.glass")?;
                iron.validate("magnetic_field.iron")?;
                filament.validate("magnetic_field.filament")?;
                if dipoles.len() > MAX_MAGNETIC_DIPOLES {
                    return Err(SceneError::BudgetExceeded {
                        resource: "max_magnetic_dipoles",
                        limit: MAX_MAGNETIC_DIPOLES,
                        actual: dipoles.len(),
                    });
                }
                for dipole in dipoles {
                    dipole.validate()?;
                }
                Ok(())
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SceneNode {
    pub id: NodeId,
    pub visible: bool,
    pub kind: NodeKind,
    pub animations: Vec<AnimationBinding>,
    pub shown_text: Option<ShownTextMeta>,
    pub control_anchor: Option<ControlAnchor>,
    /// Monotonically incremented by [`crate::SceneTree`] on every mutation.
    pub generation: u64,
}

impl SceneNode {
    pub fn new(id: NodeId, kind: NodeKind) -> Self {
        Self {
            id,
            visible: true,
            kind,
            animations: Vec::new(),
            shown_text: None,
            control_anchor: None,
            generation: 0,
        }
    }

    /// Roughly how many bytes the node holds, its heap data included: what
    /// [`SceneBudget::max_total_bytes`] counts.
    pub fn approx_bytes(&self) -> usize {
        use std::mem::size_of;
        fn opt_len(text: Option<&String>) -> usize {
            text.map_or(0, String::len)
        }
        let kind = match &self.kind {
            NodeKind::Group { children, .. } => children.len() * size_of::<NodeId>(),
            NodeKind::GlyphRun {
                glyphs, shown_line, ..
            } => {
                glyphs.len() * size_of::<PositionedGlyph>()
                    + shown_line
                        .as_ref()
                        .map_or(0, |line| line.text.len() + opt_len(line.language.as_ref()))
            }
            NodeKind::VectorPath { commands, .. } => {
                commands.len() * size_of::<VectorPathCommand>()
            }
            NodeKind::Mesh3D {
                vertices,
                indices,
                lights,
                ..
            } => {
                vertices.len() * size_of::<Vertex3D>()
                    + indices.len() * size_of::<u32>()
                    + lights.len() * size_of::<LightSource>()
            }
            NodeKind::MaterialPass { inputs, .. } => inputs.len() * size_of::<MaterialInput>(),
            NodeKind::ControlAnchorNode {
                control_id,
                role,
                name,
                source,
                ..
            } => {
                control_id.len()
                    + role.len()
                    + name.len()
                    + source.as_ref().map_or(0, |source| source.file.len())
            }
            NodeKind::SolidRuns { runs, .. } => runs.len() * size_of::<SolidRun>(),
            NodeKind::WaveField { walls, .. } | NodeKind::Optics { walls, .. } => {
                walls.len() * size_of::<RectF>()
            }
            NodeKind::ContourChart { bands, walls, .. } => {
                bands.len() * size_of::<ContourBand>() + walls.len() * size_of::<RectF>()
            }
            NodeKind::MagneticField { dipoles, .. } => dipoles.len() * size_of::<MagneticDipole>(),
            NodeKind::SdfBox { .. }
            | NodeKind::Image { .. }
            | NodeKind::ExternalSurface { .. }
            | NodeKind::BackdropBlur { .. } => 0,
        };
        let animations: usize = self
            .animations
            .iter()
            .map(|binding| {
                size_of::<AnimationBinding>()
                    + match &binding.track {
                        AnimationTrack::Keyframes { keyframes, .. } => {
                            keyframes.len() * size_of::<Keyframe>()
                        }
                        AnimationTrack::Spring { .. } | AnimationTrack::Live { .. } => 0,
                    }
            })
            .sum();
        let shown_text = self
            .shown_text
            .as_ref()
            .map_or(0, |meta| meta.text.len() + opt_len(meta.language.as_ref()));
        let anchor = self
            .control_anchor
            .as_ref()
            .map_or(0, |anchor| anchor.role.len() + anchor.name.len());
        size_of::<Self>() + kind + animations + shown_text + anchor
    }

    pub fn validate(&self, budget: &SceneBudget) -> Result<(), SceneError> {
        self.kind.validate(budget)?;
        if self.animations.len() > budget.max_animations_per_node {
            return Err(SceneError::BudgetExceeded {
                resource: "max_animations_per_node",
                limit: budget.max_animations_per_node,
                actual: self.animations.len(),
            });
        }
        for binding in &self.animations {
            binding.validate()?;
        }
        if let Some(anchor) = &self.control_anchor {
            anchor.bounds.validate("control_anchor.bounds")?;
        }
        Ok(())
    }
}

/// Corners are clockwise from top-left; negative inside, positive outside (matches canvas.wgsl).
pub fn sdf_box_distance(bounds: RectF, corners: [CornerSpec; 4], point: [f32; 2]) -> f32 {
    let half_w = (bounds.width * 0.5).max(0.0);
    let half_h = (bounds.height * 0.5).max(0.0);
    let lx = point[0] - (bounds.x + half_w);
    let ly = point[1] - (bounds.y + half_h);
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
            let radius = r.clamp(0.0, reach);
            let ix = ox + radius;
            let iy = oy + radius;
            ix.max(0.0).hypot(iy.max(0.0)) + ix.max(iy).min(0.0) - radius
        }
        CornerSpec::Cut(c) => {
            let cut = c.clamp(0.0, reach);
            square.max((ox + oy + cut) / std::f32::consts::SQRT_2)
        }
        CornerSpec::Scoop(s) => {
            let scoop = s.clamp(0.0, reach);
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

pub(crate) fn check_finite(value: f32, field: &'static str) -> Result<(), SceneError> {
    if value.is_finite() {
        Ok(())
    } else {
        Err(SceneError::NonFiniteValue { field })
    }
}

pub(crate) fn check_non_negative(value: f32, field: &'static str) -> Result<(), SceneError> {
    check_finite(value, field)?;
    if value < 0.0 {
        return Err(SceneError::InvalidGeometry { field });
    }
    Ok(())
}

pub(crate) fn check_unit_interval(value: f32, field: &'static str) -> Result<(), SceneError> {
    check_finite(value, field)?;
    if !(0.0..=1.0).contains(&value) {
        return Err(SceneError::InvalidGeometry { field });
    }
    Ok(())
}

pub(crate) fn check_vec2(v: [f32; 2], field: &'static str) -> Result<(), SceneError> {
    check_finite(v[0], field)?;
    check_finite(v[1], field)
}

pub(crate) fn check_vec3(v: [f32; 3], field: &'static str) -> Result<(), SceneError> {
    check_finite(v[0], field)?;
    check_finite(v[1], field)?;
    check_finite(v[2], field)
}

fn validate_vector_command(command: VectorPathCommand) -> Result<(), SceneError> {
    match command {
        VectorPathCommand::MoveTo { x, y } | VectorPathCommand::LineTo { x, y } => {
            check_vec2([x, y], "vector_path.command")
        }
        VectorPathCommand::QuadTo { x1, y1, x, y } => {
            check_vec2([x1, y1], "vector_path.command")?;
            check_vec2([x, y], "vector_path.command")
        }
        VectorPathCommand::CubicTo {
            x1,
            y1,
            x2,
            y2,
            x,
            y,
        } => {
            check_vec2([x1, y1], "vector_path.command")?;
            check_vec2([x2, y2], "vector_path.command")?;
            check_vec2([x, y], "vector_path.command")
        }
        VectorPathCommand::Close => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdf_box_distance_matches_square_rounded_and_cut_corners() {
        let bounds = RectF {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
        };
        let corners = [
            CornerSpec::Radius(20.0),
            CornerSpec::Cut(20.0),
            CornerSpec::Scoop(20.0),
            CornerSpec::Square,
        ];
        assert!((sdf_box_distance(bounds, corners, [50.0, 50.0]) + 50.0).abs() < 1e-4);
        assert!(sdf_box_distance(bounds, corners, [1.0, 1.0]) > 0.0);
        assert!(sdf_box_distance(bounds, corners, [99.0, 1.0]) > 0.0);
        // Bottom-right corner (90, 90) is inside the carved radius-20 concave scoop pocket (outside box),
        // while (84, 84) (distance ~22.6 from corner) lies inside the box.
        assert!(sdf_box_distance(bounds, corners, [90.0, 90.0]) > 0.0);
        assert!(sdf_box_distance(bounds, corners, [84.0, 84.0]) < 0.0);
        assert!(sdf_box_distance(bounds, corners, [1.0, 99.0]) < 0.0);
        assert!(CornerSpec::Scoop(12.0).to_signed_f32() < -SCOOP_ENCODING_OFFSET);
    }

    #[test]
    fn node_validation_rejects_nan_negative_geometry_and_bad_mesh_indices() {
        let budget = SceneBudget::default();
        let bad_box = SceneNode::new(
            NodeId(1),
            NodeKind::SdfBox {
                bounds: RectF {
                    x: 0.0,
                    y: 0.0,
                    width: -5.0,
                    height: 10.0,
                },
                corners: [CornerSpec::Square; 4],
                fill: BoxFill::Solid(ColorRgba::WHITE),
                border_width: 0.0,
                border_color: ColorRgba::TRANSPARENT,
                shadow: None,
            },
        );
        assert!(matches!(
            bad_box.validate(&budget),
            Err(SceneError::InvalidGeometry { .. })
        ));

        let nan_color = SceneNode::new(
            NodeId(2),
            NodeKind::SdfBox {
                bounds: RectF {
                    x: 0.0,
                    y: 0.0,
                    width: 10.0,
                    height: 10.0,
                },
                corners: [CornerSpec::Square; 4],
                fill: BoxFill::Solid(ColorRgba([f32::NAN, 0.0, 0.0, 1.0])),
                border_width: 0.0,
                border_color: ColorRgba::TRANSPARENT,
                shadow: None,
            },
        );
        assert!(matches!(
            nan_color.validate(&budget),
            Err(SceneError::NonFiniteValue { .. })
        ));

        let bad_mesh = SceneNode::new(
            NodeId(3),
            NodeKind::Mesh3D {
                bounds: RectF {
                    x: 0.0,
                    y: 0.0,
                    width: 10.0,
                    height: 10.0,
                },
                vertices: vec![Vertex3D {
                    pos: [0.0, 0.0, 0.0],
                    normal: [0.0, 0.0, 1.0],
                    uv: [0.0, 0.0],
                }],
                indices: vec![0, 2],
                material: MaterialRef::default(),
                lights: Vec::new(),
            },
        );
        assert_eq!(
            bad_mesh.validate(&budget),
            Err(SceneError::InvalidMeshIndex {
                index: 2,
                vertex_count: 1,
            })
        );
    }
}
