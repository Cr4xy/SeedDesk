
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

// Tidepool's water as the desktop shows it: the module's basin (input0)
// gives smooth C1 surface normals through cubic B-spline derivatives, small
// crossing wavelets ride on it, and the surface reflects a sky with a glint
// through a four-stop coastal ramp.
//
// mp.params[0].x is how far the basin is between its last two steps, and
// mp.params[0].y is 1 where the module has no waves to show, which then lies
// calm whatever the basin still holds;
// mp.params[1..3].rgb are the trough, base and swell colours and their .w
// together the crest colour, all straight sRGB.

// Longest grid side the wavelets and slopes are authored at.
const REF_SIDE: f32 = 160.0;

fn bspline_w(f: f32) -> vec4<f32> {
    let om = 1.0 - f;
    let f2 = f * f;
    let f3 = f2 * f;
    return vec4<f32>(
        om * om * om / 6.0,
        (3.0 * f3 - 6.0 * f2 + 4.0) / 6.0,
        (-3.0 * f3 + 3.0 * f2 + 3.0 * f + 1.0) / 6.0,
        f3 / 6.0,
    );
}

fn bspline_dw(f: f32) -> vec4<f32> {
    let om = 1.0 - f;
    let f2 = f * f;
    return vec4<f32>(
        -0.5 * om * om,
        1.5 * f2 - 2.0 * f,
        -1.5 * f2 + f + 0.5,
        0.5 * f2,
    );
}

fn ripples(x: f32, y: f32) -> f32 {
    let swell = sin(0.09 * x + 0.26 * y) + 0.7 * cos(0.16 * x - 0.13 * y);
    let wind = y + 1.4 * swell + 0.36 * sin(0.41 * x + 0.18 * y);
    return 0.48 * sin(1.21 * wind + 0.14 * x)
        + 0.32 * sin(1.78 * y - 0.43 * x + swell)
        + 0.20 * cos(2.57 * y + 0.73 * x - wind * 0.32);
}

fn ramp_colour(level: f32) -> vec3<f32> {
    let trough = mp.params[1].rgb;
    let base = mp.params[2].rgb;
    let swell = mp.params[3].rgb;
    let crest = vec3<f32>(mp.params[1].w, mp.params[2].w, mp.params[3].w);
    if level <= 256.0 {
        return mix(trough, base, clamp(level / 256.0, 0.0, 1.0));
    }
    if level <= 384.0 {
        return mix(base, swell, clamp((level - 256.0) / 128.0, 0.0, 1.0));
    }
    return mix(swell, crest, clamp((level - 384.0) / 128.0, 0.0, 1.0));
}

fn dry(code: f32) -> bool {
    return fract(code * 0.5) > 0.25;
}

// The basin's height at a cell within it, between its last two steps;
// windows stand in water at `fallback`. Calm water has none.
fn height(c: vec2<i32>, frac_t: f32, fallback: f32, calm: bool) -> f32 {
    let s = textureLoad(input0, c, 0);
    let h = select(mix(s.g, s.r, frac_t), fallback, dry(s.b));
    return select(h, 0.0, calm);
}

@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let rect_size = max(mp.rect.zw - mp.rect.xy, vec2<f32>(1.0));
    let uv = clamp((v.position.xy - mp.rect.xy) / rect_size, vec2<f32>(0.0), vec2<f32>(1.0));

    // Without waves to show, a basin, or motion, the water lies calm.
    let calm = mp.params[0].y > 0.5 || mp.time.z > 0.5 || mp.input0_size.z < 0.5;
    let sim_size_f = max(floor(mp.input0_size.xy), vec2<f32>(1.0));
    let max_c = max(vec2<i32>(sim_size_f), vec2<i32>(1)) - vec2<i32>(1);
    let frac_t = clamp(mp.params[0].x, 0.0, 1.0);
    let longest = max(sim_size_f.x, sim_size_f.y);
    let sim_scale = max(longest / REF_SIDE, 1.0);
    let grad_scale = 7.0 * sim_scale;
    // The wavelets keep the display's own shape whatever the basin's size.
    let ref_size = rect_size * (REF_SIDE / max(rect_size.x, rect_size.y));

    let g = uv * sim_size_f - vec2<f32>(0.5);
    let base_i = vec2<i32>(floor(g));
    let f = g - floor(g);
    let wx = bspline_w(f.x);
    let wy = bspline_w(f.y);
    let dwx = bspline_dw(f.x);
    let dwy = bspline_dw(f.y);

    let center_c = clamp(vec2<i32>(floor(g + vec2<f32>(0.5))), vec2<i32>(0), max_c);
    let center_h = height(center_c, frac_t, 0.0, calm);

    var dh_dx = 0.0;
    var dh_dy = 0.0;
    for (var j: i32 = 0; j < 4; j += 1) {
        var row_h = 0.0;
        var row_dh_dx = 0.0;
        let cy = clamp(base_i.y + j - 1, 0, max_c.y);
        for (var i: i32 = 0; i < 4; i += 1) {
            let cx = clamp(base_i.x + i - 1, 0, max_c.x);
            let h = height(vec2<i32>(cx, cy), frac_t, center_h, calm);
            row_h += wx[i] * h;
            row_dh_dx += dwx[i] * h;
        }
        dh_dx += wy[j] * row_dh_dx;
        dh_dy += dwy[j] * row_h;
    }

    let dx = -grad_scale * dh_dx;
    let dy = -grad_scale * dh_dy;

    let ref_pos = uv * ref_size + vec2<f32>(dx, dy);
    let ripple = ripples(ref_pos.x, ref_pos.y);

    let along = 0.6 * dx + 0.8 * dy;
    let across = 0.8 * dx - 0.6 * dy;
    let slope = dx * dx + dy * dy;
    let facing = along / sqrt(1.0 + slope);
    let offset = along + 0.28 * ripple - 0.76;
    let glint = 1.0 / (1.0 + 12.0 * offset * offset + 1.3 * across * across);
    let sky = 269.0 + 24.0 * ripple + 72.0 * facing;
    let scatter = 47.0 * slope / (1.0 + slope);
    let level = clamp(sky + scatter + 143.0 * glint * glint, 0.0, 512.0);

    let rgb = clamp(ramp_colour(level), vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(rgb, 1.0);
}
