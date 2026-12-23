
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

const DEEP: vec3<f32> = vec3<f32>(0.023529412, 0.13725491, 0.24313726);
const INK: vec3<f32> = vec3<f32>(0.61960787, 0.85490197, 0.85490197);
const COAST: vec3<f32> = vec3<f32>(0.09019608, 0.18431373, 0.21176471);

const BANDS: array<vec4<f32>, 10> = array<vec4<f32>, 10>(
    vec4<f32>(0.039215688, 0.20392157, 0.33333334, -48.0),
    vec4<f32>(0.06666667, 0.3137255, 0.44313726, -38.0),
    vec4<f32>(0.11372549, 0.44705883, 0.5254902, -25.0),
    vec4<f32>(0.34117648, 0.6627451, 0.6509804, -12.0),
    vec4<f32>(1.0, 0.87058824, 0.6, 0.0),
    vec4<f32>(0.85490197, 0.7176471, 0.47843137, 10.0),
    vec4<f32>(0.65882355, 0.70980394, 0.49411765, 26.0),
    vec4<f32>(0.42745098, 0.6, 0.46666667, 47.0),
    vec4<f32>(0.27450982, 0.4627451, 0.40392157, 68.0),
    vec4<f32>(0.2, 0.35686275, 0.33725491, 88.0),
);

@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let rect_size = max(mp.rect.zw - mp.rect.xy, vec2<f32>(1.0));
    let uv = clamp(v.uv, vec2<f32>(0.0), vec2<f32>(1.0));
    let full_chart = mp.env.z < 0.5;

    let fallback_size = select(vec2<f32>(1920.0, 1080.0), rect_size, full_chart);
    let logical_w = select(fallback_size.x, mp.params[0].x, mp.params[0].x > 0.5);
    let logical_h = select(fallback_size.y, mp.params[0].y, mp.params[0].y > 0.5);
    let scale = max(mp.params[0].z, 0.25);
    let packed = max(mp.params[0].w, 0.0);
    let wall_row = floor(packed * 0.03125);
    let raw_walls = clamp(i32(packed - wall_row * 32.0 + 0.5), 0, 16);
    let in0_size = vec2<i32>(mp.input0_size.xy);
    let wall_row_raw = i32(wall_row);
    let row_in_bounds = wall_row_raw >= 0 && wall_row_raw < in0_size.y;
    let has_in0 = mp.input0_size.z > 0.5 && in0_size.x > 0 && row_in_bounds;
    let wall_count = min(select(0, raw_walls, has_in0), max(in0_size.x, 0));
    let wall_row_i = select(0, wall_row_raw, row_in_bounds);
    let warp = clamp(mp.params[1].x, 0.0, 1.0);

    let x = uv.x * logical_w;
    let y = uv.y * logical_h;
    let short_side = min(logical_w, logical_h);
    let inv_short = 1.0 / max(short_side, 1.0);
    let u = x * inv_short;
    let vu = y * inv_short;

    // Oblique geological swells and their exact analytical derivatives.
    let a_ridge = u * 13.0 + vu * 16.0;
    let ridge = sin(a_ridge);
    let cr = cos(a_ridge);
    let dr_du = 13.0 * cr;
    let dr_dv = 16.0 * cr;

    let a_reef = u * 31.0 - vu * 25.0 + 2.0 * ridge;
    let reef = sin(a_reef);
    let cf = cos(a_reef);
    let df_du = (31.0 + 2.0 * dr_du) * cf;
    let df_dv = (-25.0 + 2.0 * dr_dv) * cf;

    let a_bar = u * 42.0 + vu * 32.0 + 1.1 * reef;
    let bar = cos(a_bar);
    let sb = -sin(a_bar);
    let db_du = (42.0 + 1.1 * df_du) * sb;
    let db_dv = (32.0 + 1.1 * df_dv) * sb;

    let a_fold = vu * 26.0 - u * 9.0 + 1.4 * ridge;
    let fold = cos(a_fold);
    let sf = -sin(a_fold);
    let dl_du = (-9.0 + 1.4 * dr_du) * sf;
    let dl_dv = (26.0 + 1.4 * dr_dv) * sf;

    let wxy = vec2<f32>(
        x + warp * short_side * (0.028 * ridge + 0.013 * reef + 0.005 * bar),
        y + warp * short_side * (0.024 * fold - 0.012 * ridge + 0.006 * bar),
    );
    let dwx_dx = 1.0 + warp * (0.028 * dr_du + 0.013 * df_du + 0.005 * db_du);
    let dwx_dy = warp * (0.028 * dr_dv + 0.013 * df_dv + 0.005 * db_dv);
    let dwy_dx = warp * (0.024 * dl_du - 0.012 * dr_du + 0.006 * db_du);
    let dwy_dy = 1.0 + warp * (0.024 * dl_dv - 0.012 * dr_dv + 0.006 * db_dv);

    var z = -56.0 + warp * (9.0 * ridge + 5.0 * fold + 2.0 * reef + 1.5 * bar);
    var dz_dw = vec2<f32>(0.0);

    for (var i: i32 = 0; i < 16; i += 1) {
        if i >= wall_count {
            break;
        }
        let wall = textureLoad(input0, vec2<i32>(i, wall_row_i), 0);
        let wuv = (wxy - wall.xy) * wall.zw;
        let t = max(1.0 - dot(wuv, wuv), 0.0);
        if t > 0.0 && wall.z > 0.0 {
            let t2 = t * t;
            z += 160.0 * t2 * t;
            dz_dw += (-960.0 * t2) * wuv * wall.zw;
        }
    }

    let dz_dx = warp * inv_short * (9.0 * dr_du + 5.0 * dl_du + 2.0 * df_du + 1.5 * db_du)
        + dz_dw.x * dwx_dx
        + dz_dw.y * dwy_dx;
    let dz_dy = warp * inv_short * (9.0 * dr_dv + 5.0 * dl_dv + 2.0 * df_dv + 1.5 * db_dv)
        + dz_dw.x * dwx_dy
        + dz_dw.y * dwy_dy;

    let grad_px = length(vec2<f32>(dz_dx, dz_dy)) / scale;
    let inv_aa = 1.0 / max(grad_px, 0.08);
    let inv_grad = 1.0 / max(grad_px, 1e-4);
    let sf_t = clamp(grad_px * (1.0 / 0.03), 0.0, 1.0);
    let slope_fade = sf_t * sf_t * (3.0 - 2.0 * sf_t);
    let line_half = 0.5 + 0.55 * scale;

    // Single merged loop: sub-pixel anti-aliased altitude bands + exact contour line overlay
    // accumulated in premultiplied form so hillshade relief still applies strictly between them.
    var bands = BANDS;
    var colour = DEEP;
    var line_premul = vec3<f32>(0.0);
    var line_trans = 1.0;
    for (var i: i32 = 0; i < 10; i += 1) {
        let band = bands[i];
        let dz = z - band.w;
        colour = mix(colour, band.rgb, clamp(0.5 + dz * inv_aa, 0.0, 1.0));
        if full_chart && abs(band.w) >= 0.001 {
            let cov = clamp(line_half - abs(dz) * inv_grad, 0.0, 1.0) * slope_fade;
            let a = cov * select(0.28, 0.36, band.w > 0.0);
            let keep = 1.0 - a;
            line_premul = line_premul * keep + select(INK, COAST, band.w > 0.0) * a;
            line_trans *= keep;
        }
    }

    if full_chart {
        // Smooth hillshade relief matching the chart's northwest lighting.
        let relief = clamp(
            (dz_dx + dz_dy) * max(logical_w, logical_h) * (0.024 / 120.0),
            -0.14,
            0.14,
        );
        colour = mix(colour, select(COAST, INK, relief > 0.0), abs(relief));

        // Composite accumulated contour lines over the shaded bands.
        colour = colour * line_trans + line_premul;

        // Engraved three-layer shoreline: dark ink core, paper glint, and parallel keyline.
        let d = abs(z) * inv_grad;
        let core = clamp(0.5 + 1.05 * scale - d, 0.0, 1.0);
        let rim = clamp(0.5 + 2.45 * scale - d, 0.0, 1.0);
        let rule = clamp(0.5 + 0.45 * scale - abs(d - 3.75 * scale), 0.0, 1.0);
        let shore_alpha = max(core, max(0.76 * rim, 0.56 * rule)) * slope_fade;
        let paper = mix(INK, vec3<f32>(1.0), 0.62);
        colour = mix(colour, mix(COAST, paper, rim * (1.0 - core)), shore_alpha);
    }

    return vec4<f32>(clamp(colour, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
