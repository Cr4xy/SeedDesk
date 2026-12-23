//! Unified built-in WGSL shaders compiled to Tier 2 (SPIR-V) and Tier 1 (GLSL ES 3.00) via
//! crate::wgsl.
//! Uniforms use vec4<f32> for Vulkan/GLES 3.00 std140 compatibility; screen.size.z (0.0 Vulkan, 1.0
//! GLES FBO) gives top-down viewport coordinates.

use std::time::Instant;

use anyhow::Context;
use sha2::{Digest, Sha256};

use crate::wgsl::{
    validate_and_compile_with_policy, CompiledShader, DiskShaderCache, ShaderPolicy,
};

/// Instanced Quad / Glyph / Image shader.
///
/// - `options.x == 0.0`: solid rectangle (or rounded rect when `options.y > 0.0`)
/// - `options.x == 1.0`: exact integer `source_span` box-sampling matching `canvas.wgsl`
///   lines 31–68 so glyphs and 1:1 images never smear at reading sizes
/// - `options.x == 2.0`: exact bilinear sampling via clamped `textureLoad`
///   (`options.y > 0.5` flips `uv.y` for Y-inverted external GPU textures)
/// - `options.z == 0.0`: encoded sRGB output (straight alpha)
/// - `options.z == 1.0`: sRGB decoded -> premultiplied linear output (RGBA16F)
/// - `options.z == 2.0`: raw premultiplied linear passthrough (no sRGB decode, used by FP16 probe)
/// - `options.w == 0.0`: sampled texture has straight alpha
/// - `options.w == 1.0`: sampled texture is already premultiplied (e.g. `vello_cpu` vector bitmap)
/// - `options.w == 2.0`: sampled texture is opaque (fourth channel is padding, forced to `1.0`)
pub const QUAD_WGSL: &str = r#"
struct Screen {
    size: vec4<f32>,
}

@group(0) @binding(0) var<uniform> screen: Screen;
@group(1) @binding(0) var picture: texture_2d<f32>;

struct QuadInput {
    @location(0) rect: vec4<f32>,
    @location(1) clip: vec4<f32>,
    @location(2) color: vec4<f32>,
    @location(3) source: vec4<f32>,
    @location(4) options: vec4<f32>,
}

struct QuadOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) rect: vec4<f32>,
    @location(1) @interpolate(flat) clip: vec4<f32>,
    @location(2) @interpolate(flat) color: vec4<f32>,
    @location(3) @interpolate(flat) source: vec4<f32>,
    @location(4) @interpolate(flat) options: vec4<f32>,
}

@vertex
fn vs_quad(input: QuadInput, @builtin(vertex_index) index: u32) -> QuadOutput {
    let corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
    );
    let point = mix(input.rect.xy, input.rect.zw, corners[index]);
    let ndc_x = point.x / max(screen.size.x, 1.0) * 2.0 - 1.0;
    let y_norm = point.y / max(screen.size.y, 1.0) * 2.0;
    let ndc_y = select(1.0 - y_norm, y_norm - 1.0, screen.size.z > 0.5);
    return QuadOutput(
        vec4<f32>(ndc_x, ndc_y, 0.0, 1.0),
        input.rect,
        input.clip,
        input.color,
        input.source,
        input.options,
    );
}

fn srgb_to_linear_rgb(v: vec3<f32>) -> vec3<f32> {
    let c = clamp(v, vec3<f32>(0.0), vec3<f32>(1.0));
    let safe_hi = max((c + vec3<f32>(0.055)) / 1.055, vec3<f32>(1e-10));
    return select(pow(safe_hi, vec3<f32>(2.4)), c / 12.92, c <= vec3<f32>(0.04045));
}

fn unpremul_rgba(c: vec4<f32>) -> vec4<f32> {
    if c.a <= 0.0 {
        return vec4<f32>(0.0);
    }
    return vec4<f32>(c.rgb / c.a, c.a);
}

// A straight encoded colour held to what 8 bits could say: float simulation state
// is shown as Tier 0 shows it, 0 for what is no number. That is told by its bits,
// since a compiler may take `x != x` to be false.
fn held_texel(raw: vec4<f32>, alpha_mode: f32, linear_mode: f32) -> vec4<f32> {
    if alpha_mode > 0.5 || linear_mode > 1.5 {
        return raw;
    }
    let size = bitcast<vec4<u32>>(raw) & vec4<u32>(0x7fffffffu);
    let held = clamp(raw, vec4<f32>(0.0), vec4<f32>(1.0));
    return select(held, vec4<f32>(0.0), size > vec4<u32>(0x7f800000u));
}

fn decode_texel(texel: vec4<f32>, alpha_mode: f32, linear_mode: f32) -> vec4<f32> {
    let raw = held_texel(texel, alpha_mode, linear_mode);
    var straight = raw;
    if alpha_mode > 1.5 {
        straight = vec4<f32>(raw.rgb, 1.0);
    }
    if linear_mode > 1.5 {
        return straight;
    }
    if alpha_mode > 0.5 && alpha_mode <= 1.5 {
        straight = unpremul_rgba(raw);
    }
    if linear_mode > 0.5 {
        let lin = srgb_to_linear_rgb(straight.rgb);
        return vec4<f32>(lin * straight.a, straight.a);
    }
    return vec4<f32>(straight.rgb * straight.a, straight.a);
}

@fragment
fn fs_quad(input: QuadOutput) -> @location(0) vec4<f32> {
    let p = input.position.xy;
    if any(p < input.clip.xy) || any(p >= input.clip.zw) {
        discard;
    }

    let linear_mode = input.options.z;
    let alpha_mode = input.options.w;
    var color = input.color;

    if input.options.x == 1.0 {
        // Exact integer source_span box sampling matching canvas.wgsl. The
        // pixel size comes from the rounded edges: at a fractional scale an
        // edge lands a rounding error off a pixel boundary, and truncating
        // 39.999 to 39 would stretch the last source row or column.
        let size = max(vec2<i32>(round(input.rect.zw) - round(input.rect.xy)), vec2<i32>(1));
        let local = vec2<i32>(floor(p - input.rect.xy));
        let source_size = max(vec2<i32>(input.source.zw), vec2<i32>(1));
        let first = clamp(local * source_size / size, vec2<i32>(0), source_size - vec2<i32>(1));
        let last = min(max((local + vec2<i32>(1)) * source_size / size, first + vec2<i32>(1)), source_size);
        let src_origin = vec2<i32>(input.source.xy);
        var sum = vec4<f32>(0.0);
        var count = 0.0;
        for (var y: i32 = first.y; y < last.y; y += 1) {
            for (var x: i32 = first.x; x < last.x; x += 1) {
                let loaded = textureLoad(picture, src_origin + vec2<i32>(x, y), 0);
                var texel = held_texel(loaded, alpha_mode, linear_mode);
                if alpha_mode > 1.5 {
                    texel = vec4<f32>(texel.rgb, 1.0);
                }
                sum += texel;
                count += 1.0;
            }
        }
        var sampled = sum / max(count, 1.0);
        if alpha_mode > 0.5 && alpha_mode <= 1.5 {
            sampled = unpremul_rgba(sampled);
        }
        if linear_mode > 1.5 {
            return sampled * color;
        }
        color *= sampled;
    } else if input.options.x == 2.0 {
        let size = max(input.rect.zw - input.rect.xy, vec2<f32>(1.0));
        let raw_uv = (p - input.rect.xy) / size;
        let uv = vec2<f32>(raw_uv.x, select(raw_uv.y, 1.0 - raw_uv.y, input.options.y > 0.5));
        let src_origin = vec2<i32>(input.source.xy);
        let src_size = max(vec2<i32>(input.source.zw), vec2<i32>(1));
        let pos = uv * vec2<f32>(src_size) - vec2<f32>(0.5);
        let low = vec2<i32>(floor(pos));
        let frac = pos - floor(pos);
        let max_c = src_size - vec2<i32>(1);
        let t00 = decode_texel(textureLoad(picture, src_origin + clamp(low, vec2<i32>(0), max_c), 0), alpha_mode, linear_mode);
        let t10 = decode_texel(textureLoad(picture, src_origin + clamp(low + vec2<i32>(1, 0), vec2<i32>(0), max_c), 0), alpha_mode, linear_mode);
        let t01 = decode_texel(textureLoad(picture, src_origin + clamp(low + vec2<i32>(0, 1), vec2<i32>(0), max_c), 0), alpha_mode, linear_mode);
        let t11 = decode_texel(textureLoad(picture, src_origin + clamp(low + vec2<i32>(1, 1), vec2<i32>(0), max_c), 0), alpha_mode, linear_mode);
        let top = mix(t00, t10, frac.x);
        let bot = mix(t01, t11, frac.x);
        let premul_sample = mix(top, bot, frac.y);
        if linear_mode > 1.5 {
            return premul_sample * color;
        }
        if linear_mode > 0.5 {
            let tint_lin = srgb_to_linear_rgb(color.rgb);
            return vec4<f32>(premul_sample.rgb * tint_lin * color.a, premul_sample.a * color.a);
        }
        let straight_sample = unpremul_rgba(premul_sample);
        color *= straight_sample;
    } else if input.options.y > 0.0 {
        let local = p - input.rect.xy;
        let size = input.rect.zw - input.rect.xy;
        let radius = input.options.y;
        let offset = max(vec2<f32>(radius) - local, local - (size - vec2<f32>(radius)));
        let distance = length(max(offset, vec2<f32>(0.0))) - radius;
        let coverage = round(clamp(0.5 - distance, 0.0, 1.0) * 255.0) / 255.0;
        color.a *= coverage;
    }

    if linear_mode > 1.5 {
        return color;
    }
    if linear_mode > 0.5 {
        let lin = srgb_to_linear_rgb(color.rgb);
        return vec4<f32>(lin * color.a, color.a);
    }
    return color;
}
"#;

/// Unified instanced SdfBox shader matching canvas.wgsl lines 105-166 and reference.rs.
/// Supports 4 independent corners (square/+radius/-cut), solid/linear/radial gradients, interior
/// border coverage partitioning, and analytical Gaussian outer shadow/glow in encoded sRGB and
/// linear premultiplied modes.
pub const SDF_BOX_WGSL: &str = r#"
struct Screen {
    size: vec4<f32>,
}

@group(0) @binding(0) var<uniform> screen: Screen;

struct ShapeInput {
    @location(0) rect: vec4<f32>,
    @location(1) clip: vec4<f32>,
    @location(2) bounds: vec4<f32>,
    @location(3) corners: vec4<f32>,
    @location(4) fill: vec4<f32>,
    @location(5) fill_to: vec4<f32>,
    @location(6) gradient: vec4<f32>,
    @location(7) options: vec4<f32>,
    @location(8) edge: vec4<f32>,
    @location(9) glow: vec4<f32>,
    @location(10) glow_geometry: vec4<f32>,
}

struct ShapeOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) clip: vec4<f32>,
    @location(1) @interpolate(flat) bounds: vec4<f32>,
    @location(2) @interpolate(flat) corners: vec4<f32>,
    @location(3) @interpolate(flat) fill: vec4<f32>,
    @location(4) @interpolate(flat) fill_to: vec4<f32>,
    @location(5) @interpolate(flat) gradient: vec4<f32>,
    @location(6) @interpolate(flat) options: vec4<f32>,
    @location(7) @interpolate(flat) edge: vec4<f32>,
    @location(8) @interpolate(flat) glow: vec4<f32>,
    @location(9) @interpolate(flat) glow_geometry: vec4<f32>,
}

@vertex
fn vs_sdf_box(input: ShapeInput, @builtin(vertex_index) index: u32) -> ShapeOutput {
    let corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
    );
    let point = mix(input.rect.xy, input.rect.zw, corners[index]);
    let ndc_x = point.x / max(screen.size.x, 1.0) * 2.0 - 1.0;
    let y_norm = point.y / max(screen.size.y, 1.0) * 2.0;
    let ndc_y = select(1.0 - y_norm, y_norm - 1.0, screen.size.z > 0.5);
    return ShapeOutput(
        vec4<f32>(ndc_x, ndc_y, 0.0, 1.0),
        input.clip,
        input.bounds,
        input.corners,
        input.fill,
        input.fill_to,
        input.gradient,
        input.options,
        input.edge,
        input.glow,
        input.glow_geometry,
    );
}

fn srgb_to_linear_rgb(v: vec3<f32>) -> vec3<f32> {
    let c = clamp(v, vec3<f32>(0.0), vec3<f32>(1.0));
    let safe_hi = max((c + vec3<f32>(0.055)) / 1.055, vec3<f32>(1e-10));
    return select(pow(safe_hi, vec3<f32>(2.4)), c / 12.92, c <= vec3<f32>(0.04045));
}

fn box_distance(bounds: vec4<f32>, corners: vec4<f32>, p: vec2<f32>) -> f32 {
    let half = max(bounds.zw - bounds.xy, vec2<f32>(0.0)) * 0.5;
    let local = p - (bounds.xy + half);
    var corner = corners.x;
    if local.x >= 0.0 && local.y < 0.0 {
        corner = corners.y;
    } else if local.x >= 0.0 && local.y >= 0.0 {
        corner = corners.z;
    } else if local.x < 0.0 && local.y >= 0.0 {
        corner = corners.w;
    }
    let outside = abs(local) - half;
    let square = length(max(outside, vec2<f32>(0.0))) + min(max(outside.x, outside.y), 0.0);
    let reach = min(half.x, half.y);
    if corner > 0.0 {
        let radius = min(corner, reach);
        let inner = outside + vec2<f32>(radius);
        return length(max(inner, vec2<f32>(0.0))) + min(max(inner.x, inner.y), 0.0) - radius;
    }
    if corner < -65536.0 {
        let scoop = min(-(corner + 65536.0), reach);
        if outside.x <= 0.0 && outside.y <= 0.0 {
            return max(square, scoop - length(outside));
        }
        if outside.x <= -scoop || outside.y <= -scoop {
            return square;
        }
        return min(
            length(vec2<f32>(outside.x + scoop, outside.y)),
            length(vec2<f32>(outside.x, outside.y + scoop)),
        );
    }
    if corner < 0.0 {
        let cut = min(-corner, reach);
        return max(square, (outside.x + outside.y + cut) * 0.7071067811865476);
    }
    return square;
}

fn shape_coverage(distance: f32) -> f32 {
    return clamp(0.5 - distance, 0.0, 1.0);
}

@fragment
fn fs_sdf_box(input: ShapeOutput) -> @location(0) vec4<f32> {
    let p = input.position.xy;
    if any(p < input.clip.xy) || any(p >= input.clip.zw) {
        discard;
    }
    let size = max(input.bounds.zw - input.bounds.xy, vec2<f32>(1e-30));
    let across = (p - input.bounds.xy) / size;
    var fill = input.fill;
    if input.options.x == 1.0 {
        let along = input.gradient.zw - input.gradient.xy;
        let length2 = dot(along, along);
        var fraction = 0.0;
        if length2 > 0.0 {
            fraction = dot(across - input.gradient.xy, along) / length2;
        }
        fill = mix(input.fill, input.fill_to, clamp(fraction, 0.0, 1.0));
    } else if input.options.x == 2.0 {
        var fraction = 1.0;
        if input.gradient.z > 0.0 {
            fraction = length(across - input.gradient.xy) / input.gradient.z;
        }
        fill = mix(input.fill, input.fill_to, clamp(fraction, 0.0, 1.0));
    }

    let outline = box_distance(input.bounds, input.corners, p);
    let body = shape_coverage(outline);
    var inner = body;
    if input.options.y > 0.0 {
        inner = shape_coverage(outline + input.options.y);
    }
    let fill_share = fill.a * inner;
    let edge_share = input.edge.a * max(body - inner, 0.0);
    let opacity = clamp(input.options.w, 0.0, 1.0);

    if input.options.z > 0.5 {
        let fill_lin = srgb_to_linear_rgb(fill.rgb);
        let edge_lin = srgb_to_linear_rgb(input.edge.rgb);
        var drawn = vec4<f32>(
            fill_lin * fill_share + edge_lin * edge_share,
            fill_share + edge_share,
        );
        if input.glow.a > 0.0 {
            let moved = p - input.glow_geometry.xy;
            let outside = max(box_distance(input.bounds, input.corners, moved) - input.glow_geometry.w, 0.0);
            let deviation = max(input.glow_geometry.z, 1.0) / 3.0;
            let shown = input.glow.a * exp(-0.5 * (outside / deviation) * (outside / deviation));
            let glow_lin = srgb_to_linear_rgb(input.glow.rgb);
            let under = 1.0 - drawn.a;
            drawn = vec4<f32>(
                drawn.rgb + glow_lin * shown * under,
                drawn.a + shown * under,
            );
        }
        if drawn.a <= 0.0 || opacity <= 0.0 {
            discard;
        }
        return drawn * opacity;
    }

    var drawn = vec4<f32>(
        fill.rgb * fill_share + input.edge.rgb * edge_share,
        fill_share + edge_share,
    );
    if input.glow.a > 0.0 {
        let moved = p - input.glow_geometry.xy;
        let outside = max(box_distance(input.bounds, input.corners, moved) - input.glow_geometry.w, 0.0);
        let deviation = max(input.glow_geometry.z, 1.0) / 3.0;
        let shown = input.glow.a * exp(-0.5 * (outside / deviation) * (outside / deviation));
        let under = 1.0 - drawn.a;
        drawn = vec4<f32>(
            drawn.rgb + input.glow.rgb * shown * under,
            drawn.a + shown * under,
        );
    }
    if drawn.a <= 0.0 || opacity <= 0.0 {
        discard;
    }
    return vec4<f32>(drawn.rgb / drawn.a, min(drawn.a * opacity, 1.0));
}
"#;

/// Separable 17-tap Gaussian backdrop blur matching reference.rs::draw_backdrop_blur and
/// reference_linear.rs::draw_backdrop_blur.
/// Uses taps -8..=8, d = tap / 8.0, weight exp(-4.5 * d * d), and configurable downsample scale via
/// source_size vs screen_size.
pub const BLUR_WGSL: &str = r#"
struct BlurParams {
    screen_size: vec4<f32>, // xy = target size, z = y_flip, w = linear_mode
    direction: vec4<f32>,   // xy = axis (1,0) or (0,1), z = radius_px, w = pass (0=horiz, 1=vert+mask+tint)
    bounds: vec4<f32>,      // SDF bounds [left, top, right, bottom] in target pixels
    corners: vec4<f32>,     // 4 signed corners
    clip: vec4<f32>,        // clip rect [left, top, right, bottom]
    tint: vec4<f32>,        // straight sRGB tint
    source_size: vec4<f32>, // xy = source texture size, z = opacity, w = 0
}

@group(0) @binding(0) var<uniform> params: BlurParams;
@group(1) @binding(0) var src_tex: texture_2d<f32>;
@group(1) @binding(1) var src_sampler: sampler;

struct BlurOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_blur(@builtin(vertex_index) index: u32) -> BlurOut {
    let corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
    );
    let c = corners[index];
    let ndc_x = c.x * 2.0 - 1.0;
    let ndc_y = select(1.0 - c.y * 2.0, c.y * 2.0 - 1.0, params.screen_size.z > 0.5);
    return BlurOut(vec4<f32>(ndc_x, ndc_y, 0.0, 1.0), c);
}

fn srgb_to_linear_rgb(v: vec3<f32>) -> vec3<f32> {
    let c = clamp(v, vec3<f32>(0.0), vec3<f32>(1.0));
    let safe_hi = max((c + vec3<f32>(0.055)) / 1.055, vec3<f32>(1e-10));
    return select(pow(safe_hi, vec3<f32>(2.4)), c / 12.92, c <= vec3<f32>(0.04045));
}

fn box_distance(bounds: vec4<f32>, corners: vec4<f32>, p: vec2<f32>) -> f32 {
    let half = max(bounds.zw - bounds.xy, vec2<f32>(0.0)) * 0.5;
    let local = p - (bounds.xy + half);
    var corner = corners.x;
    if local.x >= 0.0 && local.y < 0.0 {
        corner = corners.y;
    } else if local.x >= 0.0 && local.y >= 0.0 {
        corner = corners.z;
    } else if local.x < 0.0 && local.y >= 0.0 {
        corner = corners.w;
    }
    let outside = abs(local) - half;
    let square = length(max(outside, vec2<f32>(0.0))) + min(max(outside.x, outside.y), 0.0);
    let reach = min(half.x, half.y);
    if corner > 0.0 {
        let radius = min(corner, reach);
        let inner = outside + vec2<f32>(radius);
        return length(max(inner, vec2<f32>(0.0))) + min(max(inner.x, inner.y), 0.0) - radius;
    }
    if corner < -65536.0 {
        let scoop = min(-(corner + 65536.0), reach);
        if outside.x <= 0.0 && outside.y <= 0.0 {
            return max(square, scoop - length(outside));
        }
        if outside.x <= -scoop || outside.y <= -scoop {
            return square;
        }
        return min(
            length(vec2<f32>(outside.x + scoop, outside.y)),
            length(vec2<f32>(outside.x, outside.y + scoop)),
        );
    }
    if corner < 0.0 {
        let cut = min(-corner, reach);
        return max(square, (outside.x + outside.y + cut) * 0.7071067811865476);
    }
    return square;
}

@fragment
fn fs_blur(input: BlurOut) -> @location(0) vec4<f32> {
    let p = input.position.xy;
    let is_final = params.direction.w > 0.5;
    let is_linear = params.screen_size.w > 0.5;

    var mask = 1.0;
    if is_final {
        if any(p < params.clip.xy) || any(p >= params.clip.zw) {
            discard;
        }
        mask = clamp(0.5 - box_distance(params.bounds, params.corners, p), 0.0, 1.0) * clamp(params.source_size.z, 0.0, 1.0);
        if mask <= 0.0 {
            discard;
        }
    }

    let step_uv = params.direction.xy * (params.direction.z / max(params.source_size.xy, vec2<f32>(1.0)));
    var sum = vec4<f32>(0.0);
    var wsum = 0.0;
    for (var tap: i32 = -8; tap <= 8; tap += 1) {
        let d = f32(tap) / 8.0;
        let w = exp(-4.5 * d * d);
        let sample_uv = clamp(input.uv + step_uv * d, vec2<f32>(0.0), vec2<f32>(1.0));
        let texel = textureSampleLevel(src_tex, src_sampler, sample_uv, 0.0);
        if is_linear {
            sum += texel * w;
        } else {
            sum += vec4<f32>(texel.rgb * texel.a, texel.a) * w;
        }
        wsum += w;
    }
    let avg = sum / max(wsum, 1e-6);

    if !is_final {
        if is_linear {
            return avg;
        }
        if avg.a <= 0.0 {
            return vec4<f32>(0.0);
        }
        return vec4<f32>(avg.rgb / avg.a, avg.a);
    }

    if is_linear {
        let tint_lin = vec4<f32>(srgb_to_linear_rgb(params.tint.rgb) * params.tint.a, params.tint.a);
        let tinted = tint_lin + avg * (1.0 - tint_lin.a);
        return tinted * mask;
    }

    var blurred = vec4<f32>(0.0);
    if avg.a > 0.0 {
        blurred = vec4<f32>(avg.rgb / avg.a, avg.a);
    }
    let t = params.tint;
    let out_a = t.a + blurred.a * (1.0 - t.a);
    var tinted_rgb = vec3<f32>(0.0);
    if out_a > 0.0 {
        tinted_rgb = (t.rgb * t.a + blurred.rgb * blurred.a * (1.0 - t.a)) / out_a;
    }
    return vec4<f32>(tinted_rgb, out_a * mask);
}
"#;

/// Present / output colour encode shader.
///
/// Reads a premultiplied working target 1:1 via `textureLoad` and writes
/// straight-alpha output, the convention every tier's output shares.
/// Under a non-identity [`crate::color::OutputColorTransform`]
/// it decodes encoded sRGB to linear light (a linear working target already
/// is), applies the 3x3 primaries matrix, encodes through the per-channel
/// encode LUTs or the analytic sRGB curve, and scales alpha by `opacity`,
/// exactly as `OutputColorTransform::encode_linear_premul` does on Tier 0.
pub const PRESENT_WGSL: &str = r#"
struct PresentParams {
    screen_size: vec4<f32>, // xy = size, z = y_flip, w = 1 when the working target is linear light
    row_r: vec4<f32>,       // xyz = matrix row 0, w = opacity
    row_g: vec4<f32>,       // xyz = matrix row 1, w = 1 when the output transform is not identity sRGB
    row_b: vec4<f32>,       // xyz = matrix row 2, w = 1 when the encode LUTs replace the sRGB curve
    lut_len: vec4<f32>,     // xyz = entries of the red, green and blue encode LUTs, w = 1 when source is opaque (ignore texel.a)
    src_region: vec4<f32>,  // xy = source origin offset in texels, zw = per-axis source texels per destination pixel
}

@group(0) @binding(0) var<uniform> present: PresentParams;
@group(1) @binding(0) var working_tex: texture_2d<f32>;
@group(2) @binding(1) var encode_luts: texture_2d<f32>;

struct PresentOut {
    @builtin(position) position: vec4<f32>,
}

@vertex
fn vs_present(@builtin(vertex_index) index: u32) -> PresentOut {
    let corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
    );
    let c = corners[index];
    let ndc_x = c.x * 2.0 - 1.0;
    let ndc_y = select(1.0 - c.y * 2.0, c.y * 2.0 - 1.0, present.screen_size.z > 0.5);
    return PresentOut(vec4<f32>(ndc_x, ndc_y, 0.0, 1.0));
}

fn linear_to_srgb_rgb(v: vec3<f32>) -> vec3<f32> {
    let c = clamp(v, vec3<f32>(0.0), vec3<f32>(1.0));
    let safe_hi = max(c, vec3<f32>(1e-10));
    return select(
        1.055 * pow(safe_hi, vec3<f32>(1.0 / 2.4)) - vec3<f32>(0.055),
        c * 12.92,
        c <= vec3<f32>(0.0031308),
    );
}

fn srgb_to_linear_rgb(v: vec3<f32>) -> vec3<f32> {
    let c = clamp(v, vec3<f32>(0.0), vec3<f32>(1.0));
    let safe_hi = max((c + vec3<f32>(0.055)) / 1.055, vec3<f32>(1e-10));
    return select(pow(safe_hi, vec3<f32>(2.4)), c / 12.92, c <= vec3<f32>(0.04045));
}

// Linear-interpolated lookup in row `row` of the encode LUTs, as
// `TransferLut::sample` does.
fn lut_sample(row: i32, count: f32, x: f32) -> f32 {
    let max_idx = max(count - 1.0, 1.0);
    let p = clamp(x, 0.0, 1.0) * max_idx;
    let lo = min(floor(p), max_idx);
    let hi = min(lo + 1.0, max_idx);
    let a = textureLoad(encode_luts, vec2<i32>(i32(lo), row), 0).r;
    let b = textureLoad(encode_luts, vec2<i32>(i32(hi), row), 0).r;
    return a + (b - a) * (p - lo);
}

@fragment
fn fs_present(input: PresentOut) -> @location(0) vec4<f32> {
    let size = max(vec2<i32>(present.screen_size.xy), vec2<i32>(1));
    let coord = clamp(
        vec2<i32>(floor(input.position.xy * present.src_region.zw + present.src_region.xy)),
        vec2<i32>(0),
        size - vec2<i32>(1),
    );
    let texel = textureLoad(working_tex, coord, 0);
    let opacity = clamp(present.row_r.w, 0.0, 1.0);
    let opaque_source = present.lut_len.w > 0.5;
    var alpha = 1.0;
    var straight = texel.rgb;
    if !opaque_source {
        alpha = clamp(texel.a, 0.0, 1.0);
        if texel.a > 0.0 {
            straight = texel.rgb / texel.a;
        } else {
            straight = vec3<f32>(0.0);
        }
    }
    let linear_target = present.screen_size.w > 0.5;
    if !linear_target && present.row_g.w < 0.5 {
        return vec4<f32>(clamp(straight, vec3<f32>(0.0), vec3<f32>(1.0)), clamp(alpha * opacity, 0.0, 1.0));
    }
    var lin = straight;
    if !linear_target {
        lin = srgb_to_linear_rgb(straight);
    }
    let mapped = vec3<f32>(
        dot(present.row_r.xyz, lin),
        dot(present.row_g.xyz, lin),
        dot(present.row_b.xyz, lin),
    );
    var encoded = linear_to_srgb_rgb(mapped);
    if present.row_b.w > 0.5 {
        encoded = vec3<f32>(
            lut_sample(0, present.lut_len.x, mapped.r),
            lut_sample(1, present.lut_len.y, mapped.g),
            lut_sample(2, present.lut_len.z, mapped.b),
        );
    }
    return vec4<f32>(encoded, clamp(alpha * opacity, 0.0, 1.0));
}
"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BuiltinShader {
    Quad,
    SdfBox,
    Blur,
    Present,
}

impl BuiltinShader {
    pub const ALL: [Self; 4] = [Self::Quad, Self::SdfBox, Self::Blur, Self::Present];

    pub fn source(self) -> &'static str {
        match self {
            Self::Quad => QUAD_WGSL,
            Self::SdfBox => SDF_BOX_WGSL,
            Self::Blur => BLUR_WGSL,
            Self::Present => PRESENT_WGSL,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Quad => "seeddesk_quad",
            Self::SdfBox => "seeddesk_sdf_box",
            Self::Blur => "seeddesk_blur",
            Self::Present => "seeddesk_present",
        }
    }

    pub fn vertex_entry(self) -> &'static str {
        match self {
            Self::Quad => "vs_quad",
            Self::SdfBox => "vs_sdf_box",
            Self::Blur => "vs_blur",
            Self::Present => "vs_present",
        }
    }

    pub fn fragment_entry(self) -> &'static str {
        match self {
            Self::Quad => "fs_quad",
            Self::SdfBox => "fs_sdf_box",
            Self::Blur => "fs_blur",
            Self::Present => "fs_present",
        }
    }
}

/// All four built-in shaders validated and translated for both Vulkan (SPIR-V /
/// normalized WGSL) and GLES 3.00 (`#version 300 es`).
#[derive(Clone, Debug)]
pub struct CompiledBuiltinShaders {
    pub quad: CompiledShader,
    pub sdf_box: CompiledShader,
    pub blur: CompiledShader,
    pub present: CompiledShader,
}

fn builtin_storage_key(source: &str, policy: &ShaderPolicy) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"seeddesk-builtin-shader-v1");
    hasher.update(source.as_bytes());
    hasher.update(policy.fingerprint().as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Compiles and validates one built-in WGSL shader under [`ShaderPolicy::built_in()`],
/// consulting and populating `cache` when provided.
pub fn compile_builtin(
    shader: BuiltinShader,
    cache: Option<&DiskShaderCache>,
) -> anyhow::Result<CompiledShader> {
    let policy = ShaderPolicy::built_in();
    let source = shader.source();
    let storage_key = builtin_storage_key(source, &policy);

    if let Some(disk_cache) = cache {
        if let Some(entry) = disk_cache.get_by_storage_key(&storage_key) {
            return Ok(entry.shader);
        }
    }

    // Measurement-only compilation duration telemetry (`seeddesk-render` is
    // independent of `seeddesk-core` and does not participate in harness clocks).
    #[allow(clippy::disallowed_methods)]
    let started = Instant::now();
    let compiled = validate_and_compile_with_policy(source, &policy)
        .with_context(|| format!("failed to compile built-in shader `{}`", shader.label()));
    #[allow(clippy::disallowed_methods)]
    let elapsed_us = started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;

    match compiled {
        Ok(compiled) => {
            if let Some(disk_cache) = cache {
                disk_cache.record_compilation(elapsed_us);
                let _ = disk_cache.put_by_storage_key(&storage_key, &compiled, None);
            }
            Ok(compiled)
        }
        Err(err) => {
            if let Some(disk_cache) = cache {
                disk_cache.record_failure(elapsed_us);
            }
            Err(err)
        }
    }
}

pub fn compile_all_builtins(
    cache: Option<&DiskShaderCache>,
) -> anyhow::Result<CompiledBuiltinShaders> {
    Ok(CompiledBuiltinShaders {
        quad: compile_builtin(BuiltinShader::Quad, cache)?,
        sdf_box: compile_builtin(BuiltinShader::SdfBox, cache)?,
        blur: compile_builtin(BuiltinShader::Blur, cache)?,
        present: compile_builtin(BuiltinShader::Present, cache)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_builtin_wgsl_shaders_compile_to_spirv_and_glsl_es_300() {
        for shader in BuiltinShader::ALL {
            let compiled = compile_builtin(shader, None)
                .unwrap_or_else(|e| panic!("{} failed: {e:#}", shader.label()));
            assert_eq!(
                compiled.spirv.first().copied(),
                Some(0x0723_0203),
                "{} SPIR-V magic mismatch",
                shader.label()
            );
            assert_eq!(
                compiled.glsl_es.len(),
                2,
                "{} should have vertex + fragment GLSL ES entry points",
                shader.label()
            );
            let mut has_vs = false;
            let mut has_fs = false;
            for ep in &compiled.glsl_es {
                assert!(
                    ep.source.starts_with("#version 300 es"),
                    "{} ({}) GLSL ES header missing:\n{}",
                    shader.label(),
                    ep.name,
                    ep.source
                );
                if ep.name == shader.vertex_entry() && ep.gl_shader_kind == glow::VERTEX_SHADER {
                    has_vs = true;
                }
                if ep.name == shader.fragment_entry() && ep.gl_shader_kind == glow::FRAGMENT_SHADER
                {
                    has_fs = true;
                }
            }
            assert!(has_vs, "{} missing vertex GLSL entry point", shader.label());
            assert!(
                has_fs,
                "{} missing fragment GLSL entry point",
                shader.label()
            );
        }
    }
}
