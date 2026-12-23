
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

// Lodestone's smoky glass and the iron filings lying in it along the field of
// the windows' magnets. The world module hands the poles over in `input0`, one
// row of eight `[north_x, north_y, south_x, south_y]` texels per display, in
// that display's logical pixels.
//
// mp.params[0]: logical width, logical height, device pixels per logical
//               pixel, dipole count + 16 * row (written by the module; all 0 on
//               the desktop's own pass, which leaves the glass bare).
// mp.params[1]: glass sRGB, filing pitch in logical pixels.
// mp.params[2]: iron sRGB, pole softening (core squared).
// mp.params[3]: filament sRGB, field gain.

const ROW_STRIDE: f32 = 16.0;

// A fixed-shift integer hash: the same bits on every tier.
fn filing_hash(cx: u32, cy: u32) -> u32 {
    var h = cx * 374761393u + cy * 668265263u + 1442695041u;
    h = (h ^ (h >> 16u)) * 0x45d9f3bu;
    h = (h ^ (h >> 16u)) * 0x45d9f3bu;
    return h ^ (h >> 16u);
}

// The softened field of every dipole at `p`, before the gain: the north pole
// pushes, the south pole pulls, so coincident opposite poles cancel exactly.
fn field_at(p: vec2<f32>, row: f32, count: i32, softening: f32) -> vec2<f32> {
    var sum = vec2<f32>(0.0, 0.0);
    for (var i: i32 = 0; i < 8; i += 1) {
        if i >= count {
            break;
        }
        let d = load_input0(vec2<f32>(f32(i) + 0.5, row + 0.5));
        let rn = p - d.xy;
        let qn = inverseSqrt(dot(rn, rn) + softening);
        let rs = p - d.zw;
        let qs = inverseSqrt(dot(rs, rs) + softening);
        sum += rn * (qn * qn * qn) - rs * (qs * qs * qs);
    }
    return sum;
}

@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let glass = mp.params[1].xyz;
    let iron = mp.params[2].xyz;
    // A missing texture, or one without this display's row, leaves the glass
    // bare rather than showing another display's poles. Every comparison is
    // written so that NaN fails it.
    let packed = mp.params[0].w;
    let row = floor((packed + 0.5) / ROW_STRIDE);
    let poles_given = mp.input0_size.z >= 0.5 && mp.input0_size.x >= 1.0;
    if !poles_given || !(row >= 0.0 && row < mp.input0_size.y) {
        return vec4<f32>(glass, 1.0);
    }
    let count = min(i32(packed - row * ROW_STRIDE + 0.5), i32(mp.input0_size.x));
    if count <= 0 {
        return vec4<f32>(glass, 1.0);
    }
    let size = max(mp.params[0].xy, vec2<f32>(1.0));
    let scale = max(mp.params[0].z, 0.25);
    let pitch = max(mp.params[1].w, 1.0);
    let softening = max(mp.params[2].w, 1.0);
    let gain = mp.params[3].w;
    let local = clamp(v.uv, vec2<f32>(0.0), vec2<f32>(1.0)) * size;

    // The field is smooth over a filing's length, so it is sampled once here
    // and every filing near this pixel lies along it.
    let field = field_at(local, row, count, softening) * gain;
    let power = length(field);
    if !(power >= 0.014) {
        return vec4<f32>(glass, 1.0);
    }
    let dir = field / power;
    let pull = power / (power + 0.5);
    // What each filing below needs of these, worked out once.
    let shine = vec2<f32>(0.30, 0.58) * pull;
    let reach = vec2<f32>(0.36, 0.48) * pitch;

    let base = vec2<i32>(floor(local / pitch));
    var grain = 0.0;
    for (var dy: i32 = -1; dy <= 1; dy += 1) {
        for (var dx: i32 = -1; dx <= 1; dx += 1) {
            let cell = base + vec2<i32>(dx, dy);
            if cell.x < 0 || cell.y < 0 {
                continue;
            }
            let h = filing_hash(u32(cell.x), u32(cell.y));
            // Ten bits each, scaled exactly: 1/1024 is a power of two.
            let jitter = vec2<f32>(f32(h & 1023u), f32((h >> 10u) & 1023u)) * (1.0 / 1024.0);
            let variation = f32((h >> 20u) & 1023u) * (1.0 / 1024.0);
            let centre = (vec2<f32>(cell) + jitter) * pitch;
            let half_len = reach.x + reach.y * variation;
            let rel = local - centre;
            let along = clamp(dot(rel, dir), -half_len, half_len);
            let perp = length(rel - dir * along);
            let end_t = along / half_len;
            let half_w = (0.72 - 0.30 * end_t * end_t) * scale;
            let cov = clamp(0.5 + half_w - perp * scale, 0.0, 1.0);
            grain = max(grain, (shine.x + shine.y * variation) * cov);
        }
    }
    // `pull` stays below 1, and so does the brightest filing.
    return vec4<f32>(mix(glass, iron, grain), 1.0);
}
