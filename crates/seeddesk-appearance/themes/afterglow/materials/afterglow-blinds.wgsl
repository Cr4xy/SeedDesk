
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

// How far the transition stands: 0 at its far end, 1 with the window as drawn.
fn window_progress() -> f32 {
    return mp.time.y;
}

// An exact remainder of whole numbers below 2^20.
fn sd_mod(x: f32, y: f32) -> f32 {
    return x - y * floor((x + 0.5) / y);
}

fn sstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = clamp((x - e0) / (e1 - e0), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

fn window_texel(x: i32, y: i32) -> vec4<f32> {
    let texel = textureLoad(input0, vec2<i32>(x, y), 0);
    return vec4<f32>(texel.rgb * texel.a, texel.a);
}

// The window's own colour, premultiplied, at `point` of its frame; nothing outside it.
fn window_sample(point: vec2<f32>) -> vec4<f32> {
    if mp.input0_size.z < 0.5 || any(point < vec2<f32>(0.0)) || any(point > vec2<f32>(1.0)) {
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

// A value from 0 to 1 for a cell of a grid, by whole-number arithmetic.
fn window_cell(cell: vec2<f32>) -> f32 {
    var a = sd_mod(cell.x, 1021.0);
    var b = sd_mod(cell.y, 1019.0);
    a = sd_mod(a * a + b + 17.0, 1009.0);
    b = sd_mod(b * b + a + 29.0, 1013.0);
    var v = sd_mod(a * b, 1021.0);
    v = sd_mod(v * v + a + b, 1019.0);
    v = sd_mod(v * v, 1009.0);
    return v / 1008.0;
}

fn window_effect(point: vec2<f32>, colour: vec4<f32>) -> vec4<f32> {
    let height = mp.params[0].x;
    let spread = mp.params[0].y;
    let glow = vec3<f32>(mp.params[0].z, mp.params[0].w, mp.params[1].x);
    let fringe = mp.params[1].y;
    let row = floor(point.y * window_size().y / height);
    let delay = window_cell(vec2<f32>(row, 7.0)) * spread;
    let own = clamp((window_progress() - delay) / (1.0 - spread), 0.0, 1.0);
    let half_width = own * 0.5;
    let from_middle = abs(point.x - 0.5);
    if from_middle > half_width {
        return vec4<f32>(0.0);
    }
    let rim = (half_width - from_middle) * window_size().x;
    if own >= 1.0 || rim >= fringe {
        return colour;
    }
    let lit = 1.0 - rim / fringe;
    return vec4<f32>(mix(colour.rgb, glow * colour.a, lit), colour.a);
}

@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let point = window_point(v.uv);
    return written(window_effect(point, window_sample(point)));
}
