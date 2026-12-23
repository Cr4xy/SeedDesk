//! 2.5D/3D mesh and custom WGSL material pass across all tiers: world_transform maps vertices to
//! viewport pixels (x right, y down, z toward viewer; perspective if bottom row != 0 0 0 1), with z
//! within ±depth_range_px mapped to depth (nearer smaller).
//! Meshes use up to MAX_SCENE_LIGHTS with GGX-lite + Lambert + hemisphere ambient in linear light,
//! writing straight encoded sRGB (8-bit) or premultiplied linear light (FP16).

pub mod cpu;
pub mod pingpong;
pub mod shaders;
pub mod sim_clock;

#[cfg(test)]
mod simulation_tests;
#[cfg(test)]
mod tests;

use bytemuck::{Pod, Zeroable};
use seeddesk_scene::{
    EvaluatedNode, EvaluatedScene, LightSource, MaterialInput, MaterialRef, NodeKind, RectF,
    SurfaceId, Transform3D,
};

use crate::quality::{AccessibilityOverrides, QualityBudget};

pub use pingpong::{
    clamp_ping_pong_scale, ping_pong_size, reference_material_fragment, CustomShaderRegistry,
    InputImage, MaterialCpuHook, MaterialFragment, MaterialPassUniforms, PingPongEntry,
    PingPongFormat, PingPongPool, RegisteredMaterialShader, ResourceTexture, ResourceTextureStore,
    MAX_WORLD_DATA_RESOURCE_TEXTURES, MIN_PING_PONG_SCALE,
};
pub use shaders::{
    compile_mesh_shader, MATERIAL_PASS_FRAGMENT_ENTRY, MATERIAL_PASS_PRELUDE_WGSL,
    MATERIAL_PASS_VERTEX_ENTRY, MESH_FRAGMENT_ENTRY, MESH_VERTEX_ENTRY, MESH_WGSL,
};
pub use sim_clock::{SimClock, SimClockConfig, SimFrame};

/// The most lights one mesh is lit by; further lights are ignored.
pub const MAX_SCENE_LIGHTS: usize = 8;

/// Names one persistent ping-pong simulation, as
/// [`seeddesk_scene::NodeKind::MaterialPass::ping_pong_id`] and
/// [`seeddesk_scene::MaterialInput::PingPong`] carry it.
pub type PingPongId = u64;

/// The most ping-pong simulations a renderer keeps at once; the least
/// recently used one is dropped to make room for another.
pub const MAX_PING_PONG_TARGETS: usize = 16;

/// The most bytes one ping-pong target takes, whatever its [`PingPongFormat`]; a larger
/// viewport's targets are scaled down to fit. At 4, 8 and 16 bytes a pixel that is 4, 2 and 1
/// mebipixels.
pub const MAX_PING_PONG_BYTES: u64 = 16 * 1024 * 1024;

pub const MAX_RESOURCE_TEXTURE_PIXELS: u64 = 4_194_304;

/// The most bytes one data texture ([`ResourceTextureStore::insert_data`]) takes: 4096 texels
/// of four floats.
pub const MAX_DATA_TEXTURE_BYTES: usize = 64 * 1024;

/// The sky colour of the hemisphere ambient, in linear light: what a
/// surface facing up (`-y`) receives.
pub const AMBIENT_SKY: [f32; 3] = [0.16, 0.17, 0.2];

/// The ground colour of the hemisphere ambient, in linear light: what a
/// surface facing down (`+y`) receives.
pub const AMBIENT_GROUND: [f32; 3] = [0.06, 0.055, 0.05];

/// Light kind codes the shader reads in [`GpuLight::position`]`[3]`.
pub const LIGHT_NONE: f32 = 0.0;
pub const LIGHT_DIRECTIONAL: f32 = 1.0;
pub const LIGHT_POINT: f32 = 2.0;

/// One resolved light in the mesh uniform block, `std140`-compatible.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct GpuLight {
    /// A point light's position in viewport pixels, or the unit vector
    /// toward a directional light; `w` is the light kind.
    pub position: [f32; 4],
    /// Linear-light colour and intensity.
    pub color: [f32; 4],
    /// A point light's radius of influence in pixels (0: unbounded).
    pub params: [f32; 4],
}

/// The uniform block the PBR-lite mesh shader reads at group 0, binding 0,
/// and the CPU rasterizer shades with: `std140`-compatible, all `vec4`s.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct MeshUniforms {
    /// Local position to clip space, column by column.
    pub mvp: [[f32; 4]; 4],
    /// Local position to viewport pixels (before the perspective divide).
    pub model: [[f32; 4]; 4],
    /// Local normal to world normal (the inverse transpose of `model`'s
    /// upper 3×3), in the upper 3×3.
    pub normal_matrix: [[f32; 4]; 4],
    /// Viewport width and height, 1 for a linear FP16 target, opacity.
    pub target: [f32; 4],
    /// The material's straight encoded sRGB base colour.
    pub base_color: [f32; 4],
    /// Roughness, metallic, 1 with an albedo texture, 1 with a normal map.
    pub material: [f32; 4],
    /// The eye in viewport pixels; `w` is the ambient strength.
    pub eye: [f32; 4],
    /// Albedo texture width and height, normal map width and height.
    pub texture_sizes: [f32; 4],
    /// Clip: left, top, right, bottom in viewport pixels.
    pub clip: [f32; 4],
    /// Active light count, 1 when lit, 1 under high contrast, unused.
    pub options: [f32; 4],
    pub lights: [GpuLight; MAX_SCENE_LIGHTS],
}

impl Default for MeshUniforms {
    fn default() -> Self {
        Self::zeroed()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MeshShading {
    pub viewport: [u32; 2],
    /// Whether the target holds premultiplied linear light (FP16).
    pub linear: bool,
    pub opacity: f32,
    /// Left, top, right, bottom in viewport pixels.
    pub clip: [f32; 4],
    pub pointer: [f32; 2],
    /// Whether lights shade the mesh; otherwise it is drawn in its albedo.
    pub lit: bool,
    /// High contrast: no specular, and diffuse shading held to a narrow
    /// range so the surface reads as its albedo.
    pub high_contrast: bool,
    /// At most this many lights, itself at most [`MAX_SCENE_LIGHTS`].
    pub max_lights: usize,
}

/// The depth half-range in pixels: world `z` within ±this of the screen
/// lands inside the depth buffer.
pub fn depth_range_px(viewport: [u32; 2]) -> f32 {
    4.0 * viewport[0].max(viewport[1]).max(1) as f32
}

/// The eye the specular term is seen from: centred over the viewport, twice
/// its larger side in front of it.
pub fn eye_position(viewport: [u32; 2]) -> [f32; 3] {
    let [w, h] = viewport.map(|v| v.max(1) as f32);
    [w * 0.5, h * 0.5, 2.0 * w.max(h)]
}

/// Viewport pixels (`x` right, `y` down, `z` toward the viewer) to clip
/// space, column-major: `x` and `y` onto `[-1, 1]` with `y` up, `z` onto
/// `[0, 1]` with nearer smaller.
pub fn projection(viewport: [u32; 2]) -> [f32; 16] {
    let [w, h] = viewport.map(|v| v.max(1) as f32);
    let r = depth_range_px(viewport);
    [
        2.0 / w,
        0.0,
        0.0,
        0.0,
        0.0,
        -2.0 / h,
        0.0,
        0.0,
        0.0,
        0.0,
        -1.0 / (2.0 * r),
        0.0,
        -1.0,
        1.0,
        0.5,
        1.0,
    ]
}

/// `a × b` for column-major 4×4 matrices.
pub fn mat4_mul(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
    let mut out = [0.0f32; 16];
    for col in 0..4 {
        for row in 0..4 {
            let mut sum = 0.0f32;
            for k in 0..4 {
                sum += a[k * 4 + row] * b[col * 4 + k];
            }
            out[col * 4 + row] = sum;
        }
    }
    out
}

/// `m × v` for a column-major 4×4 matrix.
pub fn mat4_vec(m: &[f32; 16], v: [f32; 4]) -> [f32; 4] {
    let mut out = [0.0f32; 4];
    for (row, slot) in out.iter_mut().enumerate() {
        *slot = m[row] * v[0] + m[4 + row] * v[1] + m[8 + row] * v[2] + m[12 + row] * v[3];
    }
    out
}

fn columns(m: &[f32; 16]) -> [[f32; 4]; 4] {
    [
        [m[0], m[1], m[2], m[3]],
        [m[4], m[5], m[6], m[7]],
        [m[8], m[9], m[10], m[11]],
        [m[12], m[13], m[14], m[15]],
    ]
}

/// The inverse transpose of `model`'s upper 3×3, up to a positive scale
/// (its cofactor matrix, sign-corrected), which normals are carried by. A
/// degenerate matrix gives the identity.
pub fn normal_matrix(model: &[f32; 16]) -> [f32; 16] {
    let m = |c: usize, r: usize| model[c * 4 + r];
    // Cofactor C[r][c] of the 3×3 A[r][c] = m(c, r).
    let a = |r: usize, c: usize| m(c, r);
    let cof = |r: usize, c: usize| {
        let (r0, r1) = match r {
            0 => (1, 2),
            1 => (0, 2),
            _ => (0, 1),
        };
        let (c0, c1) = match c {
            0 => (1, 2),
            1 => (0, 2),
            _ => (0, 1),
        };
        let minor = a(r0, c0) * a(r1, c1) - a(r0, c1) * a(r1, c0);
        if (r + c).is_multiple_of(2) {
            minor
        } else {
            -minor
        }
    };
    let det = a(0, 0) * cof(0, 0) + a(0, 1) * cof(0, 1) + a(0, 2) * cof(0, 2);
    if !det.is_finite() || det.abs() <= 1e-12 {
        let mut identity = [0.0f32; 16];
        identity[0] = 1.0;
        identity[5] = 1.0;
        identity[10] = 1.0;
        identity[15] = 1.0;
        return identity;
    }
    let sign = det.signum();
    // inverse(A)^T = cof(A) / det: N[r][c] = cof(r, c) / det, stored
    // column-major as out[c * 4 + r].
    let mut out = [0.0f32; 16];
    for r in 0..3 {
        for c in 0..3 {
            out[c * 4 + r] = cof(r, c) * sign;
        }
    }
    out[15] = 1.0;
    out
}

pub fn srgb_to_linear(v: f32) -> f32 {
    let c = v.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).max(1e-10).powf(2.4)
    }
}

pub fn linear_to_srgb(v: f32) -> f32 {
    let c = v.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.max(1e-10).powf(1.0 / 2.4) - 0.055
    }
}

/// Resolves a mesh's lights for one frame: at most `max_lights` of them
/// (and never more than [`MAX_SCENE_LIGHTS`]), pointer-bound lights placed
/// over `pointer`. Returns the light slots and how many are active.
pub fn resolve_lights(
    lights: &[LightSource],
    pointer: [f32; 2],
    max_lights: usize,
) -> ([GpuLight; MAX_SCENE_LIGHTS], u32) {
    let mut out = [GpuLight::default(); MAX_SCENE_LIGHTS];
    let limit = max_lights.min(MAX_SCENE_LIGHTS);
    let mut count = 0usize;
    for light in lights.iter().take(limit) {
        let resolved = match *light {
            LightSource::Directional {
                direction,
                color,
                intensity,
            } => {
                let len = (direction[0] * direction[0]
                    + direction[1] * direction[1]
                    + direction[2] * direction[2])
                    .sqrt();
                let toward = if len > 1e-6 && len.is_finite() {
                    [
                        -direction[0] / len,
                        -direction[1] / len,
                        -direction[2] / len,
                    ]
                } else {
                    [0.0, 0.0, 1.0]
                };
                GpuLight {
                    position: [toward[0], toward[1], toward[2], LIGHT_DIRECTIONAL],
                    color: light_color(color.0, intensity),
                    params: [0.0; 4],
                }
            }
            LightSource::Point {
                position,
                color,
                intensity,
                radius,
            } => GpuLight {
                position: [position[0], position[1], position[2], LIGHT_POINT],
                color: light_color(color.0, intensity),
                params: [radius.max(0.0), 0.0, 0.0, 0.0],
            },
            LightSource::PointerBound {
                z_height,
                color,
                intensity,
                radius,
            } => GpuLight {
                position: [pointer[0], pointer[1], z_height, LIGHT_POINT],
                color: light_color(color.0, intensity),
                params: [radius.max(0.0), 0.0, 0.0, 0.0],
            },
        };
        out[count] = resolved;
        count += 1;
    }
    (out, count as u32)
}

fn light_color(color: [f32; 4], intensity: f32) -> [f32; 4] {
    let alpha = color[3].clamp(0.0, 1.0);
    [
        srgb_to_linear(color[0]),
        srgb_to_linear(color[1]),
        srgb_to_linear(color[2]),
        intensity.max(0.0) * alpha,
    ]
}

/// Whether any of `lights` follows the pointer, so the mesh must be drawn
/// again when the pointer moves.
pub fn has_pointer_light(lights: &[LightSource]) -> bool {
    lights
        .iter()
        .take(MAX_SCENE_LIGHTS)
        .any(|light| matches!(light, LightSource::PointerBound { .. }))
}

pub fn mesh_uniforms(
    world: Transform3D,
    material: &MaterialRef,
    lights: &[LightSource],
    albedo_size: Option<[u32; 2]>,
    normal_size: Option<[u32; 2]>,
    shading: &MeshShading,
) -> MeshUniforms {
    let model = world.to_cols_array();
    let mvp = mat4_mul(&projection(shading.viewport), &model);
    let normals = normal_matrix(&model);
    let (resolved, count) = if shading.lit {
        resolve_lights(lights, shading.pointer, shading.max_lights)
    } else {
        ([GpuLight::default(); MAX_SCENE_LIGHTS], 0)
    };
    let eye = eye_position(shading.viewport);
    let size = |s: Option<[u32; 2]>| s.map_or([1.0, 1.0], |[w, h]| [w as f32, h as f32]);
    let [aw, ah] = size(albedo_size);
    let [nw, nh] = size(normal_size);
    MeshUniforms {
        mvp: columns(&mvp),
        model: columns(&model),
        normal_matrix: columns(&normals),
        target: [
            shading.viewport[0] as f32,
            shading.viewport[1] as f32,
            if shading.linear { 1.0 } else { 0.0 },
            shading.opacity.clamp(0.0, 1.0),
        ],
        base_color: material.base_color.0,
        material: [
            material.roughness.clamp(0.0, 1.0),
            material.metallic.clamp(0.0, 1.0),
            if albedo_size.is_some() { 1.0 } else { 0.0 },
            if normal_size.is_some() { 1.0 } else { 0.0 },
        ],
        eye: [eye[0], eye[1], eye[2], 1.0],
        texture_sizes: [aw, ah, nw, nh],
        clip: shading.clip,
        options: [
            count as f32,
            if shading.lit { 1.0 } else { 0.0 },
            if shading.high_contrast { 1.0 } else { 0.0 },
            0.0,
        ],
        lights: resolved,
    }
}

pub fn valid_triangles(indices: &[u32], vertex_count: usize) -> Vec<u32> {
    indices
        .as_chunks::<3>()
        .0
        .iter()
        .filter(|tri| tri.iter().all(|i| (*i as usize) < vertex_count))
        .flatten()
        .copied()
        .collect()
}

/// Reserved hidden `NodeKind::Group` id (`visible: false`, no children) carrying live material
/// environment state in its translation `(day, rain, screen_post_still)` without touching any
/// author `MaterialPass::uniforms[0..16]` slot.
pub const MATERIAL_ENV_NODE_ID: seeddesk_scene::NodeId = seeddesk_scene::NodeId(18);

/// Extracts `(day, rain, screen_post_still)` from [`MATERIAL_ENV_NODE_ID`] when present in `tree`.
#[must_use]
pub fn material_environment_from_tree(
    tree: &seeddesk_scene::SceneTree,
) -> Option<(f32, bool, bool)> {
    let node = tree.node(MATERIAL_ENV_NODE_ID)?;
    let NodeKind::Group { transform, .. } = &node.kind else {
        return None;
    };
    let [day, rain, screen_post_still] = transform.transform_point(0.0, 0.0, 0.0);
    let day = if day.is_finite() {
        day.clamp(0.0, 1.0)
    } else {
        0.5
    };
    Some((day, rain > 0.5, screen_post_still > 0.5))
}

#[derive(Clone, Copy, Debug)]
pub struct Pass3dFrame<'a> {
    pub registry: &'a CustomShaderRegistry,
    pub resources: &'a ResourceTextureStore,
    /// The pointer in viewport pixels, for pointer-bound lights and passes.
    pub pointer: [f32; 2],
    pub overrides: AccessibilityOverrides,
    /// Frame desktop base color (straight sRGB RGBA `0..1`) exposed to `LivingBackground` passes
    /// as `mp.base_color`.
    pub base_color: seeddesk_scene::ColorRgba,
}

static EMPTY_REGISTRY: CustomShaderRegistry = CustomShaderRegistry::new();
static EMPTY_RESOURCES: ResourceTextureStore = ResourceTextureStore::new();

impl Pass3dFrame<'static> {
    pub fn empty(overrides: AccessibilityOverrides) -> Self {
        Self {
            registry: &EMPTY_REGISTRY,
            resources: &EMPTY_RESOURCES,
            pointer: [0.0, 0.0],
            overrides,
            base_color: seeddesk_scene::ColorRgba::TRANSPARENT,
        }
    }
}

/// The part of a custom pass one display shows: a rectangle of the pass
/// target and the rectangle of the viewport it is drawn over. Both cover the
/// same part of the world.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShownPass {
    /// Where it is drawn, in viewport pixels.
    pub dest: RectF,
    /// What is drawn there: left, top, width, height in whole target pixels.
    pub source: [u32; 4],
}

/// What a tier does with one custom (registered, non-built-in)
/// `MaterialPass` this frame.
#[derive(Clone, Debug)]
pub struct CustomPassPlan<'a> {
    pub shader: &'a RegisteredMaterialShader,
    /// The pass's bounds in viewport pixels, which reach past the viewport
    /// when the pass covers several displays. What is shown of them is
    /// [`Self::shown`].
    pub world_rect: RectF,
    pub viewport: [u32; 2],
    pub ping_pong: Option<PingPongId>,
    /// How the simulation's targets hold their state; `Rgba8` for a pass without one.
    pub format: PingPongFormat,
    /// The pass target's size: its ping-pong targets' size, or the
    /// viewport's.
    pub target_size: [u32; 2],
    /// Target pixels per viewport pixel, each way.
    pub scale: [f32; 2],
    pub params: [f32; 16],
    pub inputs: Vec<MaterialInput>,
    /// The pass's bounds in its node's own coordinates, where the frame of a window it wraps is
    /// given too.
    pub bounds: RectF,
}

/// Returns the custom MaterialPass shader for budget, or None for built-ins, unregistered shaders,
/// non-living-background shaders under unsupported budgets / above budget.max_shader_class, or
/// ping-pong passes when ping-pong is off. `LivingBackground` shaders stay rendered across all
/// quality levels so wallpapers never vanish under load (accessibility overrides still strip them
/// unconditionally via `overrides.strips_node`). A `WindowEffect` runs at every level that draws
/// materials, whatever its class: it is held to a budget of its own and lasts one transition.
pub fn custom_pass_shader<'a>(
    kind: &NodeKind,
    registry: &'a CustomShaderRegistry,
    budget: QualityBudget,
) -> Option<&'a RegisteredMaterialShader> {
    let NodeKind::MaterialPass {
        shader_id,
        ping_pong_id,
        ..
    } = kind
    else {
        return None;
    };
    if crate::effects::builtin_of(kind).is_some() {
        return None;
    }
    let shader = registry.get(*shader_id)?;
    if !shader.is_living_background
        && (!budget.allow_material_passes
            || !(shader.is_window_effect
                || budget.allows_shader_class(shader.compiled.cost.quality_tier)))
    {
        return None;
    }
    if ping_pong_id.is_some() && !budget.allow_ping_pong {
        return None;
    }
    Some(shader)
}

pub fn plan_custom_pass<'a>(
    node: &EvaluatedNode,
    registry: &'a CustomShaderRegistry,
    budget: QualityBudget,
    viewport: [u32; 2],
) -> Option<CustomPassPlan<'a>> {
    let shader = custom_pass_shader(&node.kind, registry, budget)?;
    let NodeKind::MaterialPass {
        bounds,
        uniforms,
        inputs,
        ping_pong_id,
        ..
    } = &node.kind
    else {
        return None;
    };
    let world_rect = node.world_transform.transform_rect_aabb(*bounds);
    if world_rect.is_empty() {
        return None;
    }
    let format = ping_pong_id.map_or(PingPongFormat::Rgba8, |id| registry.ping_pong_format(id));
    let target_size = if ping_pong_id.is_some() {
        // The simulation's own scale, then the quality budget's on top.
        let scale = ping_pong_id.map_or(1.0, |id| registry.ping_pong_scale(id));
        ping_pong_size(viewport, budget.ping_pong_scale * scale, format)
    } else {
        [viewport[0].max(1), viewport[1].max(1)]
    };
    let scale = [
        target_size[0] as f32 / viewport[0].max(1) as f32,
        target_size[1] as f32 / viewport[1].max(1) as f32,
    ];
    let effective_inputs = if shader.screen_blind {
        if shader.is_window_effect && matches!(inputs.first(), Some(MaterialInput::Surface(_))) {
            // Only `BundleMaterialRole::WindowEffect` passes may keep slot 0 (their own wrapped
            // client surface) under `screen_blind`. Slot 1 uses an explicit allow-list
            // (`Resource` or `PingPong` only — NEVER `Backdrop` and NEVER another `Surface`).
            let mut kept = vec![inputs[0]];
            if let Some(&second) = inputs.get(1) {
                if matches!(
                    second,
                    MaterialInput::Resource(_) | MaterialInput::PingPong(_)
                ) {
                    kept.push(second);
                }
            }
            kept
        } else {
            // Every other role keeps only the inputs before its first that reads the screen (a
            // backdrop or a client surface): no screen pixel leaks, and no later input shifts into
            // an earlier slot. A simulation or picture its bundle reads first stays.
            inputs
                .iter()
                .take_while(|input| {
                    !matches!(input, MaterialInput::Backdrop | MaterialInput::Surface(_))
                })
                .copied()
                .collect()
        }
    } else {
        inputs.clone()
    };
    Some(CustomPassPlan {
        shader,
        world_rect,
        viewport,
        ping_pong: *ping_pong_id,
        format,
        target_size,
        scale,
        params: *uniforms,
        inputs: effective_inputs,
        bounds: *bounds,
    })
}

impl CustomPassPlan<'_> {
    /// The pass rectangle in target pixels: left, top, right, bottom.
    pub fn target_rect(&self) -> [f32; 4] {
        let r = self.world_rect;
        [
            r.x * self.scale[0],
            r.y * self.scale[1],
            r.right() * self.scale[0],
            r.bottom() * self.scale[1],
        ]
    }

    /// Whether the pass writes its target this frame: always, except a
    /// simulation under Reduce motion that already holds a frame, which is
    /// shown as it stands.
    pub fn advances(&self, overrides: AccessibilityOverrides, iterations: u64) -> bool {
        self.ping_pong.is_none() || !overrides.reduce_motion || iterations == 0
    }

    /// Returns the viewport destination and target-pixel source rects, or None if wholly outside
    /// the viewport.
    /// Cuts bounds to the viewport before measuring source because the target only holds the
    /// viewport's region; cutting only one would stretch and shift the image.
    pub fn shown(&self) -> Option<ShownPass> {
        let [vw, vh] = self.viewport.map(|v| v.max(1));
        let screen = RectF::new(0.0, 0.0, vw as f32, vh as f32);
        let bounds = self.world_rect;
        // Bounds within the viewport keep their exact edges, which
        // intersecting could round.
        let within = bounds.x >= 0.0
            && bounds.y >= 0.0
            && bounds.right() <= screen.width
            && bounds.bottom() <= screen.height;
        let dest = if within {
            bounds
        } else {
            bounds.intersect(screen)?
        };
        let [w, h] = self.target_size;
        // A cut edge is the viewport's, and so the target's, whole edge: its
        // product with the scale may round to a hair past it.
        let start = |edge: f32, scale: f32, len: u32| {
            ((edge * scale).floor() as u32).min(len.saturating_sub(1))
        };
        let end = |edge: f32, scale: f32, from: u32, len: u32| {
            ((edge * scale).ceil() as u32).clamp(from + 1, len)
        };
        let sx = start(dest.x, self.scale[0], w);
        let sy = start(dest.y, self.scale[1], h);
        let ex = end(dest.right(), self.scale[0], sx, w);
        let ey = end(dest.bottom(), self.scale[1], sy, h);
        // Target pixels are the viewport's own: they go back where they were drawn. Fitting them
        // to edges between pixels would squeeze the whole pass, as a window scaled on its way has
        // them on nearly every frame.
        let dest = if self.one_to_one() {
            RectF::new(sx as f32, sy as f32, (ex - sx) as f32, (ey - sy) as f32)
        } else {
            dest
        };
        Some(ShownPass {
            dest,
            source: [sx, sy, ex - sx, ey - sy],
        })
    }

    pub fn one_to_one(&self) -> bool {
        (self.scale[0] - 1.0).abs() < 1e-6 && (self.scale[1] - 1.0).abs() < 1e-6
    }

    /// The uniform block the pass shader reads; `input_sizes` holds each of
    /// the first two inputs' width, height and kind when bound.
    pub fn uniforms(
        &self,
        frame_inputs: &crate::effects::FrameInputs,
        iteration: u64,
        opacity: f32,
        frame: &Pass3dFrame<'_>,
        input_sizes: [Option<[f32; 3]>; 2],
    ) -> MaterialPassUniforms {
        let window_surface = if self.ping_pong.is_none() {
            match self.inputs.first() {
                Some(MaterialInput::Surface(id)) => Some(*id),
                _ => None,
            }
        } else {
            None
        };
        // A window effect's clock is its transition's, and held at 0 like any other shader's
        // unless its material declares `uses_clock`.
        let seconds = if !self.shader.clock_active(frame.registry) {
            0.0
        } else if let Some(id) = window_surface {
            frame_inputs.window_seconds(Some(id), frame.overrides.reduce_motion)
        } else if frame.overrides.reduce_motion {
            0.0
        } else {
            frame_inputs.seconds
        };
        let time_y = if let Some(id) = window_surface {
            frame_inputs.progress_of(Some(id))
        } else {
            iteration as f32
        };
        let mut u = MaterialPassUniforms {
            target_size: [
                self.target_size[0] as f32,
                self.target_size[1] as f32,
                self.scale[0],
                opacity.clamp(0.0, 1.0),
            ],
            rect: self.target_rect(),
            time: [
                seconds,
                time_y,
                if frame.overrides.reduce_motion {
                    1.0
                } else {
                    0.0
                },
                if frame.overrides.high_contrast {
                    1.0
                } else {
                    0.0
                },
            ],
            pointer: if self.shader.pointer_blind {
                [0.0; 4]
            } else {
                [
                    frame.pointer[0] * self.scale[0],
                    frame.pointer[1] * self.scale[1],
                    frame.pointer[0],
                    frame.pointer[1],
                ]
            },
            ..MaterialPassUniforms::default()
        };
        u.set_params(self.params);
        let slot = |s: Option<[f32; 3]>| s.map_or([0.0; 4], |[w, h, kind]| [w, h, 1.0, kind]);
        u.input0_size = slot(input_sizes[0]);
        u.input1_size = slot(input_sizes[1]);
        u.env = [
            if self.shader.is_living_background {
                frame.registry.env_day()
            } else {
                0.0
            },
            if self.shader.is_living_background && frame.registry.env_rain() {
                1.0
            } else {
                0.0
            },
            if frame.registry.ground_only() {
                1.0
            } else {
                0.0
            },
            0.0,
        ];
        u.base_color = if self.shader.is_living_background {
            frame.base_color.0
        } else {
            [0.0; 4]
        };
        if window_surface.is_some() {
            let pass = self.bounds;
            let window = frame_inputs.window_frame(window_surface, pass);
            u.window_rect = [
                (window.x - pass.x) / pass.width,
                (window.y - pass.y) / pass.height,
                (window.right() - pass.x) / pass.width,
                (window.bottom() - pass.y) / pass.height,
            ];
            let [rx, ry] = frame_inputs.morph_reach_of(window_surface);
            u.window_size = [window.width, window.height, rx, ry];
        }
        u
    }
}

pub fn input_kind(input: MaterialInput) -> f32 {
    match input {
        MaterialInput::Resource(_) => pingpong::INPUT_RESOURCE,
        MaterialInput::Surface(_) => pingpong::INPUT_SURFACE,
        MaterialInput::Backdrop => pingpong::INPUT_BACKDROP,
        MaterialInput::PingPong(_) => pingpong::INPUT_PING_PONG,
    }
}

/// Maximum width or height (in pixels) of a combined `deform + WindowEffect` offscreen image.
pub const MAX_COMBINED_EFFECT_SIDE: u32 = 4096;

/// Maximum pixel count of a combined `deform + WindowEffect` offscreen image (16 MiB at RGBA8).
pub const MAX_COMBINED_EFFECT_PIXELS: u64 = 4_194_304;

/// What every render tier uses to evaluate a `WindowEffect` shader into a bounded pass-sized
/// RGBA8 offscreen image and map the accompanying `Deform` mesh's UVs onto that image.
#[derive(Clone, Debug)]
pub struct CombinedDeformEffectPlan<'a> {
    pub shader: &'a RegisteredMaterialShader,
    pub surface_id: SurfaceId,
    /// Size `[pw, ph]` of the bounded intermediate RGBA8 offscreen image.
    pub target_size: [u32; 2],
    /// Whole-pixel viewport origin `[ox, oy]` corresponding to intermediate texel `(0, 0)`.
    pub target_origin: [f32; 2],
    /// Intermediate target pixels per viewport pixel (`<= 1.0`; `[1.0, 1.0]` within caps).
    pub scale: [f32; 2],
    /// Pass rectangle in intermediate-target pixels: `[left, top, right, bottom]` (`mp.rect`).
    pub target_rect: [f32; 4],
    /// Inner window frame inside the pass, in `0..=1` pass UV (`mp.window_rect`).
    pub window_rect: [f32; 4],
    /// Unscaled logical window size exposed as `mp.window_size.xy`.
    pub window_size: [f32; 2],
    /// Author uniforms (`mp.params[0..4]`).
    pub params: [f32; 16],
    /// Effective shader inputs after `screen_blind` enforcement (`[Surface]` or
    /// `[Surface, Backdrop]`).
    pub inputs: Vec<MaterialInput>,
    /// Linear map from pass-space UV `(u, v) in [0, 1]` to intermediate-texture UV:
    /// `tex_uv = uv_offset + pass_uv * uv_scale`.
    pub uv_offset: [f32; 2],
    pub uv_scale: [f32; 2],
}

/// Looks up and budget-checks the custom `WindowEffect` shader attached to a combined deform node.
pub fn combined_effect_shader<'a>(
    effect: &seeddesk_scene::SurfaceEffectPass,
    registry: &'a CustomShaderRegistry,
    budget: QualityBudget,
    overrides: AccessibilityOverrides,
) -> Option<&'a RegisteredMaterialShader> {
    if crate::effects::BuiltinEffect::from_shader_id(effect.shader_id).is_some() {
        return None;
    }
    if overrides.screen_effects_off || overrides.high_contrast {
        return None;
    }
    let shader = registry.get(effect.shader_id)?;
    if overrides.reduce_motion && !shader.kept_under_reduce_motion {
        return None;
    }
    if !budget.allow_material_passes
        || !(shader.is_window_effect
            || budget.allows_shader_class(shader.compiled.cost.quality_tier))
    {
        return None;
    }
    Some(shader)
}

/// Plans the bounded offscreen `WindowEffect` pre-pass for a combined `Deform` + `WindowEffect`
/// node, shared identically across Tier 0 (CPU), Tier 1 (GLES3), and Tier 2 (Vulkan).
pub fn plan_combined_deform_effect<'a>(
    node: &EvaluatedNode,
    registry: &'a CustomShaderRegistry,
    budget: QualityBudget,
    overrides: AccessibilityOverrides,
) -> Option<CombinedDeformEffectPlan<'a>> {
    let effect = node.surface_effect.as_deref()?;
    let NodeKind::Mesh3D { material, .. } = &node.kind else {
        return None;
    };
    if !matches!(
        crate::effects::builtin_of(&node.kind),
        Some((crate::effects::BuiltinEffect::Deform, _))
    ) {
        return None;
    }
    let surface_id = crate::effects::deform::surface_of(material)?;
    let shader = combined_effect_shader(effect, registry, budget, overrides)?;
    let world_pass = node
        .world_transform
        .transform_rect_aabb(effect.pass_bounds());
    if !world_pass.is_valid() || world_pass.is_empty() {
        return None;
    }
    let rx0 = world_pass.x;
    let ry0 = world_pass.y;
    let rx1 = world_pass.right();
    let ry1 = world_pass.bottom();
    let rw = rx1 - rx0;
    let rh = ry1 - ry0;

    // Align origin to the first viewport pixel center inside `[rx0, rx1)` so every texel in
    // `0..pw × 0..ph` is shaded by the material pass and a flat lattice samples with 0 bilinear
    // phase shift at any scale factor (100%, 125%, 150%, 200% HiDPI).
    let ox = (rx0 - 0.5).ceil();
    let oy = (ry0 - 0.5).ceil();
    let end_x = (rx1 - 0.5).ceil().max(ox + 1.0);
    let end_y = (ry1 - 0.5).ceil().max(oy + 1.0);
    let raw_w = (end_x - ox).max(1.0);
    let raw_h = (end_y - oy).max(1.0);

    let side_cap = (MAX_COMBINED_EFFECT_SIDE as f32 / raw_w)
        .min(MAX_COMBINED_EFFECT_SIDE as f32 / raw_h)
        .min(1.0);
    let area_cap = ((MAX_COMBINED_EFFECT_PIXELS as f64) / (f64::from(raw_w) * f64::from(raw_h)))
        .sqrt()
        .min(1.0) as f32;
    let cap_k = side_cap.min(area_cap);
    let (pw, ph) = if cap_k >= 1.0 - 1e-6 {
        (raw_w as u32, raw_h as u32)
    } else {
        let mut w = (raw_w * cap_k)
            .floor()
            .clamp(1.0, MAX_COMBINED_EFFECT_SIDE as f32) as u32;
        let mut h = (raw_h * cap_k)
            .floor()
            .clamp(1.0, MAX_COMBINED_EFFECT_SIDE as f32) as u32;
        while u64::from(w) * u64::from(h) > MAX_COMBINED_EFFECT_PIXELS {
            if w >= h && w > 1 {
                w -= 1;
            } else if h > 1 {
                h -= 1;
            } else {
                break;
            }
        }
        (w, h)
    };
    let scale = [pw as f32 / raw_w, ph as f32 / raw_h];
    let (tx0, tx1) = if rw >= 1.0 {
        ((rx0 - ox) * scale[0], (rx1 - ox) * scale[0])
    } else {
        (0.0, pw as f32)
    };
    let (ty0, ty1) = if rh >= 1.0 {
        ((ry0 - oy) * scale[1], (ry1 - oy) * scale[1])
    } else {
        (0.0, ph as f32)
    };

    let inputs = if shader.screen_blind {
        if shader.is_window_effect {
            vec![MaterialInput::Surface(surface_id)]
        } else {
            Vec::new()
        }
    } else if effect.reads_backdrop {
        vec![MaterialInput::Surface(surface_id), MaterialInput::Backdrop]
    } else {
        vec![MaterialInput::Surface(surface_id)]
    };

    Some(CombinedDeformEffectPlan {
        shader,
        surface_id,
        target_size: [pw, ph],
        target_origin: [ox, oy],
        scale,
        target_rect: [tx0, ty0, tx1, ty1],
        window_rect: effect.window_uv_rect(),
        window_size: effect.unscaled_size,
        params: effect.uniforms,
        inputs,
        uv_offset: [tx0 / pw as f32, ty0 / ph as f32],
        uv_scale: [(tx1 - tx0) / pw as f32, (ty1 - ty0) / ph as f32],
    })
}

impl CombinedDeformEffectPlan<'_> {
    /// Builds the `MaterialPassUniforms` block for the intermediate offscreen pass (`opacity = 1.0`
    /// so `Deform` applies `effective_opacity` exactly once).
    pub fn uniforms(
        &self,
        frame_inputs: &crate::effects::FrameInputs,
        frame: &Pass3dFrame<'_>,
        input_sizes: [Option<[f32; 3]>; 2],
    ) -> MaterialPassUniforms {
        let seconds = if !self.shader.clock_active(frame.registry) {
            0.0
        } else {
            frame_inputs.window_seconds(Some(self.surface_id), frame.overrides.reduce_motion)
        };
        let time_y = frame_inputs.progress_of(Some(self.surface_id));
        let mut u = MaterialPassUniforms {
            target_size: [
                self.target_size[0] as f32,
                self.target_size[1] as f32,
                self.scale[0],
                1.0,
            ],
            rect: self.target_rect,
            time: [
                seconds,
                time_y,
                if frame.overrides.reduce_motion {
                    1.0
                } else {
                    0.0
                },
                if frame.overrides.high_contrast {
                    1.0
                } else {
                    0.0
                },
            ],
            pointer: if self.shader.pointer_blind {
                [0.0; 4]
            } else {
                let lx = frame.pointer[0] - self.target_origin[0];
                let ly = frame.pointer[1] - self.target_origin[1];
                [lx * self.scale[0], ly * self.scale[1], lx, ly]
            },
            ..MaterialPassUniforms::default()
        };
        u.set_params(self.params);
        let slot = |s: Option<[f32; 3]>| s.map_or([0.0; 4], |[w, h, kind]| [w, h, 1.0, kind]);
        u.input0_size = slot(input_sizes[0]);
        u.input1_size = slot(input_sizes[1]);
        u.window_rect = self.window_rect;
        let [rx, ry] = frame_inputs.morph_reach_of(Some(self.surface_id));
        u.window_size = [self.window_size[0], self.window_size[1], rx, ry];
        u
    }

    /// Per-axis inverse target-to-viewport scale factors (`[1 / scale_x, 1 / scale_y]`) used when
    /// cropping the backdrop into `target_size`.
    pub fn backdrop_inv_scale(&self) -> [f32; 2] {
        [
            if (self.scale[0] - 1.0).abs() < 1e-6 {
                1.0
            } else {
                1.0 / self.scale[0].max(1e-6)
            },
            if (self.scale[1] - 1.0).abs() < 1e-6 {
                1.0
            } else {
                1.0 / self.scale[1].max(1e-6)
            },
        ]
    }
}

/// Returns true when an active custom pass advances a ping-pong simulation or reads the clock
/// (unless Reduce motion, manifest `uses_clock: false`, dry rain-only, or battery holds it still),
/// requiring redraws even when the scene is unchanged.
pub fn scene_needs_live_redraw(
    evaluated: &EvaluatedScene,
    registry: &CustomShaderRegistry,
    budget: QualityBudget,
    overrides: AccessibilityOverrides,
) -> bool {
    if overrides.reduce_motion || registry.is_empty() {
        return false;
    }
    evaluated.nodes.iter().any(|node| match &node.kind {
        NodeKind::MaterialPass { ping_pong_id, .. } => {
            if overrides.strips_node(&node.kind) {
                return false;
            }
            let Some(shader) = custom_pass_shader(&node.kind, registry, budget) else {
                return false;
            };
            ping_pong_id.is_some() || (shader.uses_time && shader.clock_active(registry))
        }
        NodeKind::Mesh3D { .. } => node
            .surface_effect
            .as_deref()
            .and_then(|effect| combined_effect_shader(effect, registry, budget, overrides))
            .is_some_and(|shader| shader.uses_time && shader.clock_active(registry)),
        _ => false,
    })
}

/// Whether anything `evaluated` draws under `budget` follows the pointer: a
/// mesh lit by a pointer-bound light, or a custom material pass that runs
/// and whose shader reads it and is not pointer-blind.
pub fn scene_follows_pointer(
    evaluated: &EvaluatedScene,
    registry: &CustomShaderRegistry,
    budget: QualityBudget,
) -> bool {
    evaluated.nodes.iter().any(|node| match &node.kind {
        NodeKind::Mesh3D { lights, .. } => {
            if let Some(effect) = node.surface_effect.as_deref() {
                combined_effect_shader(effect, registry, budget, AccessibilityOverrides::default())
                    .is_some_and(|s| s.uses_pointer && !s.pointer_blind)
            } else {
                crate::effects::builtin_of(&node.kind).is_none() && has_pointer_light(lights)
            }
        }
        NodeKind::MaterialPass { .. } => custom_pass_shader(&node.kind, registry, budget)
            .is_some_and(|s| s.uses_pointer && !s.pointer_blind),
        _ => false,
    })
}

pub fn shading_for(
    budget: QualityBudget,
    frame: &Pass3dFrame<'_>,
    viewport: [u32; 2],
    linear: bool,
    opacity: f32,
    clip: [f32; 4],
) -> MeshShading {
    MeshShading {
        viewport,
        linear,
        opacity,
        clip,
        pointer: frame.pointer,
        lit: budget.allow_mesh_lighting && budget.max_lights > 0,
        high_contrast: frame.overrides.high_contrast,
        max_lights: budget.max_lights,
    }
}
