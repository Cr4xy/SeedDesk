//! Multi-target WGSL compilation: validation, normalized WGSL, SPIR-V, and GLSL ES 3.00.

use anyhow::Context;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::validate::{
    hex_digest, validate_module, ShaderBindingInfo, ShaderCostReport, ShaderEntryPointInfo,
    ShaderPolicy,
};

/// One entry point translated to GLSL ES 3.00 for the GLES tier.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlslEntryPoint {
    pub name: String,
    /// `glow::VERTEX_SHADER` or `glow::FRAGMENT_SHADER`.
    pub gl_shader_kind: u32,
    pub source: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompiledShader {
    /// The SHA-256 of the normalised WGSL, as lowercase hex: the key of
    /// the on-disk pipeline cache, unchanged by comments or layout.
    pub cache_key: String,
    /// The module written back as WGSL by naga.
    pub normalized_wgsl: String,
    pub spirv: Vec<u32>,
    /// The vertex and fragment entry points for the GLES tier. Compute
    /// entry points have no GLSL ES 3.00 form and are left out.
    pub glsl_es: Vec<GlslEntryPoint>,
    pub cost: ShaderCostReport,
    pub bindings: Vec<ShaderBindingInfo>,
    pub entry_points: Vec<ShaderEntryPointInfo>,
}

pub fn validate_and_compile(source: &str) -> anyhow::Result<CompiledShader> {
    validate_and_compile_with_policy(source, &ShaderPolicy::built_in())
}

/// Parses WGSL, runs Naga validation and static safety/cost checks under
/// `policy`, and translates the module to normalized WGSL, SPIR-V (Tier 2),
/// and GLSL ES 3.00 (Tier 1).
pub fn validate_and_compile_with_policy(
    source: &str,
    policy: &ShaderPolicy,
) -> anyhow::Result<CompiledShader> {
    let module = naga::front::wgsl::parse_str(source)
        .map_err(|error| anyhow::anyhow!("{}", error.emit_to_string(source)))
        .context("the shader is not valid WGSL")?;
    let info = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::empty(),
    )
    .validate(&module)
    .context("the shader does not pass validation")?;

    let validation =
        validate_module(&module, &info, policy).context("the shader violates the safety policy")?;

    let normalized_wgsl =
        naga::back::wgsl::write_string(&module, &info, naga::back::wgsl::WriterFlags::empty())
            .context("the shader cannot be written back as WGSL")?;
    let spirv =
        naga::back::spv::write_vec(&module, &info, &naga::back::spv::Options::default(), None)
            .context("the shader cannot be translated to SPIR-V")?;

    // GLSL ES leaves an out-of-range index or texel load undefined, and
    // naga's GLSL backend checks neither, so an untrusted material's GLSL is
    // written from a copy holding both in range.
    let restricted = if policy.restrict_gles_bounds {
        Some(
            super::restrict::restrict_module_for_gles(&module, &info)
                .context("the shader cannot be held in bounds for GLSL ES 3.00")?,
        )
    } else {
        None
    };
    let (glsl_module, glsl_info) = restricted
        .as_ref()
        .map_or((&module, &info), |(module, info)| (module, info));

    let options = naga::back::glsl::Options {
        version: naga::back::glsl::Version::new_gles(300),
        ..naga::back::glsl::Options::default()
    };
    let mut glsl_es = Vec::new();
    for entry_point in &glsl_module.entry_points {
        let Some(gl_shader_kind) = crate::gles3::gl_shader_kind(entry_point.stage) else {
            continue;
        };
        let pipeline = naga::back::glsl::PipelineOptions {
            shader_stage: entry_point.stage,
            entry_point: entry_point.name.clone(),
            multiview: None,
        };
        let mut glsl_source = String::new();
        naga::back::glsl::Writer::new(
            &mut glsl_source,
            glsl_module,
            glsl_info,
            &options,
            &pipeline,
            naga::proc::BoundsCheckPolicies::default(),
        )
        .and_then(|mut writer| writer.write())
        .with_context(|| {
            format!(
                "the entry point {} cannot be translated to GLSL ES 3.00",
                entry_point.name
            )
        })?;
        glsl_es.push(GlslEntryPoint {
            name: entry_point.name.clone(),
            gl_shader_kind,
            source: glsl_source,
        });
    }

    let cache_key = hex_digest(&Sha256::digest(normalized_wgsl.as_bytes()));
    tracing::debug!(
        entry_points = validation.entry_points.len(),
        bindings = validation.bindings.len(),
        cost_score = validation.cost.cost_score,
        quality = ?validation.cost.quality_tier,
        "compiled a WGSL shader"
    );

    Ok(CompiledShader {
        cache_key,
        normalized_wgsl,
        spirv,
        glsl_es,
        cost: validation.cost,
        bindings: validation.bindings,
        entry_points: validation.entry_points,
    })
}

pub(crate) fn source_digest(source: &str) -> String {
    hex_digest(&Sha256::digest(source.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wgsl::validate::{ShaderBindingKind, ShaderStageKind};

    const FULLSCREEN_BLUR_17: &str = "
        struct BlurParams {
            texel_step: vec2<f32>,
            sigma: f32,
            _pad: f32,
        }
        @group(0) @binding(0) var<uniform> params: BlurParams;
        @group(1) @binding(0) var src_tex: texture_2d<f32>;
        @group(1) @binding(1) var src_sampler: sampler;

        struct VsOut {
            @builtin(position) pos: vec4<f32>,
            @location(0) uv: vec2<f32>,
        }

        @vertex
        fn vs_main(@builtin(vertex_index) idx: u32) -> VsOut {
            let x = f32(i32(idx) - 1);
            let y = f32(i32(idx & 1u) * 2 - 1);
            return VsOut(vec4<f32>(x, y, 0.0, 1.0), vec2<f32>(x * 0.5 + 0.5, 0.5 - y * 0.5));
        }

        @fragment
        fn fs_main(input: VsOut) -> @location(0) vec4<f32> {
            var sum = vec4<f32>(0.0);
            var wsum = 0.0;
            for (var i: i32 = -8; i <= 8; i += 1) {
                let fi = f32(i);
                let w = exp(-0.5 * fi * fi / max(params.sigma * params.sigma, 0.01));
                sum += textureSample(src_tex, src_sampler, input.uv + params.texel_step * fi) * w;
                wsum += w;
            }
            return sum / max(wsum, 0.0001);
        }
    ";

    const CANVAS_LIKE_SHADER: &str = "
        struct Screen { size: vec4<f32> }
        @group(0) @binding(0) var<uniform> screen: Screen;
        @group(1) @binding(0) var picture: texture_2d<f32>;

        struct Input {
            @location(0) rect: vec4<f32>,
            @location(1) color: vec4<f32>,
            @location(2) source: vec4<f32>,
            @location(3) options: vec4<f32>,
        }
        struct Output {
            @builtin(position) position: vec4<f32>,
            @location(0) @interpolate(flat) rect: vec4<f32>,
            @location(1) @interpolate(flat) color: vec4<f32>,
            @location(2) @interpolate(flat) source: vec4<f32>,
            @location(3) @interpolate(flat) options: vec4<f32>,
        }

        @vertex
        fn vertex(input: Input, @builtin(vertex_index) index: u32) -> Output {
            let corners = array<vec2<f32>, 6>(
                vec2(0., 0.), vec2(1., 0.), vec2(0., 1.),
                vec2(0., 1.), vec2(1., 0.), vec2(1., 1.)
            );
            let point = mix(input.rect.xy, input.rect.zw, corners[index]);
            let ndc = vec4(
                point.x / screen.size.x * 2. - 1.,
                1. - point.y / screen.size.y * 2.,
                0.,
                1.
            );
            return Output(ndc, input.rect, input.color, input.source, input.options);
        }

        @fragment
        fn fragment(input: Output) -> @location(0) vec4<f32> {
            let p = input.position.xy;
            var color = input.color;
            if input.options.x == 1. {
                let size = max(vec2<i32>(input.rect.zw - input.rect.xy), vec2<i32>(1));
                let local = vec2<i32>(floor(p - input.rect.xy));
                let source_size = max(vec2<i32>(input.source.zw), vec2<i32>(1));
                let first = clamp(local * source_size / size, vec2<i32>(0), source_size - vec2<i32>(1));
                let last = min(max((local + vec2<i32>(1)) * source_size / size, first + vec2<i32>(1)), source_size);
                var sum = vec4<f32>(0.);
                var count = 0.;
                for (var y = first.y; y < last.y; y++) {
                    for (var x = first.x; x < last.x; x++) {
                        sum += textureLoad(picture, vec2<i32>(input.source.xy) + vec2(x, y), 0);
                        count += 1.;
                    }
                }
                color *= sum / max(count, 1.);
            }
            return color;
        }
    ";

    #[test]
    fn theme_material_17_tap_blur_compiles_to_spirv_and_glsl_es_300() {
        let compiled =
            validate_and_compile_with_policy(FULLSCREEN_BLUR_17, &ShaderPolicy::theme_material())
                .unwrap();
        assert_eq!(compiled.spirv[0], 0x0723_0203);
        assert_eq!(compiled.glsl_es.len(), 2);
        for ep in &compiled.glsl_es {
            assert!(ep.source.starts_with("#version 300 es"), "{}", ep.source);
        }
        assert_eq!(compiled.cost.estimated_texture_samples, 17);
        assert_eq!(compiled.cost.max_loop_trip_count, 17);
        assert_eq!(compiled.bindings.len(), 3);
        assert_eq!(compiled.bindings[0].kind, ShaderBindingKind::UniformBuffer);
        assert_eq!(compiled.bindings[1].kind, ShaderBindingKind::SampledTexture);
        assert_eq!(compiled.bindings[2].kind, ShaderBindingKind::Sampler);
        assert_eq!(compiled.entry_points.len(), 2);
        assert_eq!(compiled.entry_points[0].stage, ShaderStageKind::Vertex);
        assert_eq!(compiled.entry_points[1].stage, ShaderStageKind::Fragment);
    }

    #[test]
    fn canvas_like_builtin_shader_compiles_under_builtin_policy_and_is_rejected_as_theme() {
        let compiled = validate_and_compile(CANVAS_LIKE_SHADER).unwrap();
        assert_eq!(compiled.spirv[0], 0x0723_0203);
        assert_eq!(compiled.glsl_es.len(), 2);
        assert!(compiled.glsl_es[0].source.starts_with("#version 300 es"));
        assert!(compiled.glsl_es[1].source.starts_with("#version 300 es"));
        assert_eq!(compiled.bindings.len(), 2);

        // Dynamic box-sampling bounds must be rejected under strict theme policy.
        let err =
            validate_and_compile_with_policy(CANVAS_LIKE_SHADER, &ShaderPolicy::theme_material())
                .unwrap_err();
        assert!(format!("{err:#}").contains("unbounded loop"), "{err:#}");
    }

    #[test]
    fn recursive_wgsl_is_rejected_before_code_generation() {
        let recursive = "
            fn recurse(n: i32) -> i32 {
                if (n <= 0) { return 0; }
                return recurse(n - 1);
            }
            @fragment
            fn fs_main() -> @location(0) vec4<f32> {
                return vec4<f32>(f32(recurse(4)), 0.0, 0.0, 1.0);
            }
        ";
        assert!(
            validate_and_compile_with_policy(recursive, &ShaderPolicy::theme_material()).is_err()
        );
    }
}
