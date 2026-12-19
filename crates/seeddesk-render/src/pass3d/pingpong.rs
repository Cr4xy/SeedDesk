//! Validates custom WGSL material shaders (retaining SPIR-V and GLSL ES 3.00) and manages resource
//! textures and double-buffered ping-pong targets.
//! Frame N reads N-1 from read_prev while writing write_next before swapping; Tier 2 uses wgpu
//! textures, Tier 1 GL FBOs, and Tier 0 RGBA8 buffers.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use anyhow::{bail, ensure, Context};
use bytemuck::{Pod, Zeroable};
use seeddesk_scene::{ResourceId, ShaderId};

use super::shaders::{MATERIAL_PASS_FRAGMENT_ENTRY, MATERIAL_PASS_VERTEX_ENTRY};
use super::{PingPongId, MAX_PING_PONG_PIXELS, MAX_PING_PONG_TARGETS, MAX_RESOURCE_TEXTURE_PIXELS};
use crate::effects::BuiltinEffect;
use crate::wgsl::{
    validate_and_compile_with_policy, CompiledShader, ShaderBindingKind, ShaderPolicy,
    ShaderStageKind,
};

pub const MAX_CUSTOM_SHADERS: usize = 64;

pub const MAX_RESOURCE_TEXTURES: usize = 256;

/// The uniform block a custom material shader reads at group 0, binding 0,
/// `std140`-compatible, matching `MaterialPass` in
/// [`super::shaders::MATERIAL_PASS_PRELUDE_WGSL`].
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct MaterialPassUniforms {
    /// The node's sixteen uniforms, four to a row.
    pub params: [[f32; 4]; 4],
    /// The pass target's width and height, its scale from viewport pixels,
    /// and the pass opacity.
    pub target_size: [f32; 4],
    /// The rectangle drawn: left, top, right, bottom in target pixels.
    pub rect: [f32; 4],
    /// Seconds on the shader clock ([`seeddesk_scene::shader_clock_seconds`],
    /// 0 under Reduce motion), the simulation's
    /// iteration, 1 under Reduce motion, 1 under high contrast.
    pub time: [f32; 4],
    /// The pointer in target pixels, then in viewport pixels.
    pub pointer: [f32; 4],
    /// The first input's width and height, 1 when bound, its kind.
    pub input0_size: [f32; 4],
    /// The second input's width and height, 1 when bound, its kind.
    pub input1_size: [f32; 4],
}

impl MaterialPassUniforms {
    pub fn set_params(&mut self, flat: [f32; 16]) {
        for (row, values) in self.params.iter_mut().enumerate() {
            values.copy_from_slice(&flat[row * 4..row * 4 + 4]);
        }
    }

    pub fn input_size(&self, index: usize) -> [f32; 4] {
        if index == 0 {
            self.input0_size
        } else {
            self.input1_size
        }
    }
}

/// Input kind codes in [`MaterialPassUniforms::input0_size`]`[3]`.
pub const INPUT_RESOURCE: f32 = 1.0;
pub const INPUT_SURFACE: f32 = 2.0;
pub const INPUT_BACKDROP: f32 = 3.0;
pub const INPUT_PING_PONG: f32 = 4.0;

#[derive(Clone, Copy, Debug)]
pub struct InputImage<'a> {
    pub width: u32,
    pub height: u32,
    /// Straight RGBA8, row by row.
    pub rgba: &'a [u8],
}

impl InputImage<'_> {
    /// The texel at pixel `p`, clamped to the edge, as `0..1` floats:
    /// the CPU form of the prelude's `load_input0`.
    pub fn load(&self, p: [f32; 2]) -> [f32; 4] {
        if self.width == 0 || self.height == 0 {
            return [0.0; 4];
        }
        let x = (p[0].floor() as i64).clamp(0, i64::from(self.width) - 1) as usize;
        let y = (p[1].floor() as i64).clamp(0, i64::from(self.height) - 1) as usize;
        let at = (y * self.width as usize + x) * 4;
        std::array::from_fn(|c| f32::from(self.rgba[at + c]) / 255.0)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct MaterialFragment<'a> {
    /// The pixel's centre in target pixels.
    pub position: [f32; 2],
    /// Its position in the pass rectangle, `0..1`.
    pub uv: [f32; 2],
    pub uniforms: &'a MaterialPassUniforms,
    pub inputs: [Option<InputImage<'a>>; 2],
}

impl MaterialFragment<'_> {
    /// The texel of input `slot` at pixel `p`, transparent when unbound.
    pub fn load(&self, slot: usize, p: [f32; 2]) -> [f32; 4] {
        self.inputs
            .get(slot)
            .copied()
            .flatten()
            .map_or([0.0; 4], |image| image.load(p))
    }
}

/// The Tier 0 form of a custom material shader: one straight encoded sRGB
/// RGBA colour per pixel, as its WGSL `fs_main` returns.
pub type MaterialCpuHook = Arc<dyn Fn(&MaterialFragment<'_>) -> [f32; 4] + Send + Sync>;

/// Deterministic Tier 0 fallback when a shader lacks a CPU hook: clamps input0 + params[0],
/// accumulating across frames when fed its own ping-pong output.
pub fn reference_material_fragment(fragment: &MaterialFragment<'_>) -> [f32; 4] {
    let prev = fragment.load(0, fragment.position);
    let add = fragment.uniforms.params[0];
    std::array::from_fn(|c| (prev[c] + add[c]).clamp(0.0, 1.0))
}

#[derive(Clone)]
pub struct RegisteredMaterialShader {
    pub shader_id: ShaderId,
    pub compiled: Arc<CompiledShader>,
    /// Distinguishes this registration from an earlier one under the same
    /// id, so backends rebuild pipelines built from the earlier source.
    pub generation: u64,
    pub cpu_hook: Option<MaterialCpuHook>,
    /// Whether the shader reads [`MaterialPassUniforms::time`], so its
    /// output moves with the clock and every frame showing it is drawn.
    pub uses_time: bool,
    /// Whether the shader reads [`MaterialPassUniforms::pointer`], so a
    /// frame showing it is drawn again when the pointer moves.
    pub uses_pointer: bool,
    /// Privacy/sandbox cap set via CustomShaderRegistry::set_input_limits: strips all pass inputs
    /// across every tier so both input slots read transparent.
    pub screen_blind: bool,
    /// Privacy/sandbox cap set via CustomShaderRegistry::set_input_limits: zeroes
    /// MaterialPassUniforms::pointer and suppresses pointer-move redraws.
    pub pointer_blind: bool,
}

impl std::fmt::Debug for RegisteredMaterialShader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegisteredMaterialShader")
            .field("shader_id", &self.shader_id)
            .field("cache_key", &self.compiled.cache_key)
            .field("generation", &self.generation)
            .field("cpu_hook", &self.cpu_hook.is_some())
            .field("uses_time", &self.uses_time)
            .field("uses_pointer", &self.uses_pointer)
            .field("screen_blind", &self.screen_blind)
            .field("pointer_blind", &self.pointer_blind)
            .finish()
    }
}

impl RegisteredMaterialShader {
    /// The registered shader as a [`VerifiedMaterialShader`]: it passed the
    /// material-pass interface check when it was registered, so it can be
    /// registered again without compiling it.
    pub fn verified(&self) -> VerifiedMaterialShader {
        VerifiedMaterialShader {
            compiled: Arc::clone(&self.compiled),
            usage: MaterialUniformUsage {
                time: self.uses_time,
                pointer: self.uses_pointer,
            },
        }
    }
}

/// Which frame-varying uniforms a material shader reads: what decides
/// whether a scene showing it must be drawn every frame, or again when the
/// pointer moves, rather than reusing its idle frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct MaterialUniformUsage {
    time: bool,
    pointer: bool,
}

/// A compiled shader that passed the material-pass interface check, so a
/// renderer can register it without compiling or re-reading it. Only
/// [`Self::verify`], [`Self::prepared`] (or an existing registration) makes one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedMaterialShader {
    compiled: Arc<CompiledShader>,
    usage: MaterialUniformUsage,
}

impl VerifiedMaterialShader {
    /// Validates compiled against MATERIAL_PASS_PRELUDE_WGSL off the drawing thread, matching
    /// CustomShaderRegistry::register.
    pub fn verify(compiled: CompiledShader) -> anyhow::Result<Self> {
        let usage = check_material_interface(&compiled)?;
        Ok(Self {
            compiled: Arc::new(compiled),
            usage,
        })
    }

    /// Wraps a shader already compiled and verified by this same build's theme preparation
    /// (crate::theme_bundle::preparation); trusted without re-parsing.
    pub fn prepared(compiled: CompiledShader, uses_time: bool, uses_pointer: bool) -> Self {
        Self {
            compiled: Arc::new(compiled),
            usage: MaterialUniformUsage {
                time: uses_time,
                pointer: uses_pointer,
            },
        }
    }

    pub fn compiled(&self) -> &CompiledShader {
        &self.compiled
    }

    pub fn uses_time(&self) -> bool {
        self.usage.time
    }

    pub fn uses_pointer(&self) -> bool {
        self.usage.pointer
    }
}

#[derive(Clone, Debug, Default)]
pub struct CustomShaderRegistry {
    shaders: BTreeMap<ShaderId, RegisteredMaterialShader>,
    next_generation: u64,
}

impl CustomShaderRegistry {
    pub const fn new() -> Self {
        Self {
            shaders: BTreeMap::new(),
            next_generation: 0,
        }
    }

    /// Validates wgsl_source under policy and the material-pass interface before replacing
    /// shader_id and its CPU hook; rejects built-in seeddesk:* ids before any tier sees them.
    pub fn register(
        &mut self,
        shader_id: ShaderId,
        wgsl_source: &str,
        policy: &ShaderPolicy,
    ) -> anyhow::Result<CompiledShader> {
        ensure!(
            BuiltinEffect::from_shader_id(shader_id).is_none(),
            "shader id {:#x} belongs to a built-in effect",
            shader_id.0
        );
        ensure!(
            self.shaders.contains_key(&shader_id) || self.shaders.len() < MAX_CUSTOM_SHADERS,
            "at most {MAX_CUSTOM_SHADERS} custom material shaders may be registered"
        );
        let compiled = validate_and_compile_with_policy(wgsl_source, policy)
            .context("the custom material shader was refused")?;
        let usage = check_material_interface(&compiled)?;
        self.insert_checked(shader_id, Arc::new(compiled.clone()), usage);
        Ok(compiled)
    }

    /// Registers a pre-verified shader on the drawing thread without compiling, replacing any prior
    /// registration and CPU hook; rejects seeddesk:* ids and > MAX_CUSTOM_SHADERS.
    pub fn register_verified(
        &mut self,
        shader_id: ShaderId,
        verified: &VerifiedMaterialShader,
    ) -> anyhow::Result<()> {
        ensure!(
            BuiltinEffect::from_shader_id(shader_id).is_none(),
            "shader id {:#x} belongs to a built-in effect",
            shader_id.0
        );
        ensure!(
            self.shaders.contains_key(&shader_id) || self.shaders.len() < MAX_CUSTOM_SHADERS,
            "at most {MAX_CUSTOM_SHADERS} custom material shaders may be registered"
        );
        self.insert_checked(shader_id, Arc::clone(&verified.compiled), verified.usage);
        Ok(())
    }

    fn insert_checked(
        &mut self,
        shader_id: ShaderId,
        compiled: Arc<CompiledShader>,
        usage: MaterialUniformUsage,
    ) {
        self.next_generation = self.next_generation.wrapping_add(1);
        self.shaders.insert(
            shader_id,
            RegisteredMaterialShader {
                shader_id,
                compiled,
                generation: self.next_generation,
                cpu_hook: None,
                uses_time: usage.time,
                uses_pointer: usage.pointer,
                screen_blind: false,
                pointer_blind: false,
            },
        );
    }

    /// Syncs screen_blind and pointer_blind marks across registered shaders (returning whether any
    /// changed) without bumping generation, so backends never rebuild pipelines.
    pub fn set_input_limits(
        &mut self,
        screen_blind: &BTreeSet<ShaderId>,
        pointer_blind: &BTreeSet<ShaderId>,
    ) -> bool {
        let mut changed = false;
        for (id, shader) in &mut self.shaders {
            let screen = screen_blind.contains(id);
            let pointer = pointer_blind.contains(id);
            changed |= shader.screen_blind != screen || shader.pointer_blind != pointer;
            shader.screen_blind = screen;
            shader.pointer_blind = pointer;
        }
        changed
    }

    pub fn set_cpu_hook(
        &mut self,
        shader_id: ShaderId,
        hook: Option<MaterialCpuHook>,
    ) -> anyhow::Result<()> {
        let Some(entry) = self.shaders.get_mut(&shader_id) else {
            bail!("shader id {:#x} is not registered", shader_id.0);
        };
        entry.cpu_hook = hook;
        Ok(())
    }

    pub fn unregister(&mut self, shader_id: ShaderId) -> bool {
        self.shaders.remove(&shader_id).is_some()
    }

    pub fn get(&self, shader_id: ShaderId) -> Option<&RegisteredMaterialShader> {
        self.shaders.get(&shader_id)
    }

    pub fn contains(&self, shader_id: ShaderId) -> bool {
        self.shaders.contains_key(&shader_id)
    }

    pub fn len(&self) -> usize {
        self.shaders.len()
    }

    pub fn is_empty(&self) -> bool {
        self.shaders.is_empty()
    }
}

/// Enforces the material-pass interface (vs_main/fs_main only, no compute; group 0 binding 0
/// uniform block, group 1 bindings 0-1 textures) and returns frame-varying uniform usage.
fn check_material_interface(compiled: &CompiledShader) -> anyhow::Result<MaterialUniformUsage> {
    let has = |name: &str, stage: ShaderStageKind| {
        compiled
            .entry_points
            .iter()
            .any(|ep| ep.name == name && ep.stage == stage)
    };
    ensure!(
        has(MATERIAL_PASS_VERTEX_ENTRY, ShaderStageKind::Vertex),
        "a material shader must declare `@vertex fn {MATERIAL_PASS_VERTEX_ENTRY}`"
    );
    ensure!(
        has(MATERIAL_PASS_FRAGMENT_ENTRY, ShaderStageKind::Fragment),
        "a material shader must declare `@fragment fn {MATERIAL_PASS_FRAGMENT_ENTRY}`"
    );
    ensure!(
        compiled.entry_points.iter().all(|ep| matches!(
            ep.stage,
            ShaderStageKind::Vertex | ShaderStageKind::Fragment
        )),
        "a material shader may declare only vertex and fragment entry points"
    );
    for binding in &compiled.bindings {
        let allowed = match (binding.group, binding.binding) {
            (0, 0) => binding.kind == ShaderBindingKind::UniformBuffer,
            (1, 0) | (1, 1) => binding.kind == ShaderBindingKind::SampledTexture,
            _ => false,
        };
        ensure!(
            allowed,
            "a material shader may not bind {:?} at group {} binding {}",
            binding.kind,
            binding.group,
            binding.binding
        );
    }
    ensure!(
        compiled.glsl_es.len() == 2,
        "a material shader must translate to a GLSL ES 3.00 vertex and fragment stage"
    );
    // The binding types themselves, which every tier's pipeline layout fixes:
    // a uniform block no larger than the one bound, and plain 2D float
    // textures, as `textureLoad` reads them.
    let module = naga::front::wgsl::parse_str(&compiled.normalized_wgsl)
        .map_err(|error| anyhow::anyhow!("{error}"))
        .context("the validated material shader cannot be re-read")?;
    for (_, global) in module.global_variables.iter() {
        let Some(binding) = &global.binding else {
            continue;
        };
        let inner = &module.types[global.ty].inner;
        match (binding.group, binding.binding) {
            (0, 0) => {
                ensure!(
                    global.space == naga::AddressSpace::Uniform,
                    "a material shader's group 0 binding 0 must be a uniform block"
                );
                let size = inner.size(module.to_ctx()) as usize;
                ensure!(
                    size <= std::mem::size_of::<MaterialPassUniforms>(),
                    "a material shader's uniform block of {size} bytes exceeds the {} bytes bound",
                    std::mem::size_of::<MaterialPassUniforms>()
                );
            }
            (1, 0) | (1, 1) => ensure!(
                matches!(
                    inner,
                    naga::TypeInner::Image {
                        dim: naga::ImageDimension::D2,
                        arrayed: false,
                        class: naga::ImageClass::Sampled {
                            kind: naga::ScalarKind::Float,
                            multi: false,
                        },
                    }
                ),
                "a material shader's inputs must be `texture_2d<f32>`"
            ),
            (group, index) => {
                bail!("a material shader may not bind group {group} binding {index}")
            }
        }
    }
    Ok(uniform_usage(&module))
}

const TIME_BYTES: std::ops::Range<u32> = field_bytes(
    std::mem::offset_of!(MaterialPassUniforms, time),
    std::mem::size_of::<[f32; 4]>(),
);
const POINTER_BYTES: std::ops::Range<u32> = field_bytes(
    std::mem::offset_of!(MaterialPassUniforms, pointer),
    std::mem::size_of::<[f32; 4]>(),
);

const fn field_bytes(offset: usize, size: usize) -> std::ops::Range<u32> {
    offset as u32..(offset + size) as u32
}

/// Conservatively scans IR for reads of clock/pointer uniform bytes regardless of member naming;
/// whole-block loads or uncalled functions still count as reads (over-approximating redraws).
fn uniform_usage(module: &naga::Module) -> MaterialUniformUsage {
    let Some((uniform, _)) = module.global_variables.iter().find(|(_, global)| {
        global.space == naga::AddressSpace::Uniform
            && global
                .binding
                .as_ref()
                .is_some_and(|b| b.group == 0 && b.binding == 0)
    }) else {
        return MaterialUniformUsage::default();
    };
    let members = match &module.types[module.global_variables[uniform].ty].inner {
        naga::TypeInner::Struct { members, .. } => Some(members),
        _ => None,
    };
    let overlaps =
        |bytes: &std::ops::Range<u32>, start: u32, end: u32| start < bytes.end && bytes.start < end;
    let mut usage = MaterialUniformUsage::default();
    let functions = module
        .functions
        .iter()
        .map(|(_, function)| function)
        .chain(module.entry_points.iter().map(|ep| &ep.function));
    for function in functions {
        let is_uniform = |handle: naga::Handle<naga::Expression>| {
            matches!(
                function.expressions[handle],
                naga::Expression::GlobalVariable(global) if global == uniform
            )
        };
        for (_, expression) in function.expressions.iter() {
            let (start, end) = match *expression {
                naga::Expression::AccessIndex { base, index } if is_uniform(base) => {
                    match members.and_then(|m| m.get(index as usize)) {
                        Some(member) => {
                            let size = module.types[member.ty].inner.size(module.to_ctx());
                            (member.offset, member.offset.saturating_add(size))
                        }
                        None => (0, u32::MAX),
                    }
                }
                naga::Expression::Access { base, .. } if is_uniform(base) => (0, u32::MAX),
                naga::Expression::Load { pointer } if is_uniform(pointer) => (0, u32::MAX),
                _ => continue,
            };
            usage.time |= overlaps(&TIME_BYTES, start, end);
            usage.pointer |= overlaps(&POINTER_BYTES, start, end);
        }
    }
    usage
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceTexture {
    pub width: u32,
    pub height: u32,
    /// Straight RGBA8, row by row.
    pub rgba: Arc<Vec<u8>>,
    /// Distinguishes this upload from an earlier one under the same id.
    pub generation: u64,
}

impl ResourceTexture {
    pub fn image(&self) -> InputImage<'_> {
        InputImage {
            width: self.width,
            height: self.height,
            rgba: &self.rgba,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ResourceTextureStore {
    textures: BTreeMap<ResourceId, ResourceTexture>,
    next_generation: u64,
}

impl ResourceTextureStore {
    pub const fn new() -> Self {
        Self {
            textures: BTreeMap::new(),
            next_generation: 0,
        }
    }

    /// Registers or replaces `id`, refusing empty, mis-sized or oversized
    /// textures and more than [`MAX_RESOURCE_TEXTURES`] of them.
    pub fn insert(
        &mut self,
        id: ResourceId,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    ) -> anyhow::Result<()> {
        ensure!(
            width > 0 && height > 0,
            "resource texture dimensions must be positive"
        );
        let pixels = u64::from(width) * u64::from(height);
        ensure!(
            pixels <= MAX_RESOURCE_TEXTURE_PIXELS,
            "resource texture {width}x{height} exceeds {MAX_RESOURCE_TEXTURE_PIXELS} pixels"
        );
        ensure!(
            rgba.len() as u64 == pixels * 4,
            "resource texture buffer length {} does not match {width}x{height}x4",
            rgba.len()
        );
        ensure!(
            self.textures.contains_key(&id) || self.textures.len() < MAX_RESOURCE_TEXTURES,
            "at most {MAX_RESOURCE_TEXTURES} resource textures may be registered"
        );
        self.next_generation = self.next_generation.wrapping_add(1);
        self.textures.insert(
            id,
            ResourceTexture {
                width,
                height,
                rgba: Arc::new(rgba),
                generation: self.next_generation,
            },
        );
        Ok(())
    }

    pub fn remove(&mut self, id: ResourceId) -> bool {
        self.textures.remove(&id).is_some()
    }

    pub fn get(&self, id: ResourceId) -> Option<&ResourceTexture> {
        self.textures.get(&id)
    }

    pub fn ids(&self) -> impl Iterator<Item = ResourceId> + '_ {
        self.textures.keys().copied()
    }

    pub fn len(&self) -> usize {
        self.textures.len()
    }

    pub fn is_empty(&self) -> bool {
        self.textures.is_empty()
    }
}

/// The size of a ping-pong target for `viewport` at `scale`: at least one
/// pixel each way, and scaled down further to hold at most
/// [`MAX_PING_PONG_PIXELS`].
pub fn ping_pong_size(viewport: [u32; 2], scale: f32) -> [u32; 2] {
    let scale = if scale.is_finite() {
        scale.clamp(0.05, 1.0)
    } else {
        1.0
    };
    let mut w = ((viewport[0] as f32 * scale).floor() as u32).max(1);
    let mut h = ((viewport[1] as f32 * scale).floor() as u32).max(1);
    let pixels = u64::from(w) * u64::from(h);
    if pixels > MAX_PING_PONG_PIXELS {
        let shrink = (MAX_PING_PONG_PIXELS as f64 / pixels as f64).sqrt();
        w = ((f64::from(w) * shrink).floor() as u32).max(1);
        h = ((f64::from(h) * shrink).floor() as u32).max(1);
    }
    [w, h]
}

#[derive(Clone, Debug)]
pub struct PingPongEntry<T> {
    pub size: [u32; 2],
    targets: [T; 2],
    read: usize,
    /// How many passes have written this simulation.
    pub iterations: u64,
    last_used: u64,
}

impl<T> PingPongEntry<T> {
    pub fn read_prev(&self) -> &T {
        &self.targets[self.read]
    }

    pub fn write_next(&self) -> &T {
        &self.targets[1 - self.read]
    }

    /// Both targets: `(read_prev, write_next)`.
    pub fn pair_mut(&mut self) -> (&mut T, &mut T) {
        let [a, b] = &mut self.targets;
        if self.read == 0 {
            (a, b)
        } else {
            (b, a)
        }
    }

    pub fn swap(&mut self) {
        self.read = 1 - self.read;
        self.iterations = self.iterations.saturating_add(1);
    }
}

/// The bounded pool of ping-pong simulations one backend keeps, evicting
/// the least recently used when [`MAX_PING_PONG_TARGETS`] are held.
///
/// Every render target (an output's plane, a capture; see
/// [`crate::engine::SceneRenderer::set_render_target_key`]) keeps its own
/// simulations, sharing the pool's [`MAX_PING_PONG_TARGETS`]: entries are
/// keyed by `(render target, simulation id)`, and
/// the id-taking methods address the target [`Self::set_target`] chose. Two
/// outputs showing the same simulation id therefore neither share a buffer,
/// step it twice a refresh, nor reallocate it when their sizes differ.
#[derive(Clone, Debug)]
pub struct PingPongPool<T> {
    entries: BTreeMap<(u64, PingPongId), PingPongEntry<T>>,
    target: u64,
    tick: u64,
}

impl<T> Default for PingPongPool<T> {
    fn default() -> Self {
        Self {
            entries: BTreeMap::new(),
            target: 0,
            tick: 0,
        }
    }
}

impl<T> PingPongPool<T> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Chooses the render target whose simulations the id-taking methods
    /// address; the default is `0`.
    pub fn set_target(&mut self, target: u64) {
        self.target = target;
    }

    pub fn target(&self) -> u64 {
        self.target
    }

    /// How many simulations the pool holds, over every render target.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Whether the current render target holds simulation `id`.
    pub fn contains(&self, id: PingPongId) -> bool {
        self.entries.contains_key(&(self.target, id))
    }

    /// The current render target's simulation `id` when it holds targets of
    /// `size`, marked used.
    pub fn get_mut(&mut self, id: PingPongId, size: [u32; 2]) -> Option<&mut PingPongEntry<T>> {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        let entry = self
            .entries
            .get_mut(&(self.target, id))
            .filter(|e| e.size == size)?;
        entry.last_used = tick;
        Some(entry)
    }

    /// The current render target's simulation `id` whatever its size,
    /// without marking it used.
    pub fn peek(&self, id: PingPongId) -> Option<&PingPongEntry<T>> {
        self.entries.get(&(self.target, id))
    }

    /// Stores freshly allocated targets for the current render target's
    /// simulation `id`; returns the targets it replaced or evicted, for the
    /// backend to release.
    pub fn insert(&mut self, id: PingPongId, size: [u32; 2], targets: [T; 2]) -> Vec<[T; 2]> {
        let key = (self.target, id);
        let mut released = Vec::new();
        if let Some(old) = self.entries.remove(&key) {
            released.push(old.targets);
        }
        while self.entries.len() >= MAX_PING_PONG_TARGETS {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(key, _)| *key)
            else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest) {
                released.push(evicted.targets);
            }
        }
        self.tick = self.tick.wrapping_add(1);
        self.entries.insert(
            key,
            PingPongEntry {
                size,
                targets,
                read: 0,
                iterations: 0,
                last_used: self.tick,
            },
        );
        released
    }

    /// Drops simulation `id` on every render target, returning its targets.
    pub fn remove(&mut self, id: PingPongId) -> Vec<[T; 2]> {
        self.take_where(|(_, sim)| *sim == id)
    }

    /// Drops every simulation render target `target` holds, returning their
    /// targets: for a render target that will not draw again.
    pub fn forget_target(&mut self, target: u64) -> Vec<[T; 2]> {
        self.take_where(|(owner, _)| *owner == target)
    }

    pub fn drain(&mut self) -> Vec<[T; 2]> {
        std::mem::take(&mut self.entries)
            .into_values()
            .map(|e| e.targets)
            .collect()
    }

    fn take_where(&mut self, matches: impl Fn(&(u64, PingPongId)) -> bool) -> Vec<[T; 2]> {
        let keys: Vec<_> = self
            .entries
            .keys()
            .copied()
            .filter(|k| matches(k))
            .collect();
        keys.into_iter()
            .filter_map(|key| self.entries.remove(&key))
            .map(|e| e.targets)
            .collect()
    }
}
