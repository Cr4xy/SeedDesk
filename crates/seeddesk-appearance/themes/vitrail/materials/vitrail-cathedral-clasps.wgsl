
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

const ZERO4: vec4<f32> = vec4<f32>(0.0, 0.0, 0.0, 0.0);

// The window's size in logical pixels.
fn window_size() -> vec2<f32> {
    return max(mp.window_size.xy, vec2<f32>(1.0));
}

// Live visible morph reach in 0..=1, falling back to (1, 1) when unset or non-positive.
fn morph_reach() -> vec2<f32> {
    let clamped = clamp(mp.window_size.zw, vec2<f32>(0.0), vec2<f32>(1.0));
    return vec2<f32>(
        select(clamped.x, 1.0, clamped.x <= 0.0),
        select(clamped.y, 1.0, clamped.y <= 0.0),
    );
}

fn window_texel(x: i32, y: i32) -> vec4<f32> {
    let texel = textureLoad(input0, vec2<i32>(x, y), 0);
    return vec4<f32>(texel.rgb * texel.a, texel.a);
}

// The window's own colour, premultiplied, masked strictly to the live morph rect [0, reach].
fn window_sample(point: vec2<f32>, reach: vec2<f32>) -> vec4<f32> {
    if mp.input0_size.z < 0.5 || any(point < vec2<f32>(0.0)) || any(point > reach) {
        return ZERO4;
    }
    let size = mp.input0_size.xy;
    let q = point * size - vec2<f32>(0.5);
    let low = floor(q);
    let f = q - low;
    let last = size - vec2<f32>(1.0);
    let a = vec2<i32>(clamp(low, vec2<f32>(0.0), last));
    let b = vec2<i32>(clamp(low + vec2<f32>(1.0), vec2<f32>(0.0), last));
    return mix(
        mix(window_texel(a.x, a.y), window_texel(b.x, a.y), f.x),
        mix(window_texel(a.x, b.y), window_texel(b.x, b.y), f.x),
        f.y,
    );
}

// Where a fragment stands in the window's frame, from its top left (0, 0) to its bottom right
// (1, 1); outside that in the margin.
fn window_point(uv: vec2<f32>) -> vec2<f32> {
    return (uv - mp.window_rect.xy) / max(mp.window_rect.zw - mp.window_rect.xy, vec2<f32>(0.000001));
}

// A premultiplied colour as the pass writes it: straight, with its opacity beside it.
fn written(c: vec4<f32>) -> vec4<f32> {
    let k = clamp(c, ZERO4, vec4<f32>(1.0));
    if k.a <= 0.0 {
        return ZERO4;
    }
    return vec4<f32>(min(k.rgb / k.a, vec3<f32>(1.0)), k.a);
}

// Premultiplied source-over compositing.
fn over(top: vec4<f32>, bottom: vec4<f32>) -> vec4<f32> {
    return top + bottom * (1.0 - top.a);
}

// Signed distance to a chamfered rectangle centred at the origin.
fn cut_box_sdf(p: vec2<f32>, half: vec2<f32>, cut: f32) -> f32 {
    let q = abs(p) - half;
    let box_d = length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0);
    let chamfer_d = (q.x + q.y + cut) * 0.70710678;
    return max(box_d, chamfer_d);
}

@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let point = window_point(v.uv);
    let reach = morph_reach();
    let win = window_sample(point, reach);
    let p = clamp(mp.time.y, 0.0, 1.0);
    let strength = 1.0 - smoothstep(0.72, 1.0, p);
    if strength <= 0.001 {
        return written(win);
    }

    let extent = window_size();
    let px = point * extent;
    let live = extent * reach;
    let inv = 1.0 - p;
    let expand = max(mp.params[3].z, 0.0) * inv * inv;
    let center = 0.5 * live;
    let half_rect = center + vec2<f32>(expand);
    let rel = px - center;
    let local = half_rect - abs(rel);

    let arm = clamp(min(half_rect.x, half_rect.y) * 0.36, 8.0, 26.0);
    let reach_px = arm + 20.0;
    if local.x > reach_px || local.y > reach_px || local.x < -20.0 || local.y < -20.0 {
        return written(win);
    }

    let thick = max(mp.params[3].x, 1.0);
    let half_gem = max(mp.params[3].y, 2.0) * 0.5;
    let glow_scale = max(mp.params[3].w, 0.0);

    let gold = mp.params[0].xyz;
    let bright_gold = mix(gold, vec3<f32>(1.0), 0.42);
    let ruby = vec3<f32>(mp.params[0].w, mp.params[1].xy);
    let sapphire = vec3<f32>(mp.params[1].zw, mp.params[2].x);
    let emerald = mp.params[2].yzw;
    let amethyst = mix(sapphire, ruby, 0.50);

    let tx = clamp(rel.x * 0.25 + 0.5, 0.0, 1.0);
    let ty = clamp(rel.y * 0.25 + 0.5, 0.0, 1.0);
    let jewel = mix(mix(ruby, sapphire, tx), mix(emerald, amethyst, tx), ty);

    let half_h = vec2<f32>(arm * 0.5, thick * 0.5);
    let half_v = vec2<f32>(thick * 0.5, arm * 0.5);
    let d_arm = min(
        cut_box_sdf(local - half_h, half_h, 1.0),
        cut_box_sdf(local - half_v, half_v, 1.0),
    );
    let arm_gd = max(d_arm - 0.8, 0.0);
    let arm_glow = clamp(
        exp(-arm_gd * arm_gd * (1.0 / 28.0))
            * (1.0 - smoothstep(10.0, 17.5, arm_gd))
            * 0.65
            * strength
            * glow_scale,
        0.0,
        1.0,
    );
    let arm_core = (1.0 - smoothstep(-0.6, 0.6, d_arm)) * strength;

    let d_gem = (abs(local.x) + abs(local.y) - half_gem) * 0.70710678;
    let gem_gd = max(d_gem - 0.8, 0.0);
    let gem_glow = clamp(
        exp(-gem_gd * gem_gd * (1.0 / 38.0))
            * (1.0 - smoothstep(9.0, 15.0, gem_gd))
            * 0.70
            * strength
            * glow_scale,
        0.0,
        1.0,
    );
    let gem_outer = 1.0 - smoothstep(-0.6, 0.6, d_gem);
    let gem_inner = 1.0 - smoothstep(-1.6, -0.4, d_gem);
    let dp = vec2<f32>(
        select(local.x, -local.x, rel.x >= 0.0),
        select(local.y, -local.y, rel.y >= 0.0),
    );
    let hi = (1.0 - smoothstep(-0.8, 0.8, dp.x)) * (1.0 - smoothstep(-0.8, 0.8, dp.y));
    let sh = smoothstep(-0.8, 0.8, dp.x) * smoothstep(-0.8, 0.8, dp.y);
    let gem_base = mix(jewel, vec3<f32>(1.0), 0.35);
    let gem_facet = mix(gem_base * (1.0 - 0.16 * sh), vec3<f32>(1.0, 0.98, 0.94), 0.28 * hi);
    let gem_rgb = mix(bright_gold, gem_facet, gem_inner);
    let gem_a = gem_outer * mix(0.9, 1.0, gem_inner) * strength;

    var out = over(vec4<f32>(gold * arm_glow, arm_glow), win);
    out = over(vec4<f32>(bright_gold * arm_core, arm_core), out);
    out = over(vec4<f32>(jewel * gem_glow, gem_glow), out);
    out = over(vec4<f32>(gem_rgb * gem_a, gem_a), out);
    return written(out);
}
