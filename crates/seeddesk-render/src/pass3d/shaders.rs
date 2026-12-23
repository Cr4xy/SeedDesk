//! Textures use manual bilinear textureLoad instead of samplers so CPU and GPU tiers match to
//! rounding.

use anyhow::Context;

use crate::wgsl::{validate_and_compile_with_policy, CompiledShader, ShaderPolicy};

pub const MESH_VERTEX_ENTRY: &str = "vs_mesh";
pub const MESH_FRAGMENT_ENTRY: &str = "fs_mesh";

/// The PBR-lite `Mesh3D` shader: [`super::MeshUniforms`] at group 0, the
/// albedo texture at group 1 binding 0 and the normal map at binding 1.
pub const MESH_WGSL: &str = r#"
struct Light {
    position: vec4<f32>,
    color: vec4<f32>,
    params: vec4<f32>,
}

struct Mesh {
    mvp: mat4x4<f32>,
    model: mat4x4<f32>,
    normal_matrix: mat4x4<f32>,
    target_size: vec4<f32>,
    base_color: vec4<f32>,
    material: vec4<f32>,
    eye: vec4<f32>,
    texture_sizes: vec4<f32>,
    clip: vec4<f32>,
    options: vec4<f32>,
    lights: array<Light, 8>,
}

@group(0) @binding(0) var<uniform> mesh: Mesh;
@group(1) @binding(0) var albedo_tex: texture_2d<f32>;
@group(1) @binding(1) var normal_tex: texture_2d<f32>;

struct VertexIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
}

struct VertexOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
}

@vertex
fn vs_mesh(v: VertexIn) -> VertexOut {
    let local = vec4<f32>(v.pos, 1.0);
    let placed = mesh.model * local;
    let w = select(placed.w, 1e-6, abs(placed.w) < 1e-6);
    var out: VertexOut;
    out.clip_pos = mesh.mvp * local;
    out.world = placed.xyz / w;
    out.normal = (mesh.normal_matrix * vec4<f32>(v.normal, 0.0)).xyz;
    out.uv = v.uv;
    return out;
}

fn srgb_to_linear(v: vec3<f32>) -> vec3<f32> {
    let c = clamp(v, vec3<f32>(0.0), vec3<f32>(1.0));
    let hi = pow(max((c + vec3<f32>(0.055)) / 1.055, vec3<f32>(1e-10)), vec3<f32>(2.4));
    return select(hi, c / 12.92, c <= vec3<f32>(0.04045));
}

fn linear_to_srgb(v: vec3<f32>) -> vec3<f32> {
    let c = clamp(v, vec3<f32>(0.0), vec3<f32>(1.0));
    let hi = 1.055 * pow(max(c, vec3<f32>(1e-10)), vec3<f32>(1.0 / 2.4)) - vec3<f32>(0.055);
    return select(hi, c * 12.92, c <= vec3<f32>(0.0031308));
}

fn albedo_texel(p: vec2<i32>, size: vec2<i32>) -> vec4<f32> {
    return textureLoad(albedo_tex, clamp(p, vec2<i32>(0), size - vec2<i32>(1)), 0);
}

fn normal_texel(p: vec2<i32>, size: vec2<i32>) -> vec4<f32> {
    return textureLoad(normal_tex, clamp(p, vec2<i32>(0), size - vec2<i32>(1)), 0);
}

fn bilinear_albedo(size_f: vec2<f32>, uv: vec2<f32>) -> vec4<f32> {
    let size = max(vec2<i32>(size_f), vec2<i32>(1));
    let p = uv * size_f - vec2<f32>(0.5);
    let base = floor(p);
    let f = p - base;
    let i = vec2<i32>(base);
    let a = albedo_texel(i, size);
    let b = albedo_texel(i + vec2<i32>(1, 0), size);
    let c = albedo_texel(i + vec2<i32>(0, 1), size);
    let d = albedo_texel(i + vec2<i32>(1, 1), size);
    return mix(mix(a, b, f.x), mix(c, d, f.x), f.y);
}

fn bilinear_normal(size_f: vec2<f32>, uv: vec2<f32>) -> vec4<f32> {
    let size = max(vec2<i32>(size_f), vec2<i32>(1));
    let p = uv * size_f - vec2<f32>(0.5);
    let base = floor(p);
    let f = p - base;
    let i = vec2<i32>(base);
    let a = normal_texel(i, size);
    let b = normal_texel(i + vec2<i32>(1, 0), size);
    let c = normal_texel(i + vec2<i32>(0, 1), size);
    let d = normal_texel(i + vec2<i32>(1, 1), size);
    return mix(mix(a, b, f.x), mix(c, d, f.x), f.y);
}

fn safe_normalize(v: vec3<f32>, fallback: vec3<f32>) -> vec3<f32> {
    let len = length(v);
    if len <= 1e-8 {
        return fallback;
    }
    return v / len;
}

@fragment
fn fs_mesh(frag: VertexOut) -> @location(0) vec4<f32> {
    let p = frag.clip_pos.xy;
    if any(p < mesh.clip.xy) || any(p >= mesh.clip.zw) {
        discard;
    }
    var albedo_enc = mesh.base_color;
    if mesh.material.z > 0.5 {
        albedo_enc = albedo_enc * bilinear_albedo(mesh.texture_sizes.xy, frag.uv);
    }
    let albedo = srgb_to_linear(albedo_enc.rgb);
    let world = frag.world;
    let v = safe_normalize(mesh.eye.xyz - world, vec3<f32>(0.0, 0.0, 1.0));
    var n = safe_normalize(frag.normal, vec3<f32>(0.0, 0.0, 1.0));
    if dot(n, v) < 0.0 {
        n = -n;
    }
    if mesh.material.w > 0.5 {
        let axis = mesh.model[0].xyz;
        let t = safe_normalize(axis - n * dot(n, axis), vec3<f32>(1.0, 0.0, 0.0));
        let b = cross(n, t);
        let ts = bilinear_normal(mesh.texture_sizes.zw, frag.uv).xyz * 2.0 - vec3<f32>(1.0);
        n = safe_normalize(t * ts.x + b * ts.y + n * ts.z, n);
    }

    var color = albedo;
    if mesh.options.y > 0.5 {
        let roughness = clamp(mesh.material.x, 0.04, 1.0);
        let metallic = mesh.material.y;
        let alpha = roughness * roughness;
        let alpha2 = alpha * alpha;
        let k = (roughness + 1.0) * (roughness + 1.0) / 8.0;
        let f0 = mix(vec3<f32>(0.04), albedo, metallic);
        let n_dot_v = max(dot(n, v), 1e-4);
        let up = 0.5 - 0.5 * n.y;
        let ambient = albedo
            * mix(vec3<f32>(0.06, 0.055, 0.05), vec3<f32>(0.16, 0.17, 0.2), up)
            * mesh.eye.w;
        var diffuse = vec3<f32>(0.0);
        var specular = vec3<f32>(0.0);
        var diffuse_energy = 0.0;
        let count = u32(mesh.options.x);
        for (var i: u32 = 0u; i < 8u; i = i + 1u) {
            if i >= count {
                break;
            }
            let light = mesh.lights[i];
            var l = vec3<f32>(0.0, 0.0, 1.0);
            var attenuation = 1.0;
            if light.position.w > 1.5 {
                let to_light = light.position.xyz - world;
                let dist = length(to_light);
                l = safe_normalize(to_light, vec3<f32>(0.0, 0.0, 1.0));
                let radius = light.params.x;
                if radius > 0.0 {
                    let x = clamp(1.0 - (dist / radius) * (dist / radius), 0.0, 1.0);
                    attenuation = x * x;
                }
            } else {
                l = safe_normalize(light.position.xyz, vec3<f32>(0.0, 0.0, 1.0));
            }
            let n_dot_l = max(dot(n, l), 0.0);
            if n_dot_l <= 0.0 || attenuation <= 0.0 {
                continue;
            }
            let radiance = light.color.rgb * (light.color.w * attenuation);
            let h = safe_normalize(l + v, n);
            let n_dot_h = max(dot(n, h), 0.0);
            let v_dot_h = max(dot(v, h), 0.0);
            let dd = n_dot_h * n_dot_h * (alpha2 - 1.0) + 1.0;
            let d = alpha2 / max(3.14159265 * dd * dd, 1e-7);
            let g = (n_dot_v / (n_dot_v * (1.0 - k) + k)) * (n_dot_l / (n_dot_l * (1.0 - k) + k));
            let fresnel = f0 + (vec3<f32>(1.0) - f0) * pow(1.0 - v_dot_h, 5.0);
            let kd = (vec3<f32>(1.0) - fresnel) * (1.0 - metallic);
            diffuse = diffuse + kd * albedo * radiance * n_dot_l;
            specular = specular
                + fresnel * (d * g / max(4.0 * n_dot_v * n_dot_l, 1e-4)) * 3.14159265 * radiance * n_dot_l;
            diffuse_energy = diffuse_energy + n_dot_l * light.color.w * attenuation;
        }
        if mesh.options.z > 0.5 {
            color = albedo * (0.85 + 0.15 * clamp(diffuse_energy, 0.0, 1.0));
        } else {
            color = ambient + diffuse + specular;
        }
    }
    let alpha = clamp(albedo_enc.a * mesh.target_size.w, 0.0, 1.0);
    if mesh.target_size.z > 0.5 {
        let c = clamp(color, vec3<f32>(0.0), vec3<f32>(1.0));
        return vec4<f32>(c * alpha, alpha);
    }
    return vec4<f32>(linear_to_srgb(color), alpha);
}
"#;

pub const MATERIAL_PASS_VERTEX_ENTRY: &str = "vs_main";
pub const MATERIAL_PASS_FRAGMENT_ENTRY: &str = "fs_main";

/// WGSL prelude prepended to custom @fragment fn fs_main shaders: binds MaterialPassUniforms (mp)
/// at g0b0 and input0/input1 at g1b0-1 (missing reads transparent black).
/// Outputs straight encoded sRGB RGBA8; uv (0..1) and mp.rect span full node bounds across displays
/// even when shown() crops per output.
pub const MATERIAL_PASS_PRELUDE_WGSL: &str = r#"
struct MaterialPass {
    params: array<vec4<f32>, 4>,
    target_size: vec4<f32>,
    rect: vec4<f32>,
    time: vec4<f32>,
    pointer: vec4<f32>,
    input0_size: vec4<f32>,
    input1_size: vec4<f32>,
    env: vec4<f32>,
    base_color: vec4<f32>,
    window_rect: vec4<f32>,
    window_size: vec4<f32>,
}

@group(0) @binding(0) var<uniform> mp: MaterialPass;
@group(1) @binding(0) var input0: texture_2d<f32>;
@group(1) @binding(1) var input1: texture_2d<f32>;

struct MaterialVertex {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> MaterialVertex {
    let corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
    );
    let corner = corners[index % 6u];
    let point = mix(mp.rect.xy, mp.rect.zw, corner);
    let size = max(mp.target_size.xy, vec2<f32>(1.0));
    var out: MaterialVertex;
    out.position = vec4<f32>(point.x / size.x * 2.0 - 1.0, 1.0 - point.y / size.y * 2.0, 0.0, 1.0);
    out.uv = corner;
    return out;
}

fn load_input0(p: vec2<f32>) -> vec4<f32> {
    let size = vec2<i32>(mp.input0_size.xy);
    if mp.input0_size.z < 0.5 || any(size < vec2<i32>(1)) {
        return vec4<f32>(0.0);
    }
    return textureLoad(input0, clamp(vec2<i32>(floor(p)), vec2<i32>(0), size - vec2<i32>(1)), 0);
}

fn load_input1(p: vec2<f32>) -> vec4<f32> {
    let size = vec2<i32>(mp.input1_size.xy);
    if mp.input1_size.z < 0.5 || any(size < vec2<i32>(1)) {
        return vec4<f32>(0.0);
    }
    return textureLoad(input1, clamp(vec2<i32>(floor(p)), vec2<i32>(0), size - vec2<i32>(1)), 0);
}
"#;

pub fn compile_mesh_shader() -> anyhow::Result<CompiledShader> {
    validate_and_compile_with_policy(MESH_WGSL, &ShaderPolicy::built_in())
        .context("the PBR-lite mesh shader does not validate")
}
