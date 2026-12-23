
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

// Live visible morph reach in 0..=1 (`1.0` outside morphs or if zeroed).
fn morph_reach() -> vec2<f32> {
    let raw = mp.window_size.zw;
    let rx = select(1.0, clamp(raw.x, 0.0, 1.0), raw.x > 0.0);
    let ry = select(1.0, clamp(raw.y, 0.0, 1.0), raw.y > 0.0);
    return vec2<f32>(rx, ry);
}

// How far the transition stands: 0 at its far end, 1 with the window as drawn.
fn window_progress() -> f32 {
    return mp.time.y;
}

fn sstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = clamp((x - e0) / (e1 - e0), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

fn window_texel(x: i32, y: i32) -> vec4<f32> {
    let texel = textureLoad(input0, vec2<i32>(x, y), 0);
    return vec4<f32>(texel.rgb * texel.a, texel.a);
}

// The window's own colour, premultiplied, at `point` of its frame; nothing outside the live
// morph reach so margined morphs never bleed uncropped window pixels past the morph front.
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

fn over(upper: vec4<f32>, back: vec4<f32>) -> vec4<f32> {
    return upper + back * (1.0 - upper.a);
}

fn box_dist(c: vec2<f32>, w: f32, h: f32) -> f32 {
    let half = vec2<f32>(w * 0.5, h * 0.5);
    let d = abs(c - half) - half;
    return length(max(d, vec2<f32>(0.0))) + min(max(d.x, d.y), 0.0);
}

fn crt_flare(
    px: vec2<f32>,
    size: vec2<f32>,
    p: f32,
    step_at: f32,
    ring: vec3<f32>,
    base: vec4<f32>,
) -> vec4<f32> {
    let denom = max(1.0 - step_at, 0.01);
    let sy = 0.012 + 0.988 * clamp((p - step_at) / denom, 0.0, 1.0);
    let flat = 1.0 - clamp(sy * 5.0, 0.0, 1.0);
    let strength = flat * clamp(p * 8.0, 0.0, 1.0);
    if strength <= 0.001 {
        return base;
    }
    let half_h = max(1.5, size.y * 0.22 * flat);
    let glow_y = min(max(18.0, size.y * 0.32 * flat), size.y * 0.5 - half_h + 18.0);
    let dx = max(max(-px.x, px.x - size.x), 0.0);
    let dy_abs = abs(px.y - size.y * 0.5);
    let dy = max(dy_abs - half_h, 0.0);
    let d = length(vec2<f32>(dx * (1.0 / 18.0), dy / max(glow_y, 1.0)));
    let halo_t = clamp(1.0 - d, 0.0, 1.0);
    let glow_a = 0.8 * strength * halo_t * halo_t * halo_t;
    let cx = clamp(dx, 0.0, 1.0);
    let core_x = 1.0 - cx * cx * (3.0 - 2.0 * cx);
    let core_y = 1.0 - sstep(max(half_h - 1.0, 0.0), half_h + 0.5, dy_abs);
    let core_a = strength * core_x * core_y;
    let core_rgb = mix(ring, vec3<f32>(1.0), 0.6);
    let with_glow = over(vec4<f32>(ring * glow_a, glow_a), base);
    return over(vec4<f32>(core_rgb * core_a, core_a), with_glow);
}

fn corner_brackets(
    px: vec2<f32>,
    vis: vec2<f32>,
    p: f32,
    ring: vec3<f32>,
    base: vec4<f32>,
) -> vec4<f32> {
    let settle = clamp(1.0 - p, 0.0, 1.0);
    let strength = clamp(settle * 4.0, 0.0, 1.0);
    if strength <= 0.001 {
        return base;
    }
    let outset = settle * 16.0;
    let bsize = vis + vec2<f32>(outset * 2.0);
    let arm = clamp(min(bsize.x, bsize.y) * 0.2, 6.0, 28.0);
    let q = abs(px - vis * 0.5);
    let c = bsize * 0.5 - q;
    let d = min(box_dist(c, arm, 2.5), box_dist(c, 2.5, arm));
    let glow_d = max(d - 1.0, 0.0);
    let glow_t = clamp(1.0 - glow_d * 0.1, 0.0, 1.0);
    let glow_a = 0.7 * strength * glow_t * glow_t * glow_t;
    let ct = clamp(d + 0.5, 0.0, 1.0);
    let core_a = strength * (1.0 - ct * ct * (3.0 - 2.0 * ct));
    let core_rgb = mix(ring, vec3<f32>(1.0), 0.45);
    let with_glow = over(vec4<f32>(ring * glow_a, glow_a), base);
    return over(vec4<f32>(core_rgb * core_a, core_a), with_glow);
}

fn window_effect(point: vec2<f32>, reach: vec2<f32>, colour: vec4<f32>) -> vec4<f32> {
    let tint = mp.params[0].xyz;
    let bands = mp.params[0].w;
    let strength = mp.params[1].x;
    let edge = mp.params[1].y;
    let mode = mp.params[1].z;
    let size = window_size();
    let vis = size * reach;
    let extent = max(vis.y, 1.0);
    let p = window_progress();
    let py = point.y * size.y;
    let behind = p * (extent + edge) - py;
    var base = ZERO4;
    if behind > 0.0 && colour.a > 0.0 {
        let settle = 1.0 - p;
        let band = abs(fract(py / bands) * 2.0 - 1.0);
        let k = strength * settle;
        let lit = select(0.0, 1.0 - behind / edge, behind < edge);
        let side = min(point.x * size.x, vis.x - point.x * size.x);
        let fringe = select(0.0, (1.0 - max(side, 0.0) / 6.0) * settle, side < 6.0);
        let keep = 1.0 - k * band * 0.7;
        let glow = k * 0.35 + lit * 0.9 + fringe * 0.6;
        base = vec4<f32>(colour.rgb * keep + tint * colour.a * glow, colour.a);
    }
    if mode > 1.5 {
        return corner_brackets(point * size, vis, p, mp.params[2].xyz, base);
    } else if mode > 0.5 {
        return crt_flare(point * size, size, p, mp.params[1].w, mp.params[2].xyz, base);
    }
    return base;
}

@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let point = window_point(v.uv);
    let reach = morph_reach();
    return written(window_effect(point, reach, window_sample(point, reach)));
}
