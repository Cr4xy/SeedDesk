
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

// Cyanotype's print: the dose a dragonfly stencil left in the coating, as the wash brings it out.
//
// The world module hands the dose in a data texture of 216 by 144 cells, eight cells to a
// texel and two to a channel, each a whole number of ten bits, 1023 being six half doses or
// more. `mp.params[0]` is how far the wash has run down the coating in logical pixels, which
// texture holds the print (0 or 1), the coating's width in logical pixels, and 1 while a print
// shows at all; 0 there, as in the bundle's own uniforms with which the desktop draws it across
// every display, draws nothing. Ahead of the front the blank coating shows through; behind it
// the dose turns blue paper to ink, cyan and at last ivory, wet for a moment where the front
// just passed.

const COLUMNS: i32 = 216;
const ROWS: i32 = 144;
const LEVEL_BASE: f32 = 1024.0;
const HALF_DOSES_A_LEVEL: f32 = 6.0 / 1023.0;
// Below this many half doses a cell shows only part of its tone.
const TOE: f32 = 0.0640812;
// How far behind the front the coating is still wet, in logical pixels.
const WET: f32 = 24.0;

const BLUE: vec3<f32> = vec3<f32>(0.0313726, 0.1607843, 0.3411765);
const INK: vec3<f32> = vec3<f32>(0.0549020, 0.4039216, 0.6196078);
const CYAN: vec3<f32> = vec3<f32>(0.3686275, 0.8392157, 0.9058824);
const IVORY: vec3<f32> = vec3<f32>(1.0, 0.9882353, 0.8980392);

// A whole number from -128 to 127 for each place, the same on every tier.
fn noise(x: i32, y: i32) -> f32 {
    let v = (u32(x) * 0x85ebca6bu) ^ (u32(y) * 0x9e3779b9u);
    let w = (v ^ (v >> 16u)) * 0x27d4eb2du;
    return f32(w >> 24u) - 128.0;
}

// The half doses one cell received.
fn cell(at: vec2<i32>, slot: f32) -> f32 {
    let c = clamp(at, vec2<i32>(0), vec2<i32>(COLUMNS - 1, ROWS - 1));
    let place = vec2<f32>(f32(c.x / 8), f32(c.y));
    var texel = load_input0(place);
    if slot > 0.5 {
        texel = load_input1(place);
    }
    let value = texel[(c.x % 8) / 2];
    let high = floor(value / LEVEL_BASE);
    let low = value - high * LEVEL_BASE;
    return select(high, low, c.x % 2 == 1) * HALF_DOSES_A_LEVEL;
}

// The half doses at `uv` of the coating, between the four nearest cells.
fn half_doses(uv: vec2<f32>, slot: f32) -> f32 {
    let q = uv * vec2<f32>(f32(COLUMNS), f32(ROWS)) - vec2<f32>(0.5);
    let low = floor(q);
    let f = q - low;
    let a = vec2<i32>(low);
    let top = mix(cell(a, slot), cell(a + vec2<i32>(1, 0), slot), f.x);
    let bottom = mix(cell(a + vec2<i32>(0, 1), slot), cell(a + vec2<i32>(1, 1), slot), f.x);
    return mix(top, bottom, f.y);
}

// The colour of coating that received this many half doses.
fn tone(half_doses: f32) -> vec3<f32> {
    let light = half_doses * half_doses;
    let t = light / (1.0 + light);
    if t < 0.25 {
        return mix(BLUE, INK, sqrt(4.0 * t));
    }
    if t < 0.55 {
        return mix(INK, CYAN, (t - 0.25) / 0.30);
    }
    return mix(CYAN, IVORY, clamp((t - 0.55) / 0.30, 0.0, 1.0));
}

@fragment
fn fs_main(in: MaterialVertex) -> @location(0) vec4<f32> {
    let state = mp.params[0];
    if state.w < 0.5 {
        return vec4<f32>(0.0);
    }
    let width = max(state.z, 1.0);
    let sheet = in.uv * vec2<f32>(width, width * 2.0 / 3.0);
    // The front meanders across the sheet.
    let u = in.uv.x;
    let crest = 7.0 * sin(u * 12.0) + 4.0 * cos(u * 26.5) + 1.6 * sin(u * 81.0)
        + noise(i32(sheet.x), 17) / 155.0;
    let behind = state.x + crest - sheet.y;
    if behind <= 0.0 {
        return vec4<f32>(0.0);
    }
    let dose = half_doses(in.uv, state.y);
    var dosed = 0.0;
    var ink = BLUE;
    if dose > 0.0 {
        let pixel = vec2<i32>(floor(mix(mp.rect.xy, mp.rect.zw, in.uv) - mp.rect.xy));
        let grain = noise(pixel.x, pixel.y) / (29.0 * 255.0);
        ink = clamp(tone(dose) + vec3<f32>(grain), vec3<f32>(0.0), vec3<f32>(1.0));
        dosed = min(dose / TOE, 1.0);
    }
    // Just behind the front the print is still soaking in under a wet sheen.
    var soaked = 1.0;
    var wet = 0.0;
    if behind < WET {
        soaked = behind / WET;
        wet = max(1.0 - abs(behind - 3.0) * 0.4, 0.0) * 0.48 + 0.24 * (1.0 - behind / WET);
    }
    let printed = dosed * soaked * (1.0 - wet);
    let alpha = printed + wet;
    if alpha <= 0.0 {
        return vec4<f32>(0.0);
    }
    return vec4<f32>((ink * printed + IVORY * wet) / alpha, alpha);
}
