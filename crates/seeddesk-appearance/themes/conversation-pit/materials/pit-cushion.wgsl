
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

// Conversation Pit's landing cushion: as an arriving window settles, a soft shadow spreads under
// its bottom edge and three warm puffs drift out from each bottom corner, then everything fades
// as it comes to rest. Opening, returning from the bar, maximising and restoring all land.
//
// params[0].xyz: the shell panel colour the puffs are lightened from (encoded sRGB).
// params[1].x: the transition's travel in seconds; params[1].y: how long a morph holds first,
// which the shell keeps current through `hold_uniform` while the window's program is slow to
// draw it at its new size.

const ZERO4: vec4<f32> = vec4<f32>(0.0, 0.0, 0.0, 0.0);
const PUFFS: i32 = 3;
// How far a glow reaches past the shadow: its spread and blur.
const GLOW_SPREAD: f32 = 2.0;
const GLOW_BLUR: f32 = 14.0;

// The window's size in logical pixels.
fn window_size() -> vec2<f32> {
    return max(mp.window_size.xy, vec2<f32>(1.0));
}

// The share of the frame a morph shows so far, from its top left; all of it outside morphs.
fn visible_reach() -> vec2<f32> {
    let reach = clamp(mp.window_size.zw, vec2<f32>(0.0), vec2<f32>(1.0));
    return select(reach, vec2<f32>(1.0), reach <= vec2<f32>(0.0));
}

// How hard the window lands, from 0 to 1. Rises once 45% of the travel has passed, peaks at 75%
// and is gone at its end; nothing while a morph holds or before the transition has begun. Keyed
// on the effect's clock rather than the eased progress, which overshoots and runs backwards while
// a morph holds.
fn landing() -> f32 {
    if mp.time.y <= 0.0 {
        return 0.0;
    }
    let fraction = (mp.time.x - mp.params[1].y) / max(mp.params[1].x, 0.001);
    let touch = clamp((fraction - 0.45) / 0.3, 0.0, 1.0);
    let rest = clamp((fraction - 0.75) / 0.25, 0.0, 1.0);
    return touch * (1.0 - rest);
}

fn window_texel(x: i32, y: i32) -> vec4<f32> {
    let texel = textureLoad(input0, vec2<i32>(x, y), 0);
    return vec4<f32>(texel.rgb * texel.a, texel.a);
}

// The window's own colour, premultiplied, at `point` of its frame; nothing outside it or past
// the reach a morph shows, so no uncropped window shows in the margin past the morph front.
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

fn sstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = clamp((x - e0) / (e1 - e0), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

// Signed distance from `p` to a box of `half` size round `centre` with corners of `radius`.
fn rounded_box(p: vec2<f32>, centre: vec2<f32>, half: vec2<f32>, radius: f32) -> f32 {
    let q = abs(p - centre) - half + vec2<f32>(radius);
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - radius;
}

// `src` (premultiplied) laid over `dst`.
fn over(dst: vec4<f32>, src: vec4<f32>) -> vec4<f32> {
    return src + dst * (1.0 - src.a);
}

fn cushion(pixel: vec2<f32>, window: vec4<f32>, impact: f32, reach: vec2<f32>) -> vec4<f32> {
    let size = window_size();
    // The margin the pass leaves past the frame, in logical pixels.
    let per_uv = size / max(mp.window_rect.zw - mp.window_rect.xy, vec2<f32>(0.000001));
    let room_left = mp.window_rect.x * per_uv.x;
    let room_right = size.x + (1.0 - mp.window_rect.z) * per_uv.x;
    let right = reach.x * size.x;
    let bottom = reach.y * size.y;
    let middle = right * 0.5;

    // The shadow spreads under the bottom edge, held inside the margin with its glow.
    let depth = 6.0 + 8.0 * impact;
    let reach_out = GLOW_SPREAD + GLOW_BLUR;
    let spread = max(
        min(right * (0.42 + 0.14 * impact), min(middle + room_left, room_right - middle) - reach_out),
        depth * 0.5,
    );
    let centre = vec2<f32>(middle, bottom);
    let half = vec2<f32>(spread, depth * 0.5);
    let glow = rounded_box(pixel, centre + vec2<f32>(0.0, 2.0), half + vec2<f32>(GLOW_SPREAD), depth * 0.5 + GLOW_SPREAD);
    let glow_alpha = floor(60.0 * impact) / 255.0 * (1.0 - sstep(-GLOW_BLUR, GLOW_BLUR, glow));
    var c = over(window, vec4<f32>(0.0, 0.0, 0.0, glow_alpha));
    let fill = rounded_box(pixel, centre, half, depth * 0.5);
    let fill_alpha = floor(70.0 * impact) / 255.0 * clamp(0.5 - fill, 0.0, 1.0);
    c = over(c, vec4<f32>(0.0, 0.0, 0.0, fill_alpha));

    // Puffs, a quarter of the way from the panel colour to white, blown out from each corner.
    let puff = mix(mp.params[0].xyz, vec3<f32>(1.0), 0.25);
    let puff_alpha = round(255.0 * 0.75 * impact) / 255.0;
    let out = 1.0 - impact;
    for (var side = 0; side < 2; side = side + 1) {
        let away = f32(side) * 2.0 - 1.0;
        let edge = select(0.0, right, side == 1);
        for (var index = 0; index < PUFFS; index = index + 1) {
            let i = f32(index);
            let x = edge + away * (10.0 + 22.0 * out * (1.0 + i * 0.6));
            let y = bottom - 4.0 - out * 10.0 * (i + 1.0) * 0.7;
            let radius = (5.0 + 3.0 * i) * 0.5;
            let cover = clamp(radius - length(pixel - vec2<f32>(x, y)) + 0.5, 0.0, 1.0);
            let a = puff_alpha * cover;
            c = over(c, vec4<f32>(puff * a, a));
        }
    }
    return c;
}

@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let point = window_point(v.uv);
    let reach = visible_reach();
    let window = window_sample(point, reach);
    let impact = landing();
    if impact <= 0.02 {
        return written(window);
    }
    return written(cushion(point * window_size(), window, impact, reach));
}
