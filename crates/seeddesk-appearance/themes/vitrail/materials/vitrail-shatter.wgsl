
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

// The remainder of whole numbers below 2^20 by `n`, four at once; `per` is 1 / `n`.
fn mod4(x: vec4<f32>, n: f32, per: f32) -> vec4<f32> {
    return x - n * floor((x + vec4<f32>(0.5)) * per);
}

// Values from 0 to 1 for four cells of a grid, by whole-number arithmetic.
fn window_cells(x: vec4<f32>, y: vec4<f32>) -> vec4<f32> {
    let a = mod4(x, 1021.0, 1.0 / 1021.0);
    let b = mod4(y, 1019.0, 1.0 / 1019.0);
    let c = mod4(a * a + b + vec4<f32>(17.0), 1009.0, 1.0 / 1009.0);
    let d = mod4(b * b + c + vec4<f32>(29.0), 1013.0, 1.0 / 1013.0);
    let e = mod4(c * d, 1021.0, 1.0 / 1021.0);
    let f = mod4(e * e + c + d, 1019.0, 1.0 / 1019.0);
    return mod4(f * f, 1009.0, 1.0 / 1009.0) * (1.0 / 1008.0);
}

// The window's size in logical pixels, and what the front is measured by, worked out once for
// every pixel.
var<private> extent: vec2<f32>;
var<private> lit_at: vec2<f32>;
var<private> per_reach: f32;
var<private> gold: vec3<f32>;
var<private> jewels: array<vec3<f32>, 5>;

fn prepare() {
    extent = window_size();
    // Broken from where the person pressed, or from its middle.
    let origin = mp.params[3].zw;
    lit_at = select(origin, vec2<f32>(0.5, 0.5), origin.x <= 0.0 && origin.y <= 0.0) * extent;
    per_reach = 1.0 / max(length(max(lit_at, extent - lit_at)), 1.0);
    let sapphire = mp.params[0].xyz;
    let ruby = vec3<f32>(mp.params[0].w, mp.params[1].xy);
    gold = vec3<f32>(mp.params[1].zw, mp.params[2].x);
    jewels = array<vec3<f32>, 5>(
        sapphire, mix(sapphire, ruby, 0.52), mix(sapphire, gold, 0.48), ruby, gold,
    );
}

// How late a point is reached by the front: rising up the window, or a ring.
fn prism_base(point: vec2<f32>, pixel: vec2<f32>) -> f32 {
    let spread = mp.params[3].y;
    let rising = 1.0 - clamp(point.y, 0.0, 1.0);
    if spread <= 0.0 {
        return rising;
    }
    return mix(rising, length(pixel - lit_at) * per_reach, spread);
}

// A smooth step from `start` on, `per` being 1 over how far it takes.
fn ease(start: f32, per: f32, x: f32) -> f32 {
    let t = clamp((x - start) * per, 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

// The glass a chance from 0 to 1 picks: sapphire, amethyst, emerald, ruby or gold.
fn prism_jewel(chance: f32) -> vec3<f32> {
    let pick = floor(chance * 5.0);
    return jewels[select(i32(pick), 0, pick > 4.5)];
}

fn prism_cell_order(cell: vec2<f32>, shard: f32, ch: f32) -> f32 {
    let cell_px = (cell + vec2<f32>(0.5, 0.5)) * shard;
    let cell_uv = clamp(cell_px / extent, vec2<f32>(0.0), vec2<f32>(1.0));
    return clamp(prism_base(cell_uv, cell_px) * 0.58 + ch * 0.42, 0.0, 1.0);
}

// What the shards show at `point`.
fn window_effect(point: vec2<f32>) -> vec4<f32> {
    let progress = mp.time.y;
    let shard = max(mp.params[2].y, 1.0);
    let dispersion = mp.params[2].z;
    let lead = max(mp.params[2].w, 1.0);
    let per_lead = 1.0 / lead;
    let glint = mp.params[3].x;
    let g = point * extent / shard;
    let base_cell = floor(g);
    var d1 = 10000.0;
    var d2 = 10000.0;
    var cell1 = base_cell;
    var cell2 = base_cell;
    var off1 = vec2<f32>(0.0);
    for (var oy = -1; oy <= 1; oy++) {
        let y = base_cell.y + f32(oy);
        // The middle of each of three shards side by side.
        let x = vec4<f32>(base_cell.x - 1.0, base_cell.x, base_cell.x + 1.0, 0.0);
        let hx = window_cells(x + vec4<f32>(13.0), vec4<f32>(y + 7.0));
        let hy = window_cells(x + vec4<f32>(41.0), vec4<f32>(y + 29.0));
        let dx = vec4<f32>(g.x - 0.18) - x - 0.64 * hx;
        let dy = vec4<f32>(g.y - y - 0.18) - 0.64 * hy;
        let away = dx * dx + dy * dy;
        for (var ox = 0; ox <= 2; ox++) {
            let dist = away[ox];
            if dist < d1 {
                d2 = d1;
                cell2 = cell1;
                d1 = dist;
                cell1 = vec2<f32>(x[ox], y);
                off1 = vec2<f32>(dx[ox], dy[ox]);
            } else if dist < d2 {
                d2 = dist;
                cell2 = vec2<f32>(x[ox], y);
            }
        }
    }
    let edge_px = (sqrt(d2) - sqrt(d1)) * shard * 0.5;
    let interior = ease(0.0, per_lead * (1.0 / 0.75), edge_px);
    let chances = window_cells(
        vec4<f32>(cell1.x, cell1.x, cell2.x, 0.0) + vec4<f32>(71.0, 107.0, 71.0, 0.0),
        vec4<f32>(cell1.y, cell1.y, cell2.y, 0.0) + vec4<f32>(19.0, 53.0, 19.0, 0.0),
    );
    let ch1 = chances.x;
    let ch2_a = chances.y;
    let ch1_b = chances.z;
    let order1 = prism_cell_order(cell1, shard, ch1);
    let order2 = prism_cell_order(cell2, shard, ch1_b);
    let order = mix(0.5 * (order1 + order2), order1, interior);
    let band = 0.28;
    let raw = (progress * (1.0 + band) - order) * (1.0 / band);
    if raw <= 0.0 {
        return vec4<f32>(0.0);
    }
    let formed = clamp(raw, 0.0, 1.0);
    let presence = ease(0.0, 1.0 / 0.22, formed);
    let settle_cap = 1.0 - ease(0.88, 1.0 / 0.12, progress);
    let local_fx = (1.0 - ease(0.32, 1.0 / 0.68, formed)) * settle_cap;
    let veil_fx = (1.0 - progress) * settle_cap * 0.58;
    let crystal = clamp(max(local_fx, veil_fx), 0.0, 1.0);
    let tilt = vec2<f32>(ch1 - 0.5, ch2_a - 0.5);
    let tlen = max(length(tilt), 0.001);
    let dir = tilt / tlen;
    var own = vec3<f32>(0.0);
    var alpha = 0.0;
    if dispersion > 0.0 && crystal * interior > 0.001 {
        let shift = dir * (dispersion * crystal * interior) / extent;
        let sr = window_sample(point + shift * 1.15);
        let sg = window_sample(point + shift * 0.25);
        let sb = window_sample(point - shift * 0.95);
        alpha = max(sg.a, 0.5 * (sr.a + sb.a));
        own = vec3<f32>(
            sr.r / max(sr.a, 0.000001),
            sg.g / max(sg.a, 0.000001),
            sb.b / max(sb.a, 0.000001),
        );
    } else {
        let colour = window_sample(point);
        alpha = colour.a;
        own = colour.rgb / max(alpha, 0.000001);
    }
    let jewel1 = prism_jewel(ch1);
    let jewel2 = prism_jewel(ch1_b);
    let jewel = mix(0.5 * (jewel1 + jewel2), jewel1, interior);
    let facet = mix(0.84, 0.68 + 0.32 * clamp(0.5 + 0.75 * dot(off1, dir), 0.0, 1.0), interior);
    var tinted = mix(own, jewel * facet, crystal * 0.62);
    let bevel = exp(-abs(edge_px - lead * 1.35) * per_lead * (1.0 / 0.85));
    let tw = 0.55 + 0.45 * sin(mp.time.x * 8.0 + vec2<f32>(ch1, ch1_b) * 31.4159);
    let twinkle = mix(0.5 * (tw.x + tw.y), tw.x, interior);
    let sheen = mix(gold, vec3<f32>(1.0, 0.98, 0.92), 0.45);
    tinted = mix(tinted, sheen, clamp(bevel * crystal * (0.42 + 0.58 * glint) * twinkle, 0.0, 0.85));
    let came = (1.0 - ease(lead * 0.45, per_lead * (1.0 / 0.7), edge_px)) * ease(0.0, 1.0 / 0.16, crystal);
    let ridge = 1.0 - ease(0.0, per_lead * (1.0 / 0.42), edge_px);
    let lead_col = mix(vec3<f32>(0.04, 0.03, 0.07), gold * 0.38, ridge);
    let shown = mix(tinted, lead_col, came);
    let out_a = clamp(alpha * presence, 0.0, 1.0);
    return vec4<f32>(clamp(shown, vec3<f32>(0.0), vec3<f32>(1.0)) * out_a, out_a);
}

// The splinters flying past the window's edges.
fn window_overlay(point: vec2<f32>) -> vec4<f32> {
    let glint = mp.params[3].x;
    if glint <= 0.0 {
        return ZERO4;
    }
    let progress = mp.time.y;
    let pixel = point * extent;
    let side = ceil(20.0 * glint);
    let top_m = ceil(28.0 * glint + 8.0);
    if pixel.x < -side || pixel.x > extent.x + side
        || pixel.y < -top_m || pixel.y > extent.y + side {
        return vec4<f32>(0.0);
    }
    let env = sin(progress * 3.14159265) * glint;
    let out_x = max(max(-pixel.x, pixel.x - extent.x), 0.0);
    let out_top = max(-pixel.y, 0.0);
    let out_bot = max(pixel.y - extent.y, 0.0);
    // Fading toward the margin's ends.
    let start = vec3<f32>(side * 0.5, top_m * 0.55, side * 0.5);
    let gone = clamp((vec3<f32>(out_x, out_top, out_bot) - start)
        / (vec3<f32>(side, top_m, side) - start), vec3<f32>(0.0), vec3<f32>(1.0));
    let left = vec3<f32>(1.0) - gone * gone * (3.0 - 2.0 * gone);
    let m_fade = left.x * left.y * left.z;
    let clamped_px = clamp(pixel, vec2<f32>(0.0), extent);
    let clamped_uv = clamped_px / extent;
    let base_w = prism_base(clamped_uv, clamped_px);
    let front = progress * 1.28;
    let near_front = 1.0 - ease(0.08, 1.0 / 0.34, abs(base_w - front * 0.78));
    let near = min(abs(pixel), abs(pixel - extent));
    let rim = 1.0 - ease(0.0, 1.0 / 26.0, min(near.x, near.y));
    let activity = clamp(max(near_front, rim * 0.85), 0.0, 1.0) * env * m_fade;
    if activity <= 0.002 {
        return vec4<f32>(0.0);
    }
    let drift = pixel + vec2<f32>(
        sin(mp.time.x * 2.2 + pixel.y * 0.04) * 5.0,
        mp.time.x * 38.0 + (1.0 - progress) * 26.0
    );
    let c = floor(drift * (1.0 / 22.0));
    let chances = window_cells(
        c.xxxx + vec4<f32>(311.0, 509.0, 0.0, 0.0),
        c.yyyy + vec4<f32>(173.0, 227.0, 0.0, 0.0),
    );
    let h = chances.x;
    let h2 = chances.y;
    let thresh = 1.0 - 0.55 * glint;
    let active_cell = ease(thresh - 0.06, 1.0 / 0.12, h);
    let centre = (c + vec2<f32>(0.25 + 0.50 * h2, 0.25 + 0.50 * fract(h * 19.0))) * 22.0;
    let d = abs(drift - centre);
    let diamond = d.x * 1.15 + d.y * 0.95;
    let rad = 2.0 + 2.0 * fract(h * 11.0);
    let shard_a = (1.0 - ease(rad - 0.9, 1.0 / 1.8, diamond)) * active_cell * activity;
    let core = 1.0 - sstep(0.0, rad * 0.48, diamond);
    let jewel = prism_jewel(h2);
    let col = mix(jewel, mix(gold, vec3<f32>(1.0, 0.99, 0.95), 0.65), core * 0.85);
    let a = clamp(shard_a * 0.95, 0.0, 1.0);
    return vec4<f32>(col * a, a);
}

@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let point = window_point(v.uv);
    if mp.time.y >= 1.0 {
        return written(window_sample(point));
    }
    if mp.time.y <= 0.0 {
        return ZERO4;
    }
    prepare();
    var shown = ZERO4;
    if all(point >= vec2<f32>(0.0)) && all(point <= vec2<f32>(1.0)) {
        shown = clamp(window_effect(point), ZERO4, vec4<f32>(1.0));
    }
    let flying = clamp(window_overlay(point), ZERO4, vec4<f32>(1.0));
    let front = vec4<f32>(min(flying.rgb, vec3<f32>(flying.a)), flying.a);
    return written(front + shown * (1.0 - front.a));
}
