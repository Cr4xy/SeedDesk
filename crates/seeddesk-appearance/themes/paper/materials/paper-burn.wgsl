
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


const V17: vec4<f32> = vec4<f32>(17.0, 17.0, 17.0, 17.0);
const V29: vec4<f32> = vec4<f32>(29.0, 29.0, 29.0, 29.0);
const H4: vec4<f32> = vec4<f32>(0.5, 0.5, 0.5, 0.5);
const ONE4: vec4<f32> = vec4<f32>(1.0, 1.0, 1.0, 1.0);

// The remainder of whole numbers below 2^20 by `n`, four at once; `per` is 1 / `n`.
fn mod4(x: vec4<f32>, n: f32, per: f32) -> vec4<f32> {
    return x - n * floor((x + H4) * per);
}
// Gradient noise, which shows no lattice, mostly within -0.5 to 0.5. Its four corners are
// worked out side by side.
fn burn_wave(p: vec2<f32>) -> f32 {
    let i = floor(p);
    let f = p - i;
    let u = f * f * f * (f * (f * 6.0 - vec2<f32>(15.0)) + vec2<f32>(10.0));
    let j = i + vec2<f32>(1.0);
    let g = f - vec2<f32>(1.0);
    let a = mod4(vec4<f32>(i.x, j.x, i.x, j.x), 1021.0, 1.0 / 1021.0);
    let b = mod4(vec4<f32>(i.y, i.y, j.y, j.y), 1019.0, 1.0 / 1019.0);
    let m = mod4(a * a + b + V17, 1009.0, 1.0 / 1009.0);
    let q = mod4(m * m + b * 7.0 + V29, 1013.0, 1.0 / 1013.0);
    let r = mod4(q * q + m, 1021.0, 1.0 / 1021.0);
    let rise = (q * (1.0 / 506.0) - ONE4) * vec4<f32>(f.x, g.x, f.x, g.x)
        + (r * (1.0 / 510.0) - ONE4) * vec4<f32>(f.y, f.y, g.y, g.y);
    let side = mix(rise.xz, rise.yw, u.x);
    return mix(side.x, side.y, u.y);
}

// What one frame of the fire is measured by, worked out once for every pixel.
// Where it was lit, in pixels of the window.
var<private> lit_at: vec2<f32>;
// From there to the window's farthest corner.
var<private> reach: f32;
// The measure of its flames: 1 in a window of middling size.
var<private> unit: f32;
// The measure of its charred rim.
var<private> rim: f32;
// How large its edge's ragged turns are.
var<private> g: f32;
var<private> per_g: f32;
// How far ahead of the char the paper is toasted.
var<private> toast: f32;
// How far it still has to go.
var<private> front: f32;
// How wide a ring its noise is read round.
var<private> grown: f32;

fn kindle() {
    let size = window_size();
    lit_at = mp.params[3].zw * size;
    reach = max(length(max(lit_at, size - lit_at)), 1.0);
    unit = sqrt(clamp(reach / 1000.0, 0.5, 1.7));
    rim = unit * mp.params[1].z / 0.14;
    g = mp.params[1].w * unit;
    per_g = 1.0 / g;
    toast = 88.0 * mp.params[3].y * rim;
    let lead = 1.25 * toast + 8.0 * rim;
    front = (1.0 - window_progress()) * (reach + lead + 2.0 * g + 10.0 * unit) - lead;
    grown = max(front, 60.0 * unit);
}

// A point turned one way and another, so that no two octaves share axes, with `per` cells to a
// pixel.
fn burn_turn(p: vec2<f32>, per: f32, offset: f32) -> vec2<f32> {
    return vec2<f32>(p.x * 0.8 - p.y * 0.6, p.x * 0.6 + p.y * 0.8) * per + vec2<f32>(offset);
}
fn burn_twist(p: vec2<f32>, per: f32, offset: f32) -> vec2<f32> {
    return vec2<f32>(p.x * 0.28 + p.y * 0.96, p.y * 0.28 - p.x * 0.96) * per + vec2<f32>(offset);
}
// How far the fire has to go to a point, before its edge is ragged: across the sheet from where
// it was lit, or up it.
fn burn_away(p: vec2<f32>) -> f32 {
    let rising = (1.0 - clamp(p.y / window_size().y, 0.0, 1.0)) * reach;
    return mix(rising, length(p - lit_at), mp.params[2].x);
}
// How far the fire has to go, its edge in bays and headlands and its first notches.
fn burn_edge(p: vec2<f32>) -> vec2<f32> {
    let n = burn_wave(burn_twist(p, per_g * (1.0 / 4.8), 41.1)) * 2.15
        + burn_wave(burn_turn(p, per_g * (1.0 / 1.9), 7.9)) * 0.95;
    let d = burn_away(p);
    return vec2<f32>(d + n * g * min(d * per_g * 0.2, 1.0),
        burn_wave(burn_twist(p, per_g * (1.0 / 0.62), 13.3)) * 0.3 * g);
}
// Which way a point lies from where the fire was lit.
fn burn_bearing(p: vec2<f32>) -> vec2<f32> {
    let along = p - lit_at;
    return along * (1.0 / max(length(along), 1.0));
}
// Noise that travels with the edge: read round the ring the fire has grown to along `bearing`,
// one octave handing over to the next as that grows.
fn burn_riding(bearing: vec2<f32>, per_cell: f32, at: vec2<f32>) -> f32 {
    let octave = log2(max(grown * per_cell, 1.0));
    let whole = floor(octave);
    let u = bearing * exp2(whole);
    return mix(burn_wave(u + at), burn_wave(u * 2.0 + at), sstep(0.15, 0.85, octave - whole));
}
fn over(upper: vec4<f32>, back: vec4<f32>) -> vec4<f32> {
    return upper + back * (1.0 - upper.a);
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
// What the sheet itself shows at `point`, where the edge stands as `edge` has it.
fn window_effect(point: vec2<f32>, p: vec2<f32>, edge: vec2<f32>, colour: vec4<f32>) -> vec4<f32> {
    let ember = mp.params[0].xyz;
    let scorch = vec3<f32>(mp.params[0].w, mp.params[1].x, mp.params[1].y);
    let flame = mp.params[2].y;
    let shimmer = mp.params[2].w;
    let away = burn_away(p);
    // The edge stands within 3.1 grains of the even one, so a pixel far
    // from it is settled without any noise.
    if away - 3.1 * g - front > 110.0 * unit * step(0.001, flame) + 1.9 * toast
        + 20.0 * rim + 40.0 * unit {
        return colour;
    }
    if away + 3.1 * g - front < -30.0 * unit - 0.5 * g {
        return vec4<f32>(0.0);
    }
    let frays = edge.y + (burn_wave(burn_turn(p, per_g * (1.0 / 0.21), 71.7)) * 0.1
        + burn_wave(burn_twist(p, per_g * (1.0 / 0.085), 5.1)) * 0.05) * g;
    let e = edge.x + frays - front;
    if e < 0.0 {
        // Burned away: crumbs of ash that cling to the edge, its glow, and
        // the shadow of the sheet that lifts there.
        let shadow = 1.0 - sstep(0.0, 16.0 * unit, -e);
        let crumb = burn_wave(burn_turn(p, per_g * (1.0 / 0.22), 87.0))
            + 0.5 * burn_wave(burn_twist(p, per_g * (1.0 / 0.09), 23.0));
        let crumbs = sstep(0.2, 0.28, crumb + e / (52.0 * unit))
            * (1.0 - sstep(16.0 * unit, 26.0 * unit, -e)) * colour.a;
        let spill = (1.0 - sstep(0.0, 7.0 * unit, -e)) * 0.55 * colour.a;
        let behind = over(vec4<f32>(vec3<f32>(0.78, 0.26, 0.03) * spill, spill),
            vec4<f32>(0.0, 0.0, 0.0, 0.3 * shadow * shadow * colour.a));
        return over(vec4<f32>(scorch * 0.4 * crumbs, crumbs), behind);
    }
    // The sheet lifts in the heat, which draws its picture together there.
    var seen = colour;
    let lift = 1.0 - min(e / (34.0 * unit), 1.0);
    if shimmer > 0.0 && lift > 0.0 {
        let along = p - mp.params[3].zw * window_size();
        let pull = 3.0 * shimmer * unit * lift * lift / max(length(along), 1.0);
        seen = window_sample((p + along * pull) / window_size());
    }
    let alpha = seen.a;
    var own = vec3<f32>(0.0);
    if alpha > 0.0 {
        own = seen.rgb / alpha;
    }
    let light = own.r * 0.3 + own.g * 0.59 + own.b * 0.11;
    let depth = rim * (7.0 + 9.0
        * max(burn_wave(burn_twist(p, per_g * (1.0 / 0.9), 29.0)) + 0.35, 0.0));
    if toast > 0.0 {
        // Cream, ochre and brown, in blotches of uneven depth.
        let blotch = burn_wave(burn_turn(p, per_g * (1.0 / 2.3), 57.0)) * 0.9
            + burn_wave(burn_twist(p, per_g * (1.0 / 0.55), 3.0)) * 0.25;
        let x = clamp((e - depth) / (toast * max(0.75 + blotch, 0.3)), 0.0, 1.0);
        let cream = (1.0 - x) * (1.0 - x);
        own = own * (vec3<f32>(1.0) - vec3<f32>(0.07, 0.22, 0.5) * cream);
        let ochre = mix(vec3<f32>(0.7, 0.34, 0.14), vec3<f32>(0.8, 0.58, 0.3), light)
            * (0.25 + 0.75 * light);
        own = mix(own, ochre, (1.0 - sstep(0.18, 0.62, x)) * 0.8);
        let browned = scorch * vec3<f32>(2.0, 1.7, 1.4) * (0.45 + 0.55 * light);
        own = mix(own, browned, 1.0 - sstep(0.02, 0.3, x));
    }
    if shimmer > 0.0 {
        // Light along the crest of the lifted sheet.
        let crest = sstep(10.0 * unit, 20.0 * unit, e)
            * (1.0 - sstep(20.0 * unit, 34.0 * unit, e));
        own = mix(own, vec3<f32>(1.0), 0.1 * crest);
    }
    let charred = 1.0 - sstep(0.55 * depth, 1.25 * depth, e + 0.5 * frays);
    let soot = 0.28 + 0.3
        * max(burn_wave(burn_turn(p, per_g * (1.0 / 0.11), 9.0)) + 0.3, 0.0);
    own = mix(own, scorch * soot, charred);
    let pulse = burn_riding(burn_bearing(p), per_g * (1.0 / 1.1), vec2<f32>(3.0, mp.time.x * 1.5));
    if flame > 0.0 {
        // Firelight on the paper still ahead.
        let lit = (1.0 - sstep(0.0, 110.0 * unit, e)) * 0.22 * flame
            * (0.8 + 0.6 * pulse);
        own = vec3<f32>(own.r + (1.0 - own.r) * lit * 0.5 * light,
            own.g * (1.0 - 0.1 * lit), own.b * (1.0 - 0.55 * lit));
    }
    // The glowing line, uneven along the edge.
    let width = unit * (2.2 + 3.2 * clamp(0.5 + pulse, 0.0, 1.0));
    let glow = 1.0 - sstep(0.45 * width, 1.5 * width, e);
    var hot = mix(vec3<f32>(0.9, 0.25, 0.02), ember, sstep(0.35, 0.85, glow));
    hot = mix(hot, vec3<f32>(1.0, 0.86, 0.5),
        sstep(0.8, 1.0, glow) * sstep(0.45, 0.9, 0.5 + pulse));
    let shown = mix(own, hot,
        sstep(0.0, 0.45, glow) * clamp(0.85 + 0.6 * pulse, 0.5, 1.0));
    return vec4<f32>(shown * alpha, alpha);
}
// Tongues of flame standing on the edge, over `back`, at a point whose
// column runs down from `above` to `below`.
fn burn_flames(
    p: vec2<f32>, sway: f32, height: f32, above: f32, below: f32, lives: f32, back: vec4<f32>,
) -> vec4<f32> {
    // How far this point stands from the burning edge under it: straight up
    // costs little, aside costs much, past the window's sides most.
    let per_height = 1.0 / height;
    let per_unit = 1.0 / unit;
    let wide = window_size().x;
    let lean = sway * per_height * 30.0 * unit;
    let still = 4.0 * unit - front;
    let aside = vec2<f32>(-1.0 / 24.0, 1.0 / 11.0) * per_unit;
    var far = 9.0;
    var last_s = 0.0;
    var last_e = 0.0;
    var last_toll = 0.0;
    for (var k: i32 = 0; k <= 6; k += 1) {
        let r = f32(k) * (1.0 / 6.0);
        let s = mix(above, below, r * (0.4 + 0.6 * r));
        let x = p.x + lean * s;
        let toll = max(max(-x, x - wide), 0.0) * 0.2 * per_unit;
        let edge = burn_edge(vec2<f32>(x, p.y + s));
        let e = edge.x + edge.y + still;
        far = min(far, s * per_height + max(e * aside.x, e * aside.y) + toll);
        if k > 0 && ((last_e < 0.0) != (e < 0.0)) {
            // The edge runs between two looks.
            let m = last_e / (last_e - e);
            far = min(far, mix(last_s, s, m) * per_height + mix(last_toll, toll, m));
        }
        last_s = s;
        last_e = e;
        last_toll = toll;
    }
    far = far + 0.8 * above / height;
    if far >= 1.2 {
        return back;
    }
    let t = mp.time.x;
    let up = min(far, 1.0);
    let root = vec2<f32>(p.x + sway * up * 30.0 * unit, min(p.y + up * height, window_size().y));
    // Where along the edge it burns at all, how high each tongue stands
    // there, and what licks at its sides.
    let bearing = burn_bearing(root);
    let burns = sstep(-0.14, 0.2, burn_riding(bearing, per_g * (1.0 / 3.4), vec2<f32>(31.0, t * 0.5)));
    let tongue = 1.0 - 2.6
        * abs(burn_riding(bearing, per_g * (1.0 / 0.85), vec2<f32>(5.0, t * 1.3 - far * 0.5)) + 0.06);
    let swell = burn_riding(bearing, per_g * (1.0 / 2.0), vec2<f32>(83.0, t * 1.2));
    let tall = (0.15 + 0.85 * burns) * clamp(0.34 + 0.72 * tongue + 0.45 * swell, 0.14, 1.05);
    let lick = 0.6 * burn_wave(
            vec2<f32>((p.x + sway * 14.0 * unit) / (1.2 * g) + 25.0, far * 2.6 - t * 2.4))
        + 0.5 * burn_riding(bearing, per_g * (1.0 / 0.4), vec2<f32>(57.0, far * 1.2 - t * 2.0));
    let share = far / tall;
    let heat = max(1.0 - share + lick * 0.55 * min(share, 1.0), 0.0)
        * (0.25 + 0.75 * burns) * (1.0 - sstep(0.95, 1.2, far)) * lives;
    let halo = (1.0 - up) * (1.0 - up) * burns * 0.2 * lives * mp.params[2].y;
    var fire = mix(vec3<f32>(0.84, 0.24, 0.02), mp.params[0].xyz, sstep(0.1, 0.42, heat));
    fire = mix(fire, vec3<f32>(1.0, 0.83, 0.36), sstep(0.36, 0.66, heat));
    fire = mix(fire, vec3<f32>(1.0, 0.95, 0.74), sstep(0.66, 0.95, heat));
    let body = sstep(0.0, 0.2, heat) * 0.94 * sstep(0.02, 0.35, burns);
    return over(vec4<f32>(fire * body, body),
        over(vec4<f32>(vec3<f32>(1.0, 0.5, 0.12) * halo, halo), back));
}
// The flames, smoke and sparks in front of the sheet and past its top.
fn window_overlay(p: vec2<f32>, edge: vec2<f32>) -> vec4<f32> {
    let flame = mp.params[2].y;
    let smoke = mp.params[2].z;
    let ash = mp.params[3].x;
    if flame <= 0.0 && smoke <= 0.0 && ash <= 0.0 {
        return vec4<f32>(0.0);
    }
    let top = ceil(150.0 * 1.304 * max(flame, 0.4) + 24.0);
    // Born with the fire and gone with it, and nothing past the margin.
    let lives = sstep(0.02, 0.1, window_progress())
        * sstep(0.0, 0.05, 1.0 - window_progress()) * sstep(-top, 30.0 - top, p.y);
    let inside = sstep(-20.0, 10.0, p.x)
        * (1.0 - sstep(-10.0, 20.0, p.x - window_size().x));
    if lives * inside <= 0.0 {
        return vec4<f32>(0.0);
    }
    let height = 150.0 * unit * max(flame, 0.4);
    let away = burn_away(p);
    if away - 3.1 * g - front > 80.0 * unit
        || away + 3.4 * g - front < -1.9 * height {
        return vec4<f32>(0.0);
    }
    let here = edge.x + edge.y - front + 4.0 * unit;
    if here > 60.0 * unit || here < -1.9 * height {
        return vec4<f32>(0.0);
    }
    let t = mp.time.x;
    let sway = burn_wave(vec2<f32>(p.x / (5.0 * g) + 11.0, here / (3.6 * g) - t * 1.7))
        + 0.45 * burn_wave(vec2<f32>(p.x / (3.0 * g) + 61.0, here / (1.9 * g) - t * 2.4));
    var shown = vec4<f32>(0.0);
    if smoke > 0.0 {
        // Thin wisps, drawn out upward.
        let q = p + vec2<f32>(sway * 46.0, t * 105.0) * unit;
        let n = burn_wave(burn_turn(vec2<f32>(q.x, q.y * 0.42), per_g * (1.0 / 1.5), 17.0))
            + 0.4 * burn_wave(burn_twist(vec2<f32>(q.x, q.y * 0.5), per_g * (1.0 / 0.6), 47.0));
        let wisp = sstep(0.02, 0.42, n + 0.16)
            * sstep(-1.9 * height, -height, here)
            * (1.0 - sstep(-0.5 * height, -0.04 * height, here))
            * 0.22 * smoke * lives * inside;
        shown = vec4<f32>(vec3<f32>(0.4, 0.37, 0.34) * wisp, wisp);
    }
    let above = max(-p.y, 0.0);
    let below = min(1.2 * height, window_size().y - p.y);
    if flame > 0.0 && here > -1.75 * height && below > above {
        shown = burn_flames(p, sway, height, above, below, lives, shown);
    }
    if ash > 0.0 {
        // A few sparks, carried up and from side to side.
        let cell = 64.0 * unit;
        let drift = p + vec2<f32>(sin(t * 2.1 + p.y / (47.0 * unit)) * 7.0, t * 150.0) * unit;
        let c = floor(drift / cell);
        let a = window_cell(c + vec2<f32>(211.0, 211.0));
        let b = window_cell(c + vec2<f32>(401.0, 97.0));
        let off = drift - (c + vec2<f32>(0.2 + 0.6 * b, 0.2 + 0.6 * fract(a * 13.0))) * cell;
        let size = unit * (0.9 + 0.9 * b);
        let spark = (1.0 - sstep(0.4 * size, 1.3 * size, length(off * vec2<f32>(1.0, 0.45))))
            * step(1.0 - 0.5 * ash, a)
            * sstep(-1.7 * height, -0.7 * height, here)
            * (1.0 - sstep(-0.1 * height, 0.0, here)) * lives * inside;
        let sparks = mix(vec3<f32>(0.95, 0.36, 0.04), vec3<f32>(1.0, 0.8, 0.36), b);
        shown = over(vec4<f32>(sparks * spark, spark), shown);
    }
    return shown;
}

@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let point = window_point(v.uv);
    let within = all(point >= vec2<f32>(0.0)) && all(point <= vec2<f32>(1.0));
    let colour = window_sample(point);
    if window_progress() >= 1.0 {
        return written(colour);
    }
    if window_progress() <= 0.0 {
        return ZERO4;
    }
    kindle();
    let p = point * window_size();
    // Both the sheet and its flames stand within a few grains of the even edge, so a pixel far
    // from it is settled without any noise.
    let away = burn_away(p) - front;
    var edge = vec2<f32>(away + front, 0.0);
    if away < 3.1 * g + 260.0 * unit + 2.0 * toast + 20.0 * rim && away > -3.4 * g - 290.0 * unit {
        edge = burn_edge(p);
    }
    var shown = ZERO4;
    if within {
        shown = clamp(window_effect(point, p, edge, colour), ZERO4, vec4<f32>(1.0));
    }
    let fire = clamp(window_overlay(p, edge), ZERO4, vec4<f32>(1.0));
    return written(over(vec4<f32>(min(fire.rgb, vec3<f32>(fire.a)), fire.a), shown));
}
