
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

// The rolled sheet lying along the wipe's front, `ahead` px past it toward the still hidden side
// and `across` px along it: a cylinder 6 px thick at rest growing to 22 px at the far end, 2 px
// past either side, shaded `shade` at its rims to `light` at its middle, with a soft shadow
// (moved 3 px toward the hidden side, faded over 8 px) cast by its hidden half. Drawn over the
// uncovered window only when `mp.params[3].w` asks for it.
fn rolled(colour: vec4<f32>, ahead: f32, across: f32, span: f32) -> vec4<f32> {
    let progress = window_progress();
    if mp.params[3].w < 0.5 || progress >= 1.0 {
        return colour;
    }
    let radius = 3.0 + 8.0 * (1.0 - progress);
    let past = max(max(-2.0 - across, across - span - 2.0), 0.0);
    let reach = max(max(3.0 - ahead, ahead - radius - 3.0), 0.0);
    let dusk = mp.params[2].w * exp(-0.0703125 * (reach * reach + past * past));
    let sheet = vec4<f32>(mix(mp.params[2].xyz, mp.params[3].xyz, abs(ahead) / radius), 1.0);
    let inside = past <= 0.0 && abs(ahead) <= radius;
    var out = colour;
    if inside {
        out = sheet;
    }
    if !inside || ahead < 0.0 {
        out = out * (1.0 - dusk) + vec4<f32>(0.0, 0.0, 0.0, dusk);
    }
    return out;
}

fn window_effect(point: vec2<f32>, colour: vec4<f32>) -> vec4<f32> {
    let direction = mp.params[0].x;
    let edge = mp.params[0].yzw;
    let glow = mp.params[1].x;
    let width = mp.params[1].y;
    let shade = mp.params[1].z;
    let size = window_size();
    var along = point.y;
    var extent = size.y;
    var across = point.x * size.x;
    var span = size.x;
    if direction > 1.5 {
        extent = size.x;
        across = point.y * size.y;
        span = size.y;
        along = point.x;
        if direction > 2.5 {
            along = 1.0 - point.x;
        }
    } else if direction > 0.5 {
        along = 1.0 - point.y;
    }
    let behind = (window_progress() - along) * extent;
    var out = colour;
    if behind < 0.0 {
        out = ZERO4;
    } else if behind < width {
        let t = behind / width;
        let own = colour.rgb * (1.0 - shade * (1.0 - t));
        let lit = glow * (1.0 - t) * (1.0 - t);
        out = vec4<f32>(mix(own, edge * colour.a, lit), colour.a);
    }
    return rolled(out, -behind, across, span);
}

@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let point = window_point(v.uv);
    return written(window_effect(point, window_sample(point)));
}
