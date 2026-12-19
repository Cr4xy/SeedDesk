//! The unified render engine's tiered renderer library.
//!
//! One engine runs on three tiers (`docs/agents/reference/RENDER_ENGINE.md`):
//! Vulkan through wgpu (Tier 2), OpenGL ES 3 driven directly through glow and
//! EGL (Tier 1), and the CPU (Tier 0). Every tier draws the same retained
//! scene of `seeddesk-scene`; shaders are written once in WGSL and translated
//! for the tier that runs them; Theme Bundle modules run in a fuel- and
//! memory-bounded WebAssembly sandbox. The render daemon, `seeddesk-renderer`,
//! draws every frame through this crate.

use serde::{Deserialize, Serialize};

/// The hardware tier a renderer runs on, most capable first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum RenderTier {
    /// Tier 2: Vulkan through wgpu, with compute shaders.
    Vulkan,
    /// Tier 1: OpenGL ES 3.0 or desktop OpenGL 3.3, driven through glow.
    Gles3,
    /// Tier 0: the CPU, for software-only and headless sessions.
    Cpu,
}

impl RenderTier {
    pub const LADDER: [Self; 3] = [Self::Vulkan, Self::Gles3, Self::Cpu];

    pub fn fallback(self) -> Option<Self> {
        match self {
            Self::Vulkan => Some(Self::Gles3),
            Self::Gles3 => Some(Self::Cpu),
            Self::Cpu => None,
        }
    }
}

/// The wgpu backends a tier renders through. Only the Vulkan tier uses wgpu:
/// the GLES tier drives GL itself and the CPU tier needs no GPU at all.
pub fn backends_for_tier(tier: RenderTier) -> wgpu::Backends {
    match tier {
        RenderTier::Vulkan => wgpu::Backends::VULKAN,
        RenderTier::Gles3 | RenderTier::Cpu => wgpu::Backends::empty(),
    }
}

/// The Vulkan adapters the Tier 2 renderer may use, in SeedDesk's shared
/// adapter order, when `tier` renders through wgpu at all.
pub fn adapters_for_tier(tier: RenderTier, allow_software: bool) -> Vec<wgpu::Adapter> {
    if !backends_for_tier(tier).contains(wgpu::Backends::VULKAN) {
        return Vec::new();
    }
    let adapters = seeddesk_gpu::candidates(&seeddesk_gpu::instance(), allow_software);
    tracing::debug!(
        count = adapters.len(),
        "Vulkan adapters for the Tier 2 renderer"
    );
    adapters
}

pub mod wgsl;

pub mod color;

/// Automatic quality ladder with hysteresis and unbreakable accessibility overrides.
pub mod quality;

pub mod atlas;

pub mod tiles;

/// Unified built-in WGSL shaders validated for SPIR-V and GLSL ES 3.00.
pub mod shaders;

pub mod tier0_cpu;

pub mod tier1_gles3;

pub mod tier2_vulkan;

mod group_layers;

mod gpu_common;

pub mod effects;

/// High-resolution GPU wave-field simulation and native-resolution shading.
pub mod wave_field;

/// GPU and CPU optical-bench prism dispersion and window-edge reflection pass.
pub mod optics;

/// Native-resolution analytical nautical contour chart shading.
pub mod contour_chart;

/// Native-resolution magnetic iron filings and glowing flux ribbons.
pub mod magnetic_field;

/// GPU-cached SIMD sparse-strips vector pass, SVG-to-3D triangulation, and
/// bounded untrusted asset decode budgets.
pub mod vector;

/// Fuel- and memory-bounded WebAssembly sandbox for Theme Bundles 2.0.
pub mod sandbox;

pub mod pass3d;

pub mod readability;

pub mod theme_readability;

/// GPU pipelines and programs built away from the drawing thread.
pub mod pipeline_builder;

pub mod engine;

/// Theme Bundles 2.0 prepared away from the drawing thread and switched
/// atomically on one vblank.
pub mod theme_bundle;

#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tier_parity_tests;

pub use atlas::{AtlasRegion, DirtyUpload, GlyphEntry, GlyphKey, TextureAtlas, VectorCacheKey};
pub use color::{ColorSpaceMode, OutputColorTransform, TransferLut, FP16_LINEAR_TOLERANCE};
pub use effects::{BuiltinEffect, EffectFamily};
pub use engine::{
    DrawingId, ExternalGpuTexture, ExternalSurfaceBuffer, FramePassTimings, GpuFramePlan,
    GpuRenderedFrame, RenderedFrame, SceneRenderer, SceneRendererConfig, SurfaceAlpha,
};
pub use pipeline_builder::{PipelinePreparation, PipelineWaker, ThreadStartHook};
pub use quality::{AccessibilityOverrides, QualityBudget, QualityLadder, QualityLevel};
pub use readability::{
    contrast_ratio, evaluate_swatch, relative_luminance_srgb, swatch_colours, ReadabilityReport,
    SwatchSpec,
};
pub use shaders::{
    compile_all_builtins, compile_builtin, BuiltinShader, CompiledBuiltinShaders, BLUR_WGSL,
    PRESENT_WGSL, QUAD_WGSL, SDF_BOX_WGSL,
};
pub use theme_bundle::{
    AtomicThemeSwitcher, PreparedThemeBundle, ThemeBundleLoader, ThemeSwitchReceipt,
};
pub use theme_readability::{
    evaluate_theme_readability, evaluate_theme_with_effects, SwatchShortfall,
    ThemeReadabilityReport,
};
pub use tiles::{CachedTile, TileCache, TileCacheStats, TileKey, TilePixels};

pub mod gles3 {
    use anyhow::Context;

    /// The EGL configuration the GLES tier asks for: an ES 3 renderable
    /// with a pbuffer surface, so it can render without a window.
    pub fn config_attributes() -> [khronos_egl::Int; 5] {
        [
            khronos_egl::RENDERABLE_TYPE,
            khronos_egl::OPENGL_ES3_BIT,
            khronos_egl::SURFACE_TYPE,
            khronos_egl::PBUFFER_BIT,
            khronos_egl::NONE,
        ]
    }

    pub fn context_attributes() -> [khronos_egl::Int; 5] {
        [
            khronos_egl::CONTEXT_MAJOR_VERSION,
            3,
            khronos_egl::CONTEXT_MINOR_VERSION,
            0,
            khronos_egl::NONE,
        ]
    }

    pub fn supports_tier(version: &glow::Version) -> bool {
        let minimum = if version.is_embedded { (3, 0) } else { (3, 3) };
        (version.major, version.minor) >= minimum
    }

    pub fn gl_shader_kind(stage: naga::ShaderStage) -> Option<u32> {
        match stage {
            naga::ShaderStage::Vertex => Some(glow::VERTEX_SHADER),
            naga::ShaderStage::Fragment => Some(glow::FRAGMENT_SHADER),
            _ => None,
        }
    }

    /// Loads the system's libEGL at run time, so a machine without it still
    /// runs the Vulkan and CPU tiers.
    pub fn load_egl() -> anyhow::Result<khronos_egl::DynamicInstance<khronos_egl::EGL1_5>> {
        // SAFETY: libEGL is the system's EGL loader; loading it runs only its
        // own initialisers, and every entry point khronos-egl resolves from it
        // is called through its declared EGL 1.5 signature.
        unsafe {
            khronos_egl::DynamicInstance::<khronos_egl::EGL1_5>::load_required_from_filename(
                "libEGL.so.1",
            )
        }
        .map_err(|error| anyhow::anyhow!("{error}"))
        .context("EGL 1.5 is not available")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_quality_ladder_steps_from_vulkan_through_gles_to_the_cpu() {
        assert_eq!(RenderTier::Vulkan.fallback(), Some(RenderTier::Gles3));
        assert_eq!(RenderTier::Gles3.fallback(), Some(RenderTier::Cpu));
        assert_eq!(RenderTier::Cpu.fallback(), None);
        assert_eq!(
            backends_for_tier(RenderTier::Vulkan),
            wgpu::Backends::VULKAN
        );
        assert!(backends_for_tier(RenderTier::Gles3).is_empty());
        assert!(backends_for_tier(RenderTier::Cpu).is_empty());
        assert!(adapters_for_tier(RenderTier::Cpu, true).is_empty());
    }

    const SHADER: &str = "
        // A full-screen triangle.
        @vertex
        fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
            let x = f32(i32(index) - 1);
            let y = f32(i32(index & 1u) * 2 - 1);
            return vec4<f32>(x, y, 0.0, 1.0);
        }

        @fragment
        fn fs_main() -> @location(0) vec4<f32> {
            return vec4<f32>(1.0, 0.5, 0.0, 1.0);
        }
    ";

    #[test]
    fn wgsl_compiles_to_spirv_and_glsl_es_300_under_a_layout_independent_key() {
        let compiled = wgsl::validate_and_compile(SHADER).unwrap();
        assert_eq!(
            compiled.spirv[0], 0x0723_0203,
            "SPIR-V starts with its magic number"
        );
        let kinds: Vec<_> = compiled
            .glsl_es
            .iter()
            .map(|entry| (entry.name.as_str(), entry.gl_shader_kind))
            .collect();
        assert_eq!(
            kinds,
            [
                ("vs_main", glow::VERTEX_SHADER),
                ("fs_main", glow::FRAGMENT_SHADER)
            ]
        );
        for entry in &compiled.glsl_es {
            assert!(
                entry.source.starts_with("#version 300 es"),
                "{}",
                entry.source
            );
        }
        assert_eq!(compiled.cache_key.len(), 64);
        let reformatted = SHADER
            .replace("// A full-screen triangle.", "")
            .replace("        ", "  ");
        assert_eq!(
            wgsl::validate_and_compile(&reformatted).unwrap().cache_key,
            compiled.cache_key
        );
        let changed = SHADER.replace("0.5", "0.25");
        assert_ne!(
            wgsl::validate_and_compile(&changed).unwrap().cache_key,
            compiled.cache_key
        );
    }

    #[test]
    fn invalid_wgsl_is_refused_before_translation() {
        let error = wgsl::validate_and_compile("fn broken( {").unwrap_err();
        assert!(format!("{error:#}").contains("not valid WGSL"), "{error:#}");
        // Parses, but returns the wrong type: only validation catches it.
        let error = wgsl::validate_and_compile("fn wrong() -> f32 { return 1u; }").unwrap_err();
        assert!(format!("{error:#}").contains("validation"), "{error:#}");
    }

    #[test]
    fn the_gles_tier_asks_egl_for_an_es3_context_and_needs_es_3_0_or_gl_3_3() {
        assert_eq!(gles3::config_attributes()[1], khronos_egl::OPENGL_ES3_BIT);
        assert_eq!(
            gles3::context_attributes(),
            [
                khronos_egl::CONTEXT_MAJOR_VERSION,
                3,
                khronos_egl::CONTEXT_MINOR_VERSION,
                0,
                khronos_egl::NONE
            ]
        );
        let version = |major, minor, is_embedded| glow::Version {
            major,
            minor,
            is_embedded,
            revision: None,
            vendor_info: String::new(),
        };
        assert!(gles3::supports_tier(&version(3, 0, true)));
        assert!(!gles3::supports_tier(&version(2, 0, true)));
        assert!(gles3::supports_tier(&version(3, 3, false)));
        assert!(!gles3::supports_tier(&version(3, 2, false)));
        assert_eq!(gles3::gl_shader_kind(naga::ShaderStage::Compute), None);
    }

    #[test]
    fn a_filled_svg_path_covers_exactly_its_inside() {
        let pixels = vector::render_svg_to_rgba(
            "M2 2 H6 V6 H2 Z",
            seeddesk_scene::ColorRgba([1.0, 0.0, 0.0, 1.0]),
            8,
            8,
        )
        .unwrap();
        assert_eq!(pixels.len(), 8 * 8 * 4);
        let at = |x: usize, y: usize| &pixels[(y * 8 + x) * 4..(y * 8 + x) * 4 + 4];
        assert_eq!(at(3, 3), [255, 0, 0, 255]);
        assert_eq!(at(5, 5), [255, 0, 0, 255]);
        assert_eq!(at(1, 1), [0, 0, 0, 0]);
        assert_eq!(at(6, 6), [0, 0, 0, 0]);
        let covered = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| pixel[3] == 255)
            .count();
        assert_eq!(covered, 16);
        assert!(vector::render_svg_to_rgba("M 1", seeddesk_scene::ColorRgba::BLACK, 4, 4).is_err());
    }

    #[test]
    fn a_module_that_never_returns_is_stopped_when_its_fuel_runs_out() {
        let spinning = test_support::wasm::run_module(test_support::wasm::INFINITE_LOOP.to_vec());
        assert_eq!(
            sandbox::run_fuel_bounded_noop(&spinning, 10_000).unwrap(),
            sandbox::Outcome::OutOfFuel
        );
    }

    #[test]
    fn a_module_that_returns_keeps_the_fuel_it_did_not_use() {
        let returning = test_support::wasm::run_module(Vec::new());
        match sandbox::run_fuel_bounded_noop(&returning, 10_000).unwrap() {
            sandbox::Outcome::Finished { fuel_left } => {
                assert!(fuel_left < 10_000 && fuel_left > 9_000, "{fuel_left}")
            }
            other => panic!("the module ended with {other:?}"),
        }
        assert!(sandbox::run_fuel_bounded_noop(b"not wasm", 10).is_err());
    }

    fn oracle_box_distance(
        rect: seeddesk_scene::RectF,
        corners: [seeddesk_scene::CornerSpec; 4],
        p: [f64; 2],
    ) -> f64 {
        let hw = f64::from(rect.width) / 2.0;
        let hh = f64::from(rect.height) / 2.0;
        let cx = p[0] - f64::from(rect.x) - hw;
        let cy = p[1] - f64::from(rect.y) - hh;
        let idx = match (cx >= 0.0, cy >= 0.0) {
            (false, false) => 0,
            (true, false) => 1,
            (true, true) => 2,
            (false, true) => 3,
        };
        let qx = cx.abs() - hw;
        let qy = cy.abs() - hh;
        let sq = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0);
        let reach = hw.min(hh);
        match corners[idx] {
            seeddesk_scene::CornerSpec::Square => sq,
            seeddesk_scene::CornerSpec::Radius(r) => {
                let r = f64::from(r).clamp(0.0, reach);
                let ix = qx + r;
                let iy = qy + r;
                ix.max(0.0).hypot(iy.max(0.0)) + ix.max(iy).min(0.0) - r
            }
            seeddesk_scene::CornerSpec::Cut(c) => {
                let c = f64::from(c).clamp(0.0, reach);
                sq.max((qx + qy + c) / std::f64::consts::SQRT_2)
            }
            seeddesk_scene::CornerSpec::Scoop(s) => {
                let s = f64::from(s).clamp(0.0, reach);
                if s <= 0.0 {
                    sq
                } else if qx <= 0.0 && qy <= 0.0 {
                    sq.max(s - qx.hypot(qy))
                } else if qx <= -s || qy <= -s {
                    sq
                } else {
                    (qx + s).hypot(qy).min(qx.hypot(qy + s))
                }
            }
        }
    }

    struct OracleSdfSample {
        body: f64,
        inner: f64,
        fill_c: [f64; 4],
        shadow: Option<([f64; 4], f64)>,
    }

    fn oracle_sdf_sample(
        pt: [f64; 2],
        bounds: seeddesk_scene::RectF,
        corners: [seeddesk_scene::CornerSpec; 4],
        fill: seeddesk_scene::BoxFill,
        border_width: f32,
        shadow: Option<seeddesk_scene::BoxShadow>,
    ) -> OracleSdfSample {
        let dist = oracle_box_distance(bounds, corners, pt);
        let body = (0.5 - dist).clamp(0.0, 1.0);
        let inner = (0.5 - (dist + f64::from(border_width))).clamp(0.0, 1.0);
        let shadow = shadow.map(|s| {
            let sd = (oracle_box_distance(
                bounds,
                corners,
                [
                    pt[0] - f64::from(s.offset[0]),
                    pt[1] - f64::from(s.offset[1]),
                ],
            ) - f64::from(s.spread))
            .max(0.0);
            let sigma = f64::from(s.blur_radius).max(1.0) / 3.0;
            (
                s.color.0.map(f64::from),
                (-0.5 * (sd / sigma).powi(2)).exp(),
            )
        });
        let fill_c = match fill {
            seeddesk_scene::BoxFill::Solid(c) => c.0.map(f64::from),
            seeddesk_scene::BoxFill::LinearGradient {
                start,
                end,
                from,
                to,
            } => {
                let uv = [
                    (pt[0] - f64::from(bounds.x)) / f64::from(bounds.width),
                    (pt[1] - f64::from(bounds.y)) / f64::from(bounds.height),
                ];
                let dx = f64::from(end[0] - start[0]);
                let dy = f64::from(end[1] - start[1]);
                let t = (((uv[0] - f64::from(start[0])) * dx + (uv[1] - f64::from(start[1])) * dy)
                    / (dx * dx + dy * dy))
                    .clamp(0.0, 1.0);
                std::array::from_fn(|i| f64::from(from.0[i]) * (1.0 - t) + f64::from(to.0[i]) * t)
            }
            seeddesk_scene::BoxFill::RadialGradient {
                center,
                radius,
                from,
                to,
            } => {
                let uv = [
                    (pt[0] - f64::from(bounds.x)) / f64::from(bounds.width),
                    (pt[1] - f64::from(bounds.y)) / f64::from(bounds.height),
                ];
                let t = ((uv[0] - f64::from(center[0])).hypot(uv[1] - f64::from(center[1]))
                    / f64::from(radius))
                .clamp(0.0, 1.0);
                std::array::from_fn(|i| f64::from(from.0[i]) * (1.0 - t) + f64::from(to.0[i]) * t)
            }
        };
        OracleSdfSample {
            body,
            inner,
            fill_c,
            shadow,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn oracle_draw_sdf_box_encoded(
        canvas: &mut [u8],
        w: u32,
        h: u32,
        bounds: seeddesk_scene::RectF,
        corners: [seeddesk_scene::CornerSpec; 4],
        fill: seeddesk_scene::BoxFill,
        border_width: f32,
        border_color: seeddesk_scene::ColorRgba,
        shadow: Option<seeddesk_scene::BoxShadow>,
    ) {
        for y in 0..h {
            for x in 0..w {
                let pt = [f64::from(x) + 0.5, f64::from(y) + 0.5];
                let s = oracle_sdf_sample(pt, bounds, corners, fill, border_width, shadow);
                let mut shadow_c = [0.0; 4];
                if let Some((mut col, atten)) = s.shadow {
                    col[3] *= atten;
                    shadow_c = col;
                }
                let mut ink = s.fill_c;
                ink[3] *= s.inner;
                let mut border = border_color.0.map(f64::from);
                border[3] *= (s.body - s.inner).max(0.0);
                let ink_p = color::premultiply(ink);
                let border_p = color::premultiply(border);
                let body_s = color::unpremultiply(std::array::from_fn(|i| ink_p[i] + border_p[i]));
                let combined = color::source_over_encoded(body_s, shadow_c);
                let idx = (y as usize * w as usize + x as usize) * 4;
                let dst = color::rgba8_to_f64([
                    canvas[idx],
                    canvas[idx + 1],
                    canvas[idx + 2],
                    canvas[idx + 3],
                ]);
                let out = color::source_over_encoded(combined, dst);
                canvas[idx..idx + 4].copy_from_slice(&color::f64_to_rgba8(out));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn oracle_draw_sdf_box_linear(
        linear: &mut [[f64; 4]],
        w: u32,
        h: u32,
        bounds: seeddesk_scene::RectF,
        corners: [seeddesk_scene::CornerSpec; 4],
        fill: seeddesk_scene::BoxFill,
        border_width: f32,
        border_color: seeddesk_scene::ColorRgba,
        shadow: Option<seeddesk_scene::BoxShadow>,
    ) {
        for y in 0..h {
            for x in 0..w {
                let pt = [f64::from(x) + 0.5, f64::from(y) + 0.5];
                let s = oracle_sdf_sample(pt, bounds, corners, fill, border_width, shadow);
                let shadow_l = match s.shadow {
                    Some((col, atten)) => {
                        color::encoded_straight_to_linear_premul(col).map(|v| v * atten)
                    }
                    None => [0.0; 4],
                };
                let ink = color::encoded_straight_to_linear_premul(s.fill_c).map(|v| v * s.inner);
                let border =
                    color::encoded_straight_to_linear_premul(border_color.0.map(f64::from))
                        .map(|v| v * (s.body - s.inner).max(0.0));
                let body_l = std::array::from_fn(|i| ink[i] + border[i]);
                let at = y as usize * w as usize + x as usize;
                linear[at] = color::source_over_linear(
                    color::source_over_linear(body_l, shadow_l),
                    linear[at],
                );
            }
        }
    }

    #[test]
    fn tier0_cpu_achieves_zero_lsb_exact_parity_against_original_reference_oracles() {
        use seeddesk_scene::*;

        let w = 64u32;
        let h = 64u32;
        // Exact 8-bit sRGB background (matching LinearCanvas::from_srgb).
        let bg = ColorRgba([26.0 / 255.0, 31.0 / 255.0, 38.0 / 255.0, 1.0]);

        let boxes = [
            (
                RectF::new(4.0, 4.0, 24.0, 24.0),
                [
                    CornerSpec::Radius(6.0),
                    CornerSpec::Cut(5.0),
                    CornerSpec::Scoop(5.0),
                    CornerSpec::Radius(4.0),
                ],
                BoxFill::LinearGradient {
                    start: [0.0, 0.0],
                    end: [1.0, 1.0],
                    from: ColorRgba([0.9, 0.2, 0.1, 1.0]),
                    to: ColorRgba([0.1, 0.4, 0.9, 1.0]),
                },
                2.0f32,
                ColorRgba([1.0, 1.0, 1.0, 1.0]),
                Some(BoxShadow {
                    offset: [2.0, 3.0],
                    blur_radius: 6.0,
                    spread: 0.0,
                    color: ColorRgba([0.0, 0.0, 0.0, 0.6]),
                }),
            ),
            (
                RectF::new(34.0, 8.0, 24.0, 24.0),
                [CornerSpec::Radius(8.0); 4],
                BoxFill::RadialGradient {
                    center: [0.5, 0.5],
                    radius: 0.6,
                    from: ColorRgba([1.0, 0.9, 0.2, 1.0]),
                    to: ColorRgba([0.2, 0.1, 0.5, 0.8]),
                },
                1.5f32,
                ColorRgba([0.8, 0.9, 1.0, 0.9]),
                None,
            ),
            (
                RectF::new(8.0, 36.0, 48.0, 20.0),
                [CornerSpec::Square; 4],
                BoxFill::Solid(ColorRgba([0.2, 0.7, 0.3, 0.75])),
                0.0f32,
                ColorRgba::TRANSPARENT,
                None,
            ),
        ];

        let mut tree = SceneTree::new(SceneId(100));
        let mut children = Vec::new();
        for (i, &(bounds, corners, fill, border_width, border_color, shadow)) in
            boxes.iter().enumerate()
        {
            let id = NodeId(i as u64 + 2);
            tree.upsert_node(SceneNode::new(
                id,
                NodeKind::SdfBox {
                    bounds,
                    corners,
                    fill,
                    border_width,
                    border_color,
                    shadow,
                },
            ))
            .unwrap();
            children.push(id);
        }
        tree.upsert_node(SceneNode::new(
            NodeId(1),
            NodeKind::Group {
                transform: Transform3D::IDENTITY,
                clip: None,
                opacity: 1.0,
                tile_cache: TileCacheHint::Dynamic,
                children,
            },
        ))
        .unwrap();
        tree.set_root(Some(NodeId(1))).unwrap();

        let mut expected_encoded = bg.to_rgba8().repeat((w * h) as usize);
        for &(bounds, corners, fill, border_width, border_color, shadow) in &boxes {
            oracle_draw_sdf_box_encoded(
                &mut expected_encoded,
                w,
                h,
                bounds,
                corners,
                fill,
                border_width,
                border_color,
                shadow,
            );
        }
        let mut cpu_encoded = SceneRenderer::with_tier(
            RenderTier::Cpu,
            SceneRendererConfig {
                background: bg,
                color_mode: ColorSpaceMode::EncodedSrgb,
                ..SceneRendererConfig::default()
            },
        )
        .unwrap();
        let frame_encoded = cpu_encoded
            .render_scene(&tree, &FrameEvalContext::default(), [w, h])
            .unwrap();
        assert_eq!(
            test_support::max_lsb_diff(&frame_encoded.pixels, &expected_encoded),
            0,
            "EncodedSrgb Tier 0 must match reference.rs oracle with 0-LSB error"
        );

        let mut expected_linear_buf =
            vec![color::encoded_straight_to_linear_premul(bg.0.map(f64::from)); (w * h) as usize];
        for &(bounds, corners, fill, border_width, border_color, shadow) in &boxes {
            oracle_draw_sdf_box_linear(
                &mut expected_linear_buf,
                w,
                h,
                bounds,
                corners,
                fill,
                border_width,
                border_color,
                shadow,
            );
        }
        let mut expected_linear_srgb = Vec::with_capacity((w * h * 4) as usize);
        for &lin in &expected_linear_buf {
            let enc = color::linear_premul_to_encoded_straight(lin);
            expected_linear_srgb.extend_from_slice(&color::f64_to_rgba8(enc));
        }
        let mut cpu_linear = SceneRenderer::with_tier(
            RenderTier::Cpu,
            SceneRendererConfig {
                background: bg,
                color_mode: ColorSpaceMode::LinearFp16,
                ..SceneRendererConfig::default()
            },
        )
        .unwrap();
        let frame_linear = cpu_linear
            .render_scene(&tree, &FrameEvalContext::default(), [w, h])
            .unwrap();
        assert_eq!(
            test_support::max_lsb_diff(&frame_linear.pixels, &expected_linear_srgb),
            0,
            "LinearFp16 Tier 0 must match reference_linear.rs oracle with 0-LSB error"
        );
    }

    /// Verifies `SolidRuns` (how the desktop submits anti-aliased text and pictures) paints
    /// identically to square, solid, borderless `SdfBox` nodes, including at fractional device
    /// positions.
    #[test]
    fn solid_runs_paint_exactly_what_the_same_square_boxes_paint() {
        use seeddesk_scene::*;

        let runs = vec![
            SolidRun {
                rect: RectF::new(1.0, 1.0, 6.0, 2.0),
                rgba: [200, 40, 0, 255],
            },
            SolidRun {
                rect: RectF::new(2.5, 2.5, 0.5, 0.5),
                rgba: [0, 60, 0, 128],
            },
            SolidRun {
                rect: RectF::new(4.0, 0.0, 3.0, 7.0),
                rgba: [10, 20, 30, 40],
            },
        ];
        let render = |tree: &SceneTree| {
            let mut renderer = SceneRenderer::with_tier(
                RenderTier::Cpu,
                SceneRendererConfig {
                    background: ColorRgba::BLACK,
                    ..SceneRendererConfig::default()
                },
            )
            .unwrap();
            renderer
                .render_scene(tree, &FrameEvalContext::default(), [10, 8])
                .unwrap()
                .pixels
        };
        let group = |children: Vec<NodeId>| {
            SceneNode::new(
                NodeId(1),
                NodeKind::Group {
                    transform: Transform3D::scale(2.0, 2.0, 1.0),
                    clip: None,
                    opacity: 1.0,
                    tile_cache: TileCacheHint::Dynamic,
                    children,
                },
            )
        };

        let mut batched = SceneTree::new(SceneId(1));
        batched
            .upsert_node(SceneNode::new(
                NodeId(2),
                NodeKind::SolidRuns {
                    bounds: RectF::new(1.0, 0.0, 6.0, 7.0),
                    runs: runs.clone(),
                },
            ))
            .unwrap();
        batched.upsert_node(group(vec![NodeId(2)])).unwrap();
        batched.set_root(Some(NodeId(1))).unwrap();

        let mut boxes = SceneTree::new(SceneId(1));
        let mut children = Vec::new();
        for (index, run) in runs.iter().enumerate() {
            let id = NodeId(10 + index as u64);
            boxes
                .upsert_node(SceneNode::new(
                    id,
                    NodeKind::SdfBox {
                        bounds: run.rect,
                        corners: [CornerSpec::Square; 4],
                        fill: BoxFill::Solid(run.straight_color()),
                        border_width: 0.0,
                        border_color: ColorRgba::TRANSPARENT,
                        shadow: None,
                    },
                ))
                .unwrap();
            children.push(id);
        }
        boxes.upsert_node(group(children)).unwrap();
        boxes.set_root(Some(NodeId(1))).unwrap();

        let painted = render(&batched);
        assert_eq!(painted, render(&boxes));
        assert!(
            painted
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| *pixel != [0, 0, 0, 255]),
            "the runs painted nothing"
        );
    }

    /// A glyph a run names that no bitmap stands for is counted, so a scene
    /// whose words would silently go undrawn fails the test that draws it.
    #[test]
    fn a_glyph_the_atlas_does_not_hold_is_counted_as_missing() {
        use seeddesk_scene::*;

        let mut renderer =
            SceneRenderer::with_tier(RenderTier::Cpu, SceneRendererConfig::default()).unwrap();
        renderer
            .atlas_mut()
            .insert_glyph(
                GlyphKey {
                    font_id: 7,
                    glyph_id: 65,
                    size_tenths: 140,
                    subpixel_bin: 0,
                    scale_percent: 100,
                },
                2,
                2,
                &[255; 16],
            )
            .unwrap();
        let mut tree = SceneTree::new(SceneId(1));
        tree.upsert_node(SceneNode::new(
            NodeId(1),
            NodeKind::GlyphRun {
                bounds: RectF::new(0.0, 0.0, 8.0, 4.0),
                origin: [0.0, 0.0],
                color: ColorRgba::WHITE,
                font_id: 7,
                font_size_px: 14.0,
                glyphs: vec![
                    PositionedGlyph {
                        glyph_id: 65,
                        x: 0.0,
                        y: 0.0,
                        advance: 2.0,
                    },
                    PositionedGlyph {
                        glyph_id: 66,
                        x: 2.0,
                        y: 0.0,
                        advance: 2.0,
                    },
                ],
                shown_line: None,
            },
        ))
        .unwrap();
        tree.set_root(Some(NodeId(1))).unwrap();
        renderer
            .render_scene(&tree, &FrameEvalContext::default(), [8, 4])
            .unwrap();
        assert_eq!(renderer.atlas().missing_glyphs(), 1);
    }

    #[test]
    fn exact_integer_source_span_preserves_crisp_1to1_glyphs_and_clean_downscale() {
        use seeddesk_scene::*;

        let mut renderer = SceneRenderer::with_tier(
            RenderTier::Cpu,
            SceneRendererConfig {
                background: ColorRgba::BLACK,
                ..SceneRendererConfig::default()
            },
        )
        .unwrap();

        let mut glyph_rgba = vec![0u8; 8 * 8 * 4];
        for y in 0..8usize {
            for x in 0..8usize {
                let on = x % 2 == 0;
                let idx = (y * 8 + x) * 4;
                glyph_rgba[idx..idx + 4].copy_from_slice(if on {
                    &[255, 255, 255, 255]
                } else {
                    &[0, 0, 0, 0]
                });
            }
        }
        renderer
            .atlas_mut()
            .insert_glyph(
                GlyphKey {
                    font_id: 7,
                    glyph_id: 65,
                    size_tenths: 140,
                    subpixel_bin: 0,
                    scale_percent: 100,
                },
                8,
                8,
                &glyph_rgba,
            )
            .unwrap();

        let mut img_rgba = vec![0u8; 4 * 4 * 4];
        for y in 0..4usize {
            for x in 0..4usize {
                let v = if (x + y) % 2 == 0 { 255 } else { 0 };
                let idx = (y * 4 + x) * 4;
                img_rgba[idx..idx + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        renderer
            .atlas_mut()
            .insert_image(ResourceId(42), 4, 4, &img_rgba)
            .unwrap();

        let mut tree = SceneTree::new(SceneId(101));
        tree.upsert_node(SceneNode::new(
            NodeId(2),
            NodeKind::GlyphRun {
                bounds: RectF::new(2.0, 2.0, 8.0, 8.0),
                origin: [2.0, 2.0],
                color: ColorRgba([0.0, 1.0, 0.0, 1.0]),
                font_id: 7,
                font_size_px: 14.0,
                glyphs: vec![PositionedGlyph {
                    glyph_id: 65,
                    x: 0.0,
                    y: 0.0,
                    advance: 8.0,
                }],
                shown_line: None,
            },
        ))
        .unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(3),
            NodeKind::Image {
                bounds: RectF::new(14.0, 2.0, 2.0, 2.0),
                source_rect: RectF::new(0.0, 0.0, 4.0, 4.0),
                resource_id: ResourceId(42),
                tint: ColorRgba::WHITE,
                sampling: ImageSampling::ExactBox,
            },
        ))
        .unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(1),
            NodeKind::Group {
                transform: Transform3D::IDENTITY,
                clip: None,
                opacity: 1.0,
                tile_cache: TileCacheHint::Dynamic,
                children: vec![NodeId(2), NodeId(3)],
            },
        ))
        .unwrap();
        tree.set_root(Some(NodeId(1))).unwrap();

        let frame = renderer
            .render_scene(&tree, &FrameEvalContext::default(), [20, 12])
            .unwrap();
        let px = |x: usize, y: usize| &frame.pixels[(y * 20 + x) * 4..(y * 20 + x) * 4 + 4];
        // Zero smear on 1:1 glyph: columns 2,4,6,8 are exact [0,255,0,255], odd columns exact [0,0,0,255].
        for y in 2..10 {
            for dx in 0..8 {
                let expected = if dx % 2 == 0 {
                    [0, 255, 0, 255]
                } else {
                    [0, 0, 0, 255]
                };
                assert_eq!(px(2 + dx, y), expected, "glyph smear at ({}, {y})", 2 + dx);
            }
        }
        // Downscaled 4x4 checkerboard -> 2x2 exact box mean (0+255+255+0)/4 = 127.5 -> 128.
        for y in 2..4 {
            for x in 14..16 {
                assert_eq!(px(x, y), [128, 128, 128, 255]);
            }
        }
    }

    #[test]
    fn backdrop_blur_17_tap_matches_reference_oracle_to_zero_lsb() {
        use seeddesk_scene::*;

        let w = 32u32;
        let h = 32u32;
        let tree = test_support::scene_of(
            102,
            1,
            vec![
                test_support::solid_box(2, RectF::new(0.0, 0.0, 16.0, 32.0), [1.0, 0.0, 0.0, 1.0]),
                test_support::solid_box(3, RectF::new(16.0, 0.0, 16.0, 32.0), [0.0, 0.0, 1.0, 1.0]),
                SceneNode::new(
                    NodeId(4),
                    NodeKind::BackdropBlur {
                        bounds: RectF::new(6.0, 6.0, 20.0, 20.0),
                        corners: [CornerSpec::Radius(4.0); 4],
                        blur_radius: 8.0,
                        tint: ColorRgba([1.0, 1.0, 1.0, 0.25]),
                    },
                ),
            ],
        );

        let mut renderer = test_support::cpu_default();
        let frame = renderer
            .render_scene(&tree, &FrameEvalContext::default(), [w, h])
            .unwrap();
        assert_eq!(test_support::frame_px(&frame, 1, 1), [255, 0, 0, 255]);
        assert_eq!(test_support::frame_px(&frame, 30, 1), [0, 0, 255, 255]);
        // At seam center inside blur (16, 16): red and blue blended together + white tint.
        let mid = test_support::frame_px(&frame, 16, 16);
        assert!(
            mid[0] > 80 && mid[2] > 80 && mid[1] > 40,
            "blurred center={mid:?}"
        );

        renderer.set_accessibility(AccessibilityOverrides {
            high_contrast: false,
            reduce_motion: false,
            screen_effects_off: true,
            protected_wallpaper: false,
        });
        let stripped = renderer
            .render_scene(&tree, &FrameEvalContext::default(), [w, h])
            .unwrap();
        assert_eq!(test_support::frame_px(&stripped, 16, 16), [0, 0, 255, 255]);
    }

    #[test]
    fn vector_path_tile_cache_idle_frame_and_reduce_motion_work_end_to_end() {
        use seeddesk_scene::*;

        let mut renderer =
            SceneRenderer::with_tier(RenderTier::Cpu, SceneRendererConfig::default()).unwrap();

        let mut tree = SceneTree::new(SceneId(200));
        let path_cmds = parse_svg_path("M4 4 H20 V20 H4 Z").unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(10),
            NodeKind::VectorPath {
                bounds: RectF::new(0.0, 0.0, 24.0, 24.0),
                commands: path_cmds,
                fill: Some(VectorFill::Solid(ColorRgba([0.0, 1.0, 0.0, 1.0]))),
                stroke: None,
                fill_rule: FillRule::NonZero,
            },
        ))
        .unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(11),
            NodeKind::SdfBox {
                bounds: RectF::new(2.0, 2.0, 8.0, 8.0),
                corners: [CornerSpec::Square; 4],
                fill: BoxFill::Solid(ColorRgba([1.0, 0.0, 0.0, 1.0])),
                border_width: 0.0,
                border_color: ColorRgba::TRANSPARENT,
                shadow: None,
            },
        ))
        .unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(2),
            NodeKind::Group {
                transform: Transform3D::IDENTITY,
                clip: None,
                opacity: 1.0,
                tile_cache: TileCacheHint::Cache,
                children: vec![NodeId(10), NodeId(11)],
            },
        ))
        .unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(3),
            NodeKind::SdfBox {
                bounds: RectF::new(32.0, 4.0, 10.0, 10.0),
                corners: [CornerSpec::Square; 4],
                fill: BoxFill::Solid(ColorRgba([0.0, 0.0, 1.0, 1.0])),
                border_width: 0.0,
                border_color: ColorRgba::TRANSPARENT,
                shadow: None,
            },
        ))
        .unwrap();
        tree.upsert_node(SceneNode::new(
            NodeId(1),
            NodeKind::Group {
                transform: Transform3D::IDENTITY,
                clip: None,
                opacity: 1.0,
                tile_cache: TileCacheHint::Dynamic,
                children: vec![NodeId(2), NodeId(3)],
            },
        ))
        .unwrap();
        tree.set_root(Some(NodeId(1))).unwrap();

        let ctx = FrameEvalContext::default();
        let f1 = renderer.render_scene(&tree, &ctx, [48, 32]).unwrap();
        assert!(!f1.reused_idle_frame);
        fn at(frame: &RenderedFrame, x: usize, y: usize) -> &[u8] {
            &frame.pixels[(y * 48 + x) * 4..(y * 48 + x) * 4 + 4]
        }
        assert_eq!(at(&f1, 14, 14), [0, 255, 0, 255]);
        assert_eq!(at(&f1, 5, 5), [255, 0, 0, 255]);
        assert_eq!(renderer.tile_cache().stats().misses, 1);
        assert_eq!(renderer.tile_cache().stats().hits, 0);

        let f2 = renderer.render_scene(&tree, &ctx, [48, 32]).unwrap();
        assert!(f2.reused_idle_frame);
        assert!(f2.damage.is_empty());
        assert_eq!(f2.pixels, f1.pixels);

        tree.upsert_node(SceneNode::new(
            NodeId(3),
            NodeKind::SdfBox {
                bounds: RectF::new(32.0, 10.0, 10.0, 10.0),
                corners: [CornerSpec::Square; 4],
                fill: BoxFill::Solid(ColorRgba([1.0, 1.0, 0.0, 1.0])),
                border_width: 0.0,
                border_color: ColorRgba::TRANSPARENT,
                shadow: None,
            },
        ))
        .unwrap();
        let f3 = renderer.render_scene(&tree, &ctx, [48, 32]).unwrap();
        assert!(!f3.reused_idle_frame);
        assert_eq!(renderer.tile_cache().stats().hits, 1);
        assert_eq!(at(&f3, 35, 14), [255, 255, 0, 255]);
        assert_eq!(at(&f3, 14, 14), [0, 255, 0, 255]);

        tree.upsert_node(SceneNode::new(
            NodeId(11),
            NodeKind::SdfBox {
                bounds: RectF::new(2.0, 2.0, 8.0, 8.0),
                corners: [CornerSpec::Square; 4],
                fill: BoxFill::Solid(ColorRgba([0.0, 1.0, 1.0, 1.0])),
                border_width: 0.0,
                border_color: ColorRgba::TRANSPARENT,
                shadow: None,
            },
        ))
        .unwrap();
        let f4 = renderer.render_scene(&tree, &ctx, [48, 32]).unwrap();
        assert!(!f4.reused_idle_frame);
        assert!(renderer.tile_cache().stats().invalidations >= 1);
        assert_eq!(at(&f4, 5, 5), [0, 255, 255, 255]);

        let mut anim_box = SceneNode::new(
            NodeId(3),
            NodeKind::SdfBox {
                bounds: RectF::new(32.0, 10.0, 10.0, 10.0),
                corners: [CornerSpec::Square; 4],
                fill: BoxFill::Solid(ColorRgba([1.0, 0.0, 0.0, 1.0])),
                border_width: 0.0,
                border_color: ColorRgba::TRANSPARENT,
                shadow: None,
            },
        );
        bind_animation(
            &mut anim_box,
            AnimationBinding {
                property: AnimatableProperty::FillColor,
                track: AnimationTrack::Keyframes {
                    start_time_ns: 0,
                    duration_ns: 1_000_000_000,
                    loop_mode: LoopMode::Once,
                    keyframes: vec![
                        Keyframe {
                            offset: 0.0,
                            value: AnimationValue::Color(ColorRgba([1.0, 0.0, 0.0, 1.0])),
                            curve: AnimationCurve::Linear,
                        },
                        Keyframe {
                            offset: 1.0,
                            value: AnimationValue::Color(ColorRgba([0.0, 0.0, 1.0, 1.0])),
                            curve: AnimationCurve::Linear,
                        },
                    ],
                    reduce_motion_snap: true,
                },
            },
        );
        tree.upsert_node(anim_box).unwrap();
        renderer.set_accessibility(AccessibilityOverrides {
            high_contrast: false,
            reduce_motion: true,
            screen_effects_off: false,
            protected_wallpaper: false,
        });
        let f_snap = renderer
            .render_scene(
                &tree,
                &FrameEvalContext {
                    present_time_ns: 250_000_000,
                    reduce_motion: false,
                    ..FrameEvalContext::default()
                },
                [48, 32],
            )
            .unwrap();
        assert!(!f_snap.has_active_animations);
        assert_eq!(at(&f_snap, 35, 14), [0, 0, 255, 255]);
    }

    #[test]
    fn nested_group_opacity_isolates_overlapping_children() {
        use seeddesk_scene::*;

        let mut tree = SceneTree::new(SceneId(201));
        tree.upsert_node(test_support::solid_box(
            2,
            RectF::new(0.0, 0.0, 16.0, 16.0),
            [1.0, 0.0, 0.0, 1.0],
        ))
        .unwrap();
        tree.upsert_node(test_support::solid_box(
            3,
            RectF::new(0.0, 0.0, 16.0, 16.0),
            [0.0, 0.0, 1.0, 1.0],
        ))
        .unwrap();
        tree.upsert_node(test_support::group_node(1, 0.5, vec![NodeId(2), NodeId(3)]))
            .unwrap();
        tree.set_root(Some(NodeId(1))).unwrap();

        let mut renderer = test_support::cpu_default();
        let frame = renderer
            .render_scene(&tree, &FrameEvalContext::default(), [16, 16])
            .unwrap();
        // Opaque blue completely covers red inside the group, then composites ONCE at 0.5 over black:
        // expected [0, 0, 128, 255] with ZERO red bleed!
        assert_eq!(&frame.pixels[0..4], &[0, 0, 128, 255]);
    }

    #[test]
    fn conditional_gpu_tiers_match_tier0_within_one_lsb_and_verify_fp16() {
        use seeddesk_scene::*;

        let w = 48u32;
        let h = 48u32;
        let bg = ColorRgba([0.08, 0.1, 0.14, 1.0]);

        let build_scene = || {
            let mut tree = SceneTree::new(SceneId(300));
            tree.upsert_node(SceneNode::new(
                NodeId(2),
                NodeKind::SdfBox {
                    bounds: RectF::new(4.0, 4.0, 20.0, 20.0),
                    corners: [
                        CornerSpec::Radius(5.0),
                        CornerSpec::Cut(4.0),
                        CornerSpec::Square,
                        CornerSpec::Radius(3.0),
                    ],
                    fill: BoxFill::LinearGradient {
                        start: [0.0, 0.0],
                        end: [1.0, 1.0],
                        from: ColorRgba([0.85, 0.25, 0.15, 1.0]),
                        to: ColorRgba([0.15, 0.55, 0.9, 1.0]),
                    },
                    border_width: 2.0,
                    border_color: ColorRgba([1.0, 1.0, 1.0, 1.0]),
                    shadow: Some(BoxShadow {
                        offset: [2.0, 2.0],
                        blur_radius: 5.0,
                        spread: 0.0,
                        color: ColorRgba([0.0, 0.0, 0.0, 0.5]),
                    }),
                },
            ))
            .unwrap();
            tree.upsert_node(SceneNode::new(
                NodeId(3),
                NodeKind::GlyphRun {
                    bounds: RectF::new(28.0, 6.0, 8.0, 8.0),
                    origin: [28.0, 6.0],
                    color: ColorRgba([0.2, 0.95, 0.3, 1.0]),
                    font_id: 1,
                    font_size_px: 12.0,
                    glyphs: vec![PositionedGlyph {
                        glyph_id: 1,
                        x: 0.0,
                        y: 0.0,
                        advance: 8.0,
                    }],
                    shown_line: None,
                },
            ))
            .unwrap();
            tree.upsert_node(SceneNode::new(
                NodeId(4),
                NodeKind::BackdropBlur {
                    bounds: RectF::new(10.0, 24.0, 28.0, 18.0),
                    corners: [CornerSpec::Radius(4.0); 4],
                    blur_radius: 6.0,
                    tint: ColorRgba([0.9, 0.95, 1.0, 0.2]),
                },
            ))
            .unwrap();
            tree.upsert_node(SceneNode::new(
                NodeId(1),
                NodeKind::Group {
                    transform: Transform3D::IDENTITY,
                    clip: None,
                    opacity: 1.0,
                    tile_cache: TileCacheHint::Dynamic,
                    children: vec![NodeId(2), NodeId(3), NodeId(4)],
                },
            ))
            .unwrap();
            tree.set_root(Some(NodeId(1))).unwrap();
            tree
        };

        let seed_glyph = |renderer: &mut SceneRenderer| {
            let mut bmp = vec![0u8; 8 * 8 * 4];
            for y in 0..8usize {
                for x in 0..8usize {
                    let on = (x + y) % 2 == 0;
                    let idx = (y * 8 + x) * 4;
                    bmp[idx..idx + 4].copy_from_slice(if on {
                        &[255, 255, 255, 255]
                    } else {
                        &[0, 0, 0, 0]
                    });
                }
            }
            renderer
                .atlas_mut()
                .insert_glyph(
                    GlyphKey {
                        font_id: 1,
                        glyph_id: 1,
                        size_tenths: 120,
                        subpixel_bin: 0,
                        scale_percent: 100,
                    },
                    8,
                    8,
                    &bmp,
                )
                .unwrap();
        };

        let tree = build_scene();
        let ctx = FrameEvalContext::default();

        let open = |tier, color_mode| {
            let mut r = test_support::renderer_on(
                tier,
                SceneRendererConfig {
                    background: bg,
                    color_mode,
                    ..SceneRendererConfig::default()
                },
            );
            seed_glyph(&mut r);
            r
        };
        let ref_srgb = open(RenderTier::Cpu, ColorSpaceMode::EncodedSrgb)
            .render_scene(&tree, &ctx, [w, h])
            .unwrap();
        let ref_linear = open(RenderTier::Cpu, ColorSpaceMode::LinearFp16)
            .render_scene(&tree, &ctx, [w, h])
            .unwrap();

        // Tier 2 Vulkan parity and FP16 verification, on hardware or lavapipe:
        // the test environment provides both GPU tiers.
        {
            let mut vk = open(RenderTier::Vulkan, ColorSpaceMode::EncodedSrgb);
            let vk_srgb = vk.render_scene(&tree, &ctx, [w, h]).unwrap();
            let diff_srgb = test_support::max_lsb_diff(&vk_srgb.pixels, &ref_srgb.pixels);
            assert!(
                diff_srgb <= 1,
                "Vulkan EncodedSrgb exceeded 1 LSB vs Tier 0 CPU: max diff = {diff_srgb}"
            );

            let fp16_ok = vk
                .verify_fp16_linear_support()
                .expect("FP16 probe must complete cleanly on Vulkan");
            assert!(
                fp16_ok,
                "Vulkan adapter must pass RGBA16F storage/interpolation/blend probe within 0.004"
            );

            vk.set_color_mode(ColorSpaceMode::LinearFp16);
            let vk_linear = vk.render_scene(&tree, &ctx, [w, h]).unwrap();
            let diff_linear = test_support::max_lsb_diff(&vk_linear.pixels, &ref_linear.pixels);
            assert!(
                diff_linear <= 1,
                "Vulkan LinearFp16 exceeded 1 LSB vs Tier 0 CPU: max diff = {diff_linear}"
            );
        }

        {
            let mut gl = open(RenderTier::Gles3, ColorSpaceMode::EncodedSrgb);
            let gl_srgb = gl.render_scene(&tree, &ctx, [w, h]).unwrap();
            let diff_gl = test_support::max_lsb_diff(&gl_srgb.pixels, &ref_srgb.pixels);
            assert!(
                diff_gl <= 1,
                "GLES3 EncodedSrgb exceeded 1 LSB vs Tier 0 CPU: max diff = {diff_gl}"
            );
        }
    }
}
