//! Validates custom WGSL material shaders (retaining SPIR-V and GLSL ES 3.00) and manages resource
//! textures and double-buffered ping-pong targets.
//! Frame N reads N-1 from read_prev while writing write_next before swapping; Tier 2 uses wgpu
//! textures, Tier 1 GL FBOs, and Tier 0 plain buffers, each in the simulation's
//! [`PingPongFormat`].

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

use anyhow::{bail, ensure, Context};
use bytemuck::{Pod, Zeroable};
use seeddesk_scene::{ResourceId, ShaderId};

use super::shaders::{MATERIAL_PASS_FRAGMENT_ENTRY, MATERIAL_PASS_VERTEX_ENTRY};
use super::{
    PingPongId, MAX_DATA_TEXTURE_BYTES, MAX_PING_PONG_BYTES, MAX_PING_PONG_TARGETS,
    MAX_RESOURCE_TEXTURE_PIXELS,
};
use crate::effects::BuiltinEffect;
use crate::wgsl::{
    validate_and_compile_with_policy, CompiledShader, CpuShader, ShaderBindingKind, ShaderPolicy,
    ShaderStageKind,
};

pub const MAX_CUSTOM_SHADERS: usize = 64;

pub const MAX_RESOURCE_TEXTURES: usize = 256;

/// Dedicated non-starvable slots in [`ResourceTextureStore`] reserved exclusively for declarative
/// custom particle sprites (`MAX_CUSTOM_PARTICLE_SPRITES`), so filling general theme/mesh resource
/// textures can never starve or desync the host↔daemon 16-entry sprite cache.
pub const MAX_PARTICLE_SPRITE_RESOURCE_TEXTURES: usize = 16;

/// Dedicated non-starvable slots in [`ResourceTextureStore`] reserved exclusively for session-wide
/// world-module dynamic `RGBA32F` data textures (`MAX_DATA_TEXTURE_SLOTS`), disjoint from both
/// general resource textures and the 16 custom particle-sprite slots.
pub const MAX_WORLD_DATA_RESOURCE_TEXTURES: usize = crate::sandbox::MAX_DATA_TEXTURE_SLOTS;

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
    /// Seconds on the shader clock ([`seeddesk_scene::shader_clock_seconds`], or per-surface
    /// `transition_time_seconds` for custom `WindowEffect` passes; 0 under Reduce motion), the
    /// simulation's iteration (or transition progress `0.0..=1.0` for non-ping-pong custom
    /// `WindowEffect` passes), 1 under Reduce motion, 1 under high contrast.
    pub time: [f32; 4],
    /// The pointer in target pixels, then in viewport pixels.
    pub pointer: [f32; 4],
    /// The first input's width and height, 1 when bound, its kind.
    pub input0_size: [f32; 4],
    /// The second input's width and height, 1 when bound, its kind.
    pub input1_size: [f32; 4],
    /// Environment parameters: local time-of-day fraction (`0..1`), `1` when raining, `1` when
    /// measuring ground-only readability without bright moving specks, `0` reserved.
    pub env: [f32; 4],
    /// Desktop background base color (straight sRGB RGBA `0..1`) supplied by the engine for
    /// `LivingBackground` passes (zero for other roles).
    pub base_color: [f32; 4],
    /// For a pass wrapping a window, the window's own frame inside the pass in `uv`: left, top,
    /// right and bottom (`[0, 0, 1, 1]` without a margin). Zero for every other pass.
    pub window_rect: [f32; 4],
    /// For a pass wrapping a window, the width and height of its frame in logical pixels, whatever
    /// the display's scale and however the window is scaled on its way; `0` reserved. Zero for
    /// every other pass.
    pub window_size: [f32; 4],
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

/// How a simulation's targets, or a resource texture, hold their four channels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PingPongFormat {
    /// 8 bits a channel, 0 to 1: pictures, and what every simulation not set otherwise uses.
    #[default]
    Rgba8,
    /// IEEE half floats: signed and past 1, to about three digits.
    Rgba16f,
    /// Single floats, kept exactly.
    Rgba32f,
}

impl PingPongFormat {
    pub const fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Rgba8 => 4,
            Self::Rgba16f => 8,
            Self::Rgba32f => 16,
        }
    }

    /// The most pixels one simulation target holds in this format, within
    /// [`MAX_PING_PONG_BYTES`].
    pub const fn max_target_pixels(self) -> u64 {
        MAX_PING_PONG_BYTES / self.bytes_per_pixel() as u64
    }

    /// Stores `texel` as this format does: rounded to 8 bits, to the nearest half float, or
    /// exactly.
    #[inline]
    pub fn encode(self, texel: [f32; 4], out: &mut [u8]) {
        for (channel, value) in texel.into_iter().enumerate() {
            match self {
                Self::Rgba8 => out[channel] = to_unorm8(value),
                Self::Rgba16f => out[channel * 2..channel * 2 + 2]
                    .copy_from_slice(&f32_to_half(value).to_ne_bytes()),
                Self::Rgba32f => {
                    out[channel * 4..channel * 4 + 4].copy_from_slice(&value.to_ne_bytes());
                }
            }
        }
    }

    /// [`Self::encode`] for a run of texels given channel by channel, as many as `out` holds.
    pub(super) fn encode_run<const N: usize>(self, channels: &[[f32; N]; 4], out: &mut [u8]) {
        if self == Self::Rgba8 {
            let mut texels = [0u32; N];
            for (index, channel) in channels.iter().enumerate() {
                let shift = index * 8;
                for (texel, value) in texels.iter_mut().zip(channel) {
                    *texel |= u32::from(to_unorm8(*value)) << shift;
                }
            }
            for (out, texel) in out.as_chunks_mut::<4>().0.iter_mut().zip(texels) {
                *out = texel.to_le_bytes();
            }
            return;
        }
        for (at, out) in out.chunks_exact_mut(self.bytes_per_pixel()).enumerate() {
            self.encode(std::array::from_fn(|c| channels[c][at]), out);
        }
    }

    /// The texel `bytes` holds, the first [`Self::bytes_per_pixel`] of them.
    pub fn decode(self, bytes: &[u8]) -> [f32; 4] {
        InputImage {
            width: 1,
            height: 1,
            format: self,
            rgba: bytes,
        }
        .texel(0, 0)
    }
}

/// The nearest of the 256 values 8 bits hold; 0 for what is no number.
#[inline(always)]
fn to_unorm8(value: f32) -> u8 {
    // Added to 2^23, the nearest whole number is the low bits of the sum. The compiler turns
    // this into vector code, and a conversion to `u8` not.
    let held = if value > 0.0 { value.min(1.0) } else { 0.0 };
    (held * 255.0 + 8_388_608.0).to_bits() as u8
}

#[inline(always)]
fn unorm8(bytes: [u8; 4], channel: usize) -> f32 {
    ((u32::from_le_bytes(bytes) >> (channel * 8)) & 0xff) as f32 / 255.0
}

#[inline(always)]
fn half(bytes: [u8; 8], channel: usize) -> f32 {
    half_to_f32(u16::from_ne_bytes([
        bytes[channel * 2],
        bytes[channel * 2 + 1],
    ]))
}

#[inline(always)]
fn float(bytes: [u8; 16], channel: usize) -> f32 {
    let at = channel * 4;
    f32::from_ne_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

/// `value` as the nearest IEEE half float, halves to even.
#[inline]
pub fn f32_to_half(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = (bits >> 16) as u16 & 0x8000;
    let size = bits & 0x7fff_ffff;
    let magnitude = if size > 0x7f80_0000 {
        0x7e00
    } else if size >= 0x477f_f000 {
        // Rounds past the largest half float.
        0x7c00
    } else if size < 0x3880_0000 {
        // Below the smallest normal half float. A float just above 0.5 counts in the same steps.
        (f32::from_bits(size) + 0.5).to_bits() - 0.5f32.to_bits()
    } else {
        let rebiased = size - (112 << 23);
        (rebiased + 0xfff + ((rebiased >> 13) & 1)) >> 13
    };
    sign | magnitude as u16
}

#[inline(always)]
pub fn half_to_f32(half: u16) -> f32 {
    /// 2^112, what the exponents' biases differ by.
    const REBIAS: f32 = f32::from_bits(0x7780_0000);
    let half = u32::from(half);
    let finite = (f32::from_bits((half & 0x7fff) << 13) * REBIAS).to_bits();
    let special = if half & 0x7c00 == 0x7c00 {
        0x7f80_0000
    } else {
        0
    };
    f32::from_bits(finite | special | (half & 0x8000) << 16)
}

#[derive(Clone, Copy, Debug)]
pub struct InputImage<'a> {
    pub width: u32,
    pub height: u32,
    pub format: PingPongFormat,
    /// Straight RGBA in `format`, row by row.
    pub rgba: &'a [u8],
}

impl<'a> InputImage<'a> {
    pub fn rgba8(width: u32, height: u32, rgba: &'a [u8]) -> Self {
        Self {
            width,
            height,
            format: PingPongFormat::Rgba8,
            rgba,
        }
    }

    /// The texel at pixel `p`, clamped to the edge: the CPU form of the prelude's
    /// `load_input0`.
    pub fn load(&self, p: [f32; 2]) -> [f32; 4] {
        self.texel(p[0].floor() as i32, p[1].floor() as i32)
    }

    /// The texel at `x`, `y`, clamped to the edge; transparent in an image without any.
    pub fn texel(&self, x: i32, y: i32) -> [f32; 4] {
        self.texels(&[x; 1], &[y; 1]).map(|[channel]| channel)
    }

    /// [`Self::texel`] for many coordinates at once, channel by channel.
    #[inline]
    pub fn texels<const N: usize>(&self, x: &[i32; N], y: &[i32; N]) -> [[f32; N]; 4] {
        match self.format {
            PingPongFormat::Rgba8 => self.texels_as(x, y, unorm8),
            PingPongFormat::Rgba16f => self.texels_as(x, y, half),
            PingPongFormat::Rgba32f => self.texels_as(x, y, float),
        }
    }

    #[inline(always)]
    fn texels_as<const N: usize, const BYTES: usize>(
        &self,
        x: &[i32; N],
        y: &[i32; N],
        channel: impl Fn([u8; BYTES], usize) -> f32,
    ) -> [[f32; N]; 4] {
        let [width, height] = [self.width, self.height].map(|side| side as usize);
        let mut out = [[0.0; N]; 4];
        let texels = self.rgba.as_chunks::<BYTES>().0;
        if N == 0 || width == 0 || height == 0 || texels.len() < width * height {
            return out;
        }
        let mut found = [[0u8; BYTES]; N];
        let one_row = y.iter().all(|row| *row == y[0]);
        let row = |y: i32| y.clamp(0, height as i32 - 1) as usize * width;
        let column = |x: i32| x.clamp(0, width as i32 - 1) as usize;
        if one_row && x.iter().all(|x_here| *x_here == x[0]) {
            // Data is often read at one place by every pixel.
            let texel = texels[row(y[0]) + column(x[0])];
            return std::array::from_fn(|c| [channel(texel, c); N]);
        }
        // Neighbouring pixels usually read neighbouring texels.
        let along = (0i32..)
            .zip(x)
            .all(|(at, x_here)| x_here.wrapping_sub(at) == x[0]);
        if one_row && along && x[0] >= 0 && x[0] as usize + N <= width {
            let first = row(y[0]) + x[0] as usize;
            found.copy_from_slice(&texels[first..first + N]);
        } else {
            for (found, (x, y)) in found.iter_mut().zip(x.iter().zip(y)) {
                *found = texels[row(*y) + column(*x)];
            }
        }
        for (c, out) in out.iter_mut().enumerate() {
            for (out, texel) in out.iter_mut().zip(&found) {
                *out = channel(*texel, c);
            }
        }
        out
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

/// Deterministic Tier 0 stand-in for a shader with neither a CPU hook nor a program the CPU
/// evaluator could lower, which registration refuses: clamps input0 + params[0],
/// accumulating across frames when fed its own ping-pong output.
pub fn reference_material_fragment(fragment: &MaterialFragment<'_>) -> [f32; 4] {
    let prev = fragment.load(0, fragment.position);
    let add = fragment.uniforms.params[0];
    std::array::from_fn(|c| (prev[c] + add[c]).clamp(0.0, 1.0))
}

/// A compiled shader's Tier 0 program, lowered from its WGSL by whatever checks it, or by the
/// first Tier 0 frame that draws it. The GPU tiers never ask for it.
#[derive(Clone, Debug, Default)]
struct CpuProgram(Arc<OnceLock<Option<CpuShader>>>);

impl CpuProgram {
    fn lowered(shader: CpuShader) -> Self {
        Self(Arc::new(OnceLock::from(Some(shader))))
    }

    fn of(&self, compiled: &CompiledShader) -> Option<&CpuShader> {
        self.0
            .get_or_init(|| {
                naga::front::wgsl::parse_str(&compiled.normalized_wgsl)
                    .map_err(anyhow::Error::new)
                    .and_then(|module| lower_for_cpu(&module))
                    .inspect_err(|error| {
                        tracing::warn!(error = %format!("{error:#}"), "a material shader cannot run on the CPU");
                    })
                    .ok()
            })
            .as_ref()
    }
}

fn lower_for_cpu(module: &naga::Module) -> anyhow::Result<CpuShader> {
    CpuShader::from_material(
        module,
        MATERIAL_PASS_VERTEX_ENTRY,
        MATERIAL_PASS_FRAGMENT_ENTRY,
    )
}

#[derive(Clone)]
pub struct RegisteredMaterialShader {
    pub shader_id: ShaderId,
    pub compiled: Arc<CompiledShader>,
    /// Distinguishes this registration from an earlier one under the same
    /// id, so backends rebuild pipelines built from the earlier source.
    pub generation: u64,
    /// Takes the place of the shader's own Tier 0 program ([`Self::cpu_shader`]).
    pub cpu_hook: Option<MaterialCpuHook>,
    cpu_program: CpuProgram,
    /// Whether the shader reads [`MaterialPassUniforms::time`], so its
    /// output moves with the clock and every frame showing it is drawn.
    pub uses_time: bool,
    /// Whether the shader reads [`MaterialPassUniforms::pointer`], so a
    /// frame showing it is drawn again when the pointer moves.
    pub uses_pointer: bool,
    /// Privacy/sandbox cap set via CustomShaderRegistry::set_input_limits: strips pass inputs
    /// across every tier (keeping only slot 0 own `Surface` when `is_window_effect` is true).
    pub screen_blind: bool,
    /// Privacy/sandbox cap set via CustomShaderRegistry::set_input_limits: zeroes
    /// MaterialPassUniforms::pointer and suppresses pointer-move redraws.
    pub pointer_blind: bool,
    /// True only when this shader is registered for `BundleMaterialRole::WindowEffect`.
    /// Controls whether `screen_blind` preserves slot 0 (`MaterialInput::Surface` of the wrapped
    /// window) while still blocking backdrop and other client surfaces, and keeps the effect at
    /// every quality level that draws materials at all, whatever its shader costs.
    pub is_window_effect: bool,
    /// True when this shader is registered for `BundleMaterialRole::LivingBackground`.
    /// Controls whether `mp.env.xy` and `mp.base_color` carry live environment state and exempts
    /// wallpapers from quality-ladder drops.
    pub is_living_background: bool,
    /// True when this shader is registered for `BundleMaterialRole::ScreenPost`.
    /// Controls whether battery / still policy freezes `mp.time.x = 0.0` and idle redraws.
    pub is_screen_post: bool,
    /// Whether the bundle manifest permits this pass to advance with the clock (`uses_clock`,
    /// `LivingBackground` with `uses_rain`, or `PingPongSim`). Defaults to `true` for direct
    /// `register()` calls.
    pub clock_allowed: bool,
    /// True when this living-background shader uses the clock only while raining
    /// (`!uses_clock && uses_rain`), so idle frames stay still when dry.
    pub clock_requires_rain: bool,
    /// Whether this shader stays active (held still) when `AccessibilityOverrides::reduce_motion`
    /// is enabled (`BundleMaterial::kept_under_reduce_motion`). Defaults to `false` for direct
    /// registrations.
    pub kept_under_reduce_motion: bool,
    /// True when entry-point-reachable WGSL statically references `input0` (group 1, binding 0).
    pub reads_input0: bool,
    /// The same for `input1` (group 1, binding 1).
    pub reads_input1: bool,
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
            .field("kept_under_reduce_motion", &self.kept_under_reduce_motion)
            .field("is_living_background", &self.is_living_background)
            .field("is_screen_post", &self.is_screen_post)
            .field("clock_allowed", &self.clock_allowed)
            .field("clock_requires_rain", &self.clock_requires_rain)
            .field("reads_input0", &self.reads_input0)
            .field("reads_input1", &self.reads_input1)
            .finish()
    }
}

impl RegisteredMaterialShader {
    /// The shader's `fs_main` as Tier 0 runs it.
    pub fn cpu_shader(&self) -> Option<&CpuShader> {
        self.cpu_program.of(&self.compiled)
    }

    /// Whether this shader's frame clock should advance under `registry`'s live environment state
    /// (`clock_allowed`, battery stillness for `ScreenPost`, and rain-gating for rain-only
    /// living backgrounds).
    pub fn clock_active(&self, registry: &CustomShaderRegistry) -> bool {
        if !self.clock_allowed {
            return false;
        }
        if self.is_screen_post && registry.screen_post_still() {
            return false;
        }
        if self.clock_requires_rain && !registry.env_rain() {
            return false;
        }
        true
    }

    /// The registered shader as a [`VerifiedMaterialShader`]: it passed the
    /// material-pass interface check when it was registered, so it can be
    /// registered again without compiling it.
    pub fn verified(&self) -> VerifiedMaterialShader {
        VerifiedMaterialShader {
            compiled: Arc::clone(&self.compiled),
            usage: MaterialUniformUsage {
                time: self.uses_time,
                pointer: self.uses_pointer,
                reads_input0: self.reads_input0,
                reads_input1: self.reads_input1,
            },
            cpu_program: self.cpu_program.clone(),
        }
    }
}

/// Which frame-varying uniforms and inputs a material shader reads: decides whether a scene
/// showing it must redraw on clock/pointer changes, whether a `ScreenPost` reads `input0` and
/// whether a `WindowEffect` reads `input1`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct MaterialUniformUsage {
    time: bool,
    pointer: bool,
    reads_input0: bool,
    reads_input1: bool,
}

/// A compiled shader that passed the material-pass interface check, so a
/// renderer can register it without compiling or re-reading it. Only
/// [`Self::verify`], [`Self::prepared`] (or an existing registration) makes one.
#[derive(Clone, Debug)]
pub struct VerifiedMaterialShader {
    compiled: Arc<CompiledShader>,
    usage: MaterialUniformUsage,
    cpu_program: CpuProgram,
}

/// The CPU program follows from the compiled shader, whether or not it was lowered yet.
impl PartialEq for VerifiedMaterialShader {
    fn eq(&self, other: &Self) -> bool {
        self.compiled == other.compiled && self.usage == other.usage
    }
}

impl Eq for VerifiedMaterialShader {}

impl VerifiedMaterialShader {
    /// Validates compiled against MATERIAL_PASS_PRELUDE_WGSL off the drawing thread, matching
    /// CustomShaderRegistry::register.
    pub fn verify(compiled: CompiledShader) -> anyhow::Result<Self> {
        let (usage, cpu) = check_material_interface(&compiled)?;
        Ok(Self {
            compiled: Arc::new(compiled),
            usage,
            cpu_program: CpuProgram::lowered(cpu),
        })
    }

    /// Wraps a shader already compiled and verified by this same build's theme preparation
    /// (crate::theme_bundle::preparation); trusted without re-parsing.
    pub fn prepared(
        compiled: CompiledShader,
        uses_time: bool,
        uses_pointer: bool,
        reads_input0: bool,
        reads_input1: bool,
    ) -> Self {
        Self {
            compiled: Arc::new(compiled),
            usage: MaterialUniformUsage {
                time: uses_time,
                pointer: uses_pointer,
                reads_input0,
                reads_input1,
            },
            cpu_program: CpuProgram::default(),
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

    pub fn reads_input0(&self) -> bool {
        self.usage.reads_input0
    }

    pub fn reads_input1(&self) -> bool {
        self.usage.reads_input1
    }
}

#[derive(Clone, Debug)]
pub struct CustomShaderRegistry {
    shaders: BTreeMap<ShaderId, RegisteredMaterialShader>,
    next_generation: u64,
    /// The simulations not held in [`PingPongFormat::Rgba8`].
    ping_pong_formats: BTreeMap<PingPongId, PingPongFormat>,
    /// The simulations whose targets are smaller than the display, as a fraction of it each way.
    ping_pong_scales: BTreeMap<PingPongId, f32>,
    /// Local time-of-day fraction (`0..1`) supplied to `LivingBackground` passes via `mp.env.x`.
    env_day: f32,
    /// Live rain flag supplied to `LivingBackground` passes via `mp.env.y`.
    env_rain: bool,
    /// When true (e.g. running on battery), `ScreenPost` passes freeze `mp.time.x = 0.0` and stop
    /// scheduling idle redraws.
    screen_post_still: bool,
    /// When true, sets `mp.env.z = 1.0` so living-background readability probes evaluate the
    /// broad ground alone without bright sparse specks.
    ground_only: bool,
}

impl Default for CustomShaderRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl CustomShaderRegistry {
    pub const fn new() -> Self {
        Self {
            shaders: BTreeMap::new(),
            next_generation: 0,
            ping_pong_formats: BTreeMap::new(),
            ping_pong_scales: BTreeMap::new(),
            env_day: 0.5,
            env_rain: false,
            screen_post_still: false,
            ground_only: false,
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
        self.insert_checked(
            shader_id,
            &VerifiedMaterialShader::verify(compiled.clone())?,
        );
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
        self.insert_checked(shader_id, verified);
        Ok(())
    }

    fn insert_checked(&mut self, shader_id: ShaderId, verified: &VerifiedMaterialShader) {
        self.next_generation = self.next_generation.wrapping_add(1);
        self.shaders.insert(
            shader_id,
            RegisteredMaterialShader {
                shader_id,
                compiled: Arc::clone(&verified.compiled),
                generation: self.next_generation,
                cpu_hook: None,
                cpu_program: verified.cpu_program.clone(),
                uses_time: verified.usage.time,
                uses_pointer: verified.usage.pointer,
                screen_blind: false,
                pointer_blind: false,
                is_window_effect: false,
                is_living_background: false,
                is_screen_post: false,
                clock_allowed: true,
                clock_requires_rain: false,
                kept_under_reduce_motion: false,
                reads_input0: verified.usage.reads_input0,
                reads_input1: verified.usage.reads_input1,
            },
        );
    }

    /// Marks whether `shader_id` remains active (held still) under `reduce_motion`.
    /// Returns whether the stored mark changed.
    pub fn set_kept_under_reduce_motion(
        &mut self,
        shader_id: ShaderId,
        kept_under_reduce_motion: bool,
    ) -> bool {
        let Some(shader) = self.shaders.get_mut(&shader_id) else {
            return false;
        };
        if shader.kept_under_reduce_motion == kept_under_reduce_motion {
            return false;
        }
        shader.kept_under_reduce_motion = kept_under_reduce_motion;
        true
    }

    /// Marks whether `shader_id` was registered for `BundleMaterialRole::WindowEffect`.
    /// Returns whether the stored mark changed.
    pub fn set_window_effect_role(&mut self, shader_id: ShaderId, is_window_effect: bool) -> bool {
        let Some(shader) = self.shaders.get_mut(&shader_id) else {
            return false;
        };
        if shader.is_window_effect == is_window_effect {
            return false;
        }
        shader.is_window_effect = is_window_effect;
        true
    }

    /// Marks whether `shader_id` was registered for `BundleMaterialRole::LivingBackground` and
    /// whether its clock runs only while raining. Returns whether either mark changed.
    pub fn set_living_background_role(
        &mut self,
        shader_id: ShaderId,
        is_living_background: bool,
        clock_requires_rain: bool,
    ) -> bool {
        let Some(shader) = self.shaders.get_mut(&shader_id) else {
            return false;
        };
        let clock_requires_rain = is_living_background && clock_requires_rain;
        if shader.is_living_background == is_living_background
            && shader.clock_requires_rain == clock_requires_rain
        {
            return false;
        }
        shader.is_living_background = is_living_background;
        shader.clock_requires_rain = clock_requires_rain;
        true
    }

    /// Marks whether `shader_id` was registered for `BundleMaterialRole::ScreenPost`.
    /// Returns whether the stored mark changed.
    pub fn set_screen_post_role(&mut self, shader_id: ShaderId, is_screen_post: bool) -> bool {
        let Some(shader) = self.shaders.get_mut(&shader_id) else {
            return false;
        };
        if shader.is_screen_post == is_screen_post {
            return false;
        }
        shader.is_screen_post = is_screen_post;
        true
    }

    /// Marks whether `shader_id` is permitted by its bundle manifest to advance with the clock.
    /// Returns whether the stored mark changed.
    pub fn set_clock_allowed(&mut self, shader_id: ShaderId, clock_allowed: bool) -> bool {
        let Some(shader) = self.shaders.get_mut(&shader_id) else {
            return false;
        };
        if shader.clock_allowed == clock_allowed {
            return false;
        }
        shader.clock_allowed = clock_allowed;
        true
    }

    /// Updates the live material environment (`day`, `rain`, `screen_post_still`). Returns
    /// whether any field changed.
    pub fn set_material_environment(
        &mut self,
        day: f32,
        rain: bool,
        screen_post_still: bool,
    ) -> bool {
        let day = if day.is_finite() {
            day.clamp(0.0, 1.0)
        } else {
            0.5
        };
        if self.env_day.to_bits() == day.to_bits()
            && self.env_rain == rain
            && self.screen_post_still == screen_post_still
        {
            return false;
        }
        self.env_day = day;
        self.env_rain = rain;
        self.screen_post_still = screen_post_still;
        true
    }

    pub const fn env_day(&self) -> f32 {
        self.env_day
    }

    pub const fn env_rain(&self) -> bool {
        self.env_rain
    }

    pub const fn screen_post_still(&self) -> bool {
        self.screen_post_still
    }

    /// Sets whether living-background passes receive `mp.env.z = 1.0` (ground-only readability
    /// measurement). Returns whether the flag changed.
    pub fn set_ground_only(&mut self, ground_only: bool) -> bool {
        if self.ground_only == ground_only {
            return false;
        }
        self.ground_only = ground_only;
        true
    }

    pub const fn ground_only(&self) -> bool {
        self.ground_only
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

    /// Chooses how simulation `id` holds its state, on every render target; returns whether that
    /// changed. Its targets start over in the new format the next time it runs.
    pub fn set_ping_pong_format(&mut self, id: PingPongId, format: PingPongFormat) -> bool {
        let before = self.ping_pong_format(id);
        if format == PingPongFormat::Rgba8 {
            self.ping_pong_formats.remove(&id);
        } else {
            self.ping_pong_formats.insert(id, format);
        }
        before != format
    }

    pub fn ping_pong_format(&self, id: PingPongId) -> PingPongFormat {
        self.ping_pong_formats.get(&id).copied().unwrap_or_default()
    }

    /// Chooses the size of simulation `id`'s targets as a fraction of the display each way, held
    /// to `0.05..=1.0` (a value that is no number means full size); returns whether that changed.
    /// The quality budget's own scale still applies on top.
    pub fn set_ping_pong_scale(&mut self, id: PingPongId, scale: f32) -> bool {
        let before = self.ping_pong_scale(id);
        let scale = clamp_ping_pong_scale(scale);
        if scale >= 1.0 {
            self.ping_pong_scales.remove(&id);
        } else {
            self.ping_pong_scales.insert(id, scale);
        }
        before.to_bits() != scale.to_bits()
    }

    /// The fraction of the display simulation `id`'s targets cover each way; `1.0` unless set.
    pub fn ping_pong_scale(&self, id: PingPongId) -> f32 {
        self.ping_pong_scales.get(&id).copied().unwrap_or(1.0)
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
/// uniform block, group 1 bindings 0-1 textures) and the theme WGSL profile, whatever policy
/// compiled the shader; returns frame-varying uniform usage and the shader's Tier 0 program.
fn check_material_interface(
    compiled: &CompiledShader,
) -> anyhow::Result<(MaterialUniformUsage, CpuShader)> {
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
    Ok((uniform_usage(&module), lower_for_cpu(&module)?))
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
    usage.reads_input0 = entry_points_read_input(module, 0);
    usage.reads_input1 = entry_points_read_input(module, 1);
    usage
}

/// Returns true iff any function reachable from `module.entry_points` statically references
/// the input at `@group(1) @binding(slot)`, ignoring uncalled prelude helpers like `load_input0`.
fn entry_points_read_input(module: &naga::Module, slot: u32) -> bool {
    let Some((input, _)) = module.global_variables.iter().find(|(_, global)| {
        global
            .binding
            .as_ref()
            .is_some_and(|b| b.group == 1 && b.binding == slot)
    }) else {
        return false;
    };
    fn collect_calls(block: &naga::Block, out: &mut Vec<naga::Handle<naga::Function>>) {
        for stmt in block {
            match stmt {
                naga::Statement::Block(inner) => collect_calls(inner, out),
                naga::Statement::If { accept, reject, .. } => {
                    collect_calls(accept, out);
                    collect_calls(reject, out);
                }
                naga::Statement::Switch { cases, .. } => {
                    for case in cases {
                        collect_calls(&case.body, out);
                    }
                }
                naga::Statement::Loop {
                    body, continuing, ..
                } => {
                    collect_calls(body, out);
                    collect_calls(continuing, out);
                }
                naga::Statement::Call { function, .. } => out.push(*function),
                _ => {}
            }
        }
    }
    let uses_input = |function: &naga::Function| {
        function.expressions.iter().any(|(_, expr)| {
            matches!(*expr, naga::Expression::GlobalVariable(global) if global == input)
        })
    };
    let mut visited = BTreeSet::new();
    let mut queue = Vec::new();
    for ep in &module.entry_points {
        if uses_input(&ep.function) {
            return true;
        }
        collect_calls(&ep.function.body, &mut queue);
    }
    while let Some(handle) = queue.pop() {
        if !visited.insert(handle) {
            continue;
        }
        let function = &module.functions[handle];
        if uses_input(function) {
            return true;
        }
        collect_calls(&function.body, &mut queue);
    }
    false
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceTexture {
    pub width: u32,
    pub height: u32,
    /// [`PingPongFormat::Rgba8`] for a picture, [`PingPongFormat::Rgba32f`] for data.
    pub format: PingPongFormat,
    /// Straight RGBA in `format`, row by row.
    pub rgba: Arc<Vec<u8>>,
    /// Distinguishes this upload from an earlier one under the same id.
    pub generation: u64,
}

impl ResourceTexture {
    pub fn image(&self) -> InputImage<'_> {
        InputImage {
            width: self.width,
            height: self.height,
            format: self.format,
            rgba: &self.rgba,
        }
    }
}

/// Whether `bytes` bytes are a whole texture of this size and format, within what one of its
/// kind may take.
fn check_texture(
    [width, height]: [u32; 2],
    format: PingPongFormat,
    bytes: usize,
) -> anyhow::Result<()> {
    ensure!(
        width > 0 && height > 0,
        "resource texture dimensions must be positive"
    );
    let pixels = u64::from(width) * u64::from(height);
    let most = match format {
        PingPongFormat::Rgba8 => MAX_RESOURCE_TEXTURE_PIXELS,
        PingPongFormat::Rgba32f => (MAX_DATA_TEXTURE_BYTES / format.bytes_per_pixel()) as u64,
        PingPongFormat::Rgba16f => bail!("a resource texture is a picture or 32-bit float data"),
    };
    ensure!(
        pixels <= most,
        "{format:?} resource texture {width}x{height} exceeds {most} pixels"
    );
    ensure!(
        bytes as u64 == pixels * format.bytes_per_pixel() as u64,
        "{format:?} resource texture buffer length {bytes} does not match {width}x{height}"
    );
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResourceTexturePool {
    General,
    ParticleSprite,
    WorldData,
}

#[derive(Clone, Debug, Default)]
pub struct ResourceTextureStore {
    textures: BTreeMap<ResourceId, ResourceTexture>,
    particle_sprite_ids: BTreeSet<ResourceId>,
    world_data_ids: BTreeSet<ResourceId>,
    next_generation: u64,
}

impl ResourceTextureStore {
    pub const fn new() -> Self {
        Self {
            textures: BTreeMap::new(),
            particle_sprite_ids: BTreeSet::new(),
            world_data_ids: BTreeSet::new(),
            next_generation: 0,
        }
    }

    /// Registers or replaces `id`, refusing empty, mis-sized or oversized
    /// textures and more than [`MAX_RESOURCE_TEXTURES`] general textures.
    pub fn insert(
        &mut self,
        id: ResourceId,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    ) -> anyhow::Result<()> {
        self.hold(
            id,
            [width, height],
            PingPongFormat::Rgba8,
            Arc::new(rgba),
            ResourceTexturePool::General,
        )
    }

    /// Registers or replaces a custom particle sprite texture in the dedicated
    /// [`MAX_PARTICLE_SPRITE_RESOURCE_TEXTURES`] pool, guaranteed non-starvable by unrelated
    /// general resource textures.
    pub fn insert_particle_sprite(
        &mut self,
        id: ResourceId,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    ) -> anyhow::Result<()> {
        self.hold(
            id,
            [width, height],
            PingPongFormat::Rgba8,
            Arc::new(rgba),
            ResourceTexturePool::ParticleSprite,
        )
    }

    /// Registers or replaces `id` as a data texture: `width` × `height` texels of four floats,
    /// at most [`MAX_DATA_TEXTURE_BYTES`] of them, which a material loads exactly as given. A
    /// value that is not finite is held as 0.
    pub fn insert_data(
        &mut self,
        id: ResourceId,
        width: u32,
        height: u32,
        texels: &[[f32; 4]],
    ) -> anyhow::Result<()> {
        self.insert_data_in_pool(id, width, height, texels, ResourceTexturePool::General)
    }

    /// Registers or replaces a world-module dynamic `RGBA32F` data texture in the dedicated
    /// [`MAX_WORLD_DATA_RESOURCE_TEXTURES`] pool, guaranteed non-starvable by general resource
    /// textures and custom particle sprites.
    pub fn insert_world_data(
        &mut self,
        id: ResourceId,
        width: u32,
        height: u32,
        texels: &[[f32; 4]],
    ) -> anyhow::Result<()> {
        self.insert_data_in_pool(id, width, height, texels, ResourceTexturePool::WorldData)
    }

    fn insert_data_in_pool(
        &mut self,
        id: ResourceId,
        width: u32,
        height: u32,
        texels: &[[f32; 4]],
        pool: ResourceTexturePool,
    ) -> anyhow::Result<()> {
        let format = PingPongFormat::Rgba32f;
        let bytes = texels.len().saturating_mul(format.bytes_per_pixel());
        check_texture([width, height], format, bytes)?;
        let held: Vec<u8> = texels
            .iter()
            .flatten()
            .map(|value| if value.is_finite() { *value } else { 0.0 })
            .flat_map(f32::to_ne_bytes)
            .collect();
        self.hold(id, [width, height], format, Arc::new(held), pool)
    }

    /// Puts back a texture a store held, as it was and whichever kind it is. One no store could
    /// have held is refused.
    pub(crate) fn restore(
        &mut self,
        id: ResourceId,
        texture: ResourceTexture,
    ) -> anyhow::Result<()> {
        let size = [texture.width, texture.height];
        self.hold(
            id,
            size,
            texture.format,
            texture.rgba,
            ResourceTexturePool::General,
        )
    }

    /// What every texture goes through to get in, so that all a store holds is as
    /// [`check_texture`] has it: the GPU tiers upload by the size and format alone.
    fn hold(
        &mut self,
        id: ResourceId,
        [width, height]: [u32; 2],
        format: PingPongFormat,
        rgba: Arc<Vec<u8>>,
        pool: ResourceTexturePool,
    ) -> anyhow::Result<()> {
        check_texture([width, height], format, rgba.len())?;
        ensure!(
            format != PingPongFormat::Rgba32f
                || rgba
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|value| f32::from_ne_bytes(*value).is_finite()),
            "a data texture holds only finite values"
        );
        match pool {
            ResourceTexturePool::ParticleSprite => {
                ensure!(
                    !self.textures.contains_key(&id) || self.particle_sprite_ids.contains(&id),
                    "particle sprite resource id collides with another resource texture pool"
                );
                ensure!(
                    self.particle_sprite_ids.contains(&id)
                        || self.particle_sprite_ids.len() < MAX_PARTICLE_SPRITE_RESOURCE_TEXTURES,
                    "at most {MAX_PARTICLE_SPRITE_RESOURCE_TEXTURES} particle sprite textures may be \
                     registered"
                );
            }
            ResourceTexturePool::WorldData => {
                ensure!(
                    format == PingPongFormat::Rgba32f,
                    "world data textures must use Rgba32f format"
                );
                ensure!(
                    !self.textures.contains_key(&id) || self.world_data_ids.contains(&id),
                    "world data texture resource id collides with another resource texture pool"
                );
                ensure!(
                    self.world_data_ids.contains(&id)
                        || self.world_data_ids.len() < MAX_WORLD_DATA_RESOURCE_TEXTURES,
                    "at most {MAX_WORLD_DATA_RESOURCE_TEXTURES} world data textures may be \
                     registered"
                );
            }
            ResourceTexturePool::General => {
                ensure!(
                    !self.particle_sprite_ids.contains(&id) && !self.world_data_ids.contains(&id),
                    "general resource texture id collides with a reserved texture pool"
                );
                let general_count = self
                    .textures
                    .len()
                    .saturating_sub(self.particle_sprite_ids.len())
                    .saturating_sub(self.world_data_ids.len());
                ensure!(
                    self.textures.contains_key(&id) || general_count < MAX_RESOURCE_TEXTURES,
                    "at most {MAX_RESOURCE_TEXTURES} resource textures may be registered"
                );
            }
        }
        self.next_generation = self.next_generation.wrapping_add(1);
        match pool {
            ResourceTexturePool::ParticleSprite => {
                self.particle_sprite_ids.insert(id);
            }
            ResourceTexturePool::WorldData => {
                self.world_data_ids.insert(id);
            }
            ResourceTexturePool::General => {}
        }
        self.textures.insert(
            id,
            ResourceTexture {
                width,
                height,
                format,
                rgba,
                generation: self.next_generation,
            },
        );
        Ok(())
    }

    pub fn remove(&mut self, id: ResourceId) -> bool {
        self.particle_sprite_ids.remove(&id);
        self.world_data_ids.remove(&id);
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

/// The smallest fraction of the display a ping-pong target covers each way.
pub const MIN_PING_PONG_SCALE: f32 = 0.05;

/// `scale` held to [`MIN_PING_PONG_SCALE`]`..=1.0`, or full size when it is no number.
pub fn clamp_ping_pong_scale(scale: f32) -> f32 {
    if scale.is_finite() {
        scale.clamp(MIN_PING_PONG_SCALE, 1.0)
    } else {
        1.0
    }
}

/// The size of a ping-pong target in `format` for `viewport` at `scale`: at least one pixel
/// each way, and scaled down further to take at most [`MAX_PING_PONG_BYTES`].
pub fn ping_pong_size(viewport: [u32; 2], scale: f32, format: PingPongFormat) -> [u32; 2] {
    let most = format.max_target_pixels();
    let scale = clamp_ping_pong_scale(scale);
    let mut w = ((viewport[0] as f32 * scale).floor() as u32).max(1);
    let mut h = ((viewport[1] as f32 * scale).floor() as u32).max(1);
    let pixels = u64::from(w) * u64::from(h);
    if pixels > most {
        let shrink = (most as f64 / pixels as f64).sqrt();
        w = ((f64::from(w) * shrink).floor() as u32).max(1);
        h = ((f64::from(h) * shrink).floor() as u32).max(1);
    }
    [w, h]
}

#[derive(Clone, Debug)]
pub struct PingPongEntry<T> {
    pub size: [u32; 2],
    pub format: PingPongFormat,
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
    /// `size` in `format`, marked used.
    pub fn get_mut(
        &mut self,
        id: PingPongId,
        size: [u32; 2],
        format: PingPongFormat,
    ) -> Option<&mut PingPongEntry<T>> {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        let entry = self
            .entries
            .get_mut(&(self.target, id))
            .filter(|e| e.size == size && e.format == format)?;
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
    pub fn insert(
        &mut self,
        id: PingPongId,
        size: [u32; 2],
        format: PingPongFormat,
        targets: [T; 2],
    ) -> Vec<[T; 2]> {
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
                format,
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
