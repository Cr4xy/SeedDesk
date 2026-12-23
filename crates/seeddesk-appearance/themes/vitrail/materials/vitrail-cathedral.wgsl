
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

fn sstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = clamp((x - e0) / (e1 - e0), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let strength = mp.params[0].x;
    let arch = mp.params[0].y;
    let filigree = mp.params[0].z;
    let shadow = vec3<f32>(mp.params[0].w, mp.params[1].x, mp.params[1].y);
    let gold = vec3<f32>(mp.params[1].z, mp.params[1].w, mp.params[2].x);
    let cx = abs(v.uv.x * 2.0 - 1.0);
    let cy = abs(v.uv.y * 2.0 - 1.0);
    let top_weight = 1.0 - sstep(0.0, 0.55, v.uv.y);
    let corner = (cx * cx) * (cy * cy) * (0.58 + 0.56 * top_weight);
    let edge_d = max(cx, cy);
    let perimeter = sstep(1.0 - arch * 0.45, 1.0, edge_d);
    let spandrel_lo = max(0.02, 0.55 - arch * 0.75);
    let spandrel = sstep(spandrel_lo, 1.0, corner);
    let shade = clamp(strength * clamp(0.45 * perimeter + 0.85 * spandrel, 0.0, 1.0), 0.0, 1.0);
    let rib_pos = max(0.08, 0.72 - arch * 0.65);
    let rib = (1.0 - sstep(0.0, 0.045, abs(corner - rib_pos))) * sstep(0.35, 0.85, edge_d);
    let cusp = 0.5 + 0.5 * cos(6.2831853 * (cx * 3.0 + cy * 3.0));
    let gate = clamp(strength * 6.0, 0.0, 1.0);
    let gilt = clamp(filigree * gate * (0.30 * rib + 0.06 * spandrel * cusp), 0.0, 0.16);
    let alpha = clamp(shade + gilt - shade * gilt, 0.0, 1.0);
    let premul_rgb = shadow * (shade * (1.0 - gilt)) + gold * gilt;
    let rgb = select(
        vec3<f32>(0.0),
        clamp(premul_rgb / max(alpha, 1e-6), vec3<f32>(0.0), vec3<f32>(1.0)),
        alpha > 1e-6,
    );
    return vec4<f32>(rgb, alpha);
}
