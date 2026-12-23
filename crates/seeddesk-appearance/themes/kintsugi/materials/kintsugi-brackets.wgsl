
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

// Live visible morph reach in [0, 1] along each axis; defaults to (1, 1) outside morphs.
fn morph_reach() -> vec2<f32> {
    let raw = mp.window_size.zw;
    let rx = select(clamp(raw.x, 0.0, 1.0), 1.0, raw.x <= 0.0);
    let ry = select(clamp(raw.y, 0.0, 1.0), 1.0, raw.y <= 0.0);
    return vec2<f32>(rx, ry);
}

// How far the transition stands: 0 at its far end, 1 with the window as drawn.
fn window_progress() -> f32 {
    return mp.time.y;
}

fn window_texel(x: i32, y: i32) -> vec4<f32> {
    let texel = textureLoad(input0, vec2<i32>(x, y), 0);
    return vec4<f32>(texel.rgb * texel.a, texel.a);
}

// The window's own colour, premultiplied, at `point` of its frame; masked past `reach` so no
// uncropped window pixels bleed into the margin ahead of a staggered morph front.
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

// Signed distance to the axis-aligned box [0, ext.x] x [0, ext.y].
fn sd_box(p: vec2<f32>, ext: vec2<f32>) -> f32 {
    let half = ext * 0.5;
    let d = abs(p - half) - half;
    return length(max(d, vec2<f32>(0.0))) + min(max(d.x, d.y), 0.0);
}

// Composites four glowing warm-gold corner brackets over `base` around [0, 0]..live.
fn brackets_over(pixel: vec2<f32>, live: vec2<f32>, base: vec4<f32>) -> vec4<f32> {
    let p = clamp(window_progress(), 0.0, 1.0);
    let strength = clamp((1.0 - p) * 5.0, 0.0, 1.0);
    if strength <= 0.001 {
        return base;
    }
    let ring = mp.params[0].xyz;
    let max_grow = mp.params[0].w;
    let thick = max(mp.params[1].x, 0.5);
    let glow_alpha = mp.params[1].y;
    let glow_radius = max(mp.params[1].z, 1.0);
    let grow = (1.0 - p) * max_grow;
    let half_ext = live * 0.5 + vec2<f32>(grow, grow);
    let rect_min_side = min(half_ext.x, half_ext.y) * 2.0;
    let arm = min(clamp(rect_min_side * 0.2, 6.0, 28.0), min(half_ext.x, half_ext.y));
    let c = half_ext - abs(pixel - live * 0.5);
    let d = min(
        sd_box(c, vec2<f32>(arm, thick)),
        sd_box(c, vec2<f32>(thick, arm)),
    );
    let core_a = clamp(0.5 - d, 0.0, 1.0) * strength;
    let g = max(d - 1.0, 0.0);
    let fall = 1.0 - clamp(g / glow_radius, 0.0, 1.0);
    let glow_a = glow_alpha * strength * fall * fall;
    if core_a <= 0.0 && glow_a <= 0.0 {
        return base;
    }
    let core_rgb = mix(ring, vec3<f32>(1.0), 0.45);
    let core_pm = vec4<f32>(core_rgb * core_a, core_a);
    let glow_pm = vec4<f32>(ring * glow_a, glow_a);
    let br = core_pm + glow_pm * (1.0 - core_a);
    return br + base * (1.0 - br.a);
}

@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let point = window_point(v.uv);
    let size = window_size();
    let reach = morph_reach();
    let base = window_sample(point, reach);
    return written(brackets_over(point * size, size * reach, base));
}
