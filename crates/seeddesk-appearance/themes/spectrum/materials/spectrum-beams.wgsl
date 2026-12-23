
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

const SPEC_LO: vec3<f32> = vec3<f32>(0.18, 0.21, 0.20);
const SPEC_HI: vec3<f32> = vec3<f32>(1.00, 0.95, 0.98);
const ONE3: vec3<f32> = vec3<f32>(1.0, 1.0, 1.0);

// Branchless visible-spectrum colour (400..700 nm), calibrated to the curated
// 9-stop optical-bench palette so green and blue stay bright across bounces.
// `k` is (300 nm / wavelength)^2, as the module packs it: glass bends light by
// about 1 / wavelength^2, so interpolating `k` across a fan spreads its colours
// as the prism does, with violet wider and red narrower than evenly by
// wavelength.
fn spectrum_color(k: f32) -> vec3<f32> {
    let u = inverseSqrt(k) - 1.33333333;
    let r = max(0.58 - u * 1.8, u * 3.3 - 1.074);
    let g = 1.38 - abs(u - 0.475) * 3.0;
    let b = 1.75 - u * 2.7;
    return clamp(vec3<f32>(r, g, b), SPEC_LO, SPEC_HI);
}

fn seg_dist(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>) -> f32 {
    let ab = b - a;
    let t = clamp(dot(p - a, ab) / max(dot(ab, ab), 1e-6), 0.0, 1.0);
    return length(p - (a + ab * t));
}

// The module never packs a fan edge shorter than half a pixel.
fn edge_d(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>) -> f32 {
    let d = b - a;
    return dot(p - a, vec2<f32>(-d.y, d.x)) * inverseSqrt(dot(d, d));
}

fn white_beam_add(
    acc: vec3<f32>,
    p: vec2<f32>,
    a: vec2<f32>,
    b: vec2<f32>,
    beam_w: f32,
    inv_bw: f32,
    scale: f32,
    warm: vec3<f32>,
    energy: f32,
    with_flare: bool,
) -> vec3<f32> {
    let d = seg_dist(p, a, b);
    let q1 = max(1.0 - d * (inv_bw * 0.1), 0.0);
    let q2 = max(1.0 - d * (inv_bw * 0.32258064), 0.0);
    let crisp = clamp((beam_w * 0.825 - d) * scale + 0.5, 0.0, 1.0);
    let hot = clamp((beam_w * 0.35 - d) * scale + 0.5, 0.0, 1.0);
    var flare = 0.0;
    if with_flare {
        let qf = max(1.0 - length(p - b) * (inv_bw * 0.07142857), 0.0);
        flare = qf * qf;
    }
    let w_sum = (q1 * q1 * 0.19 + q2 * q2 * 0.35 + crisp + flare) * energy;
    let col = min(warm * w_sum + vec3<f32>(hot * energy), ONE3);
    return acc + col * (ONE3 - acc);
}

@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let logical_w = mp.params[0].x;
    let logical_h = mp.params[0].y;
    if logical_w <= 1.0 || logical_h <= 1.0 {
        return vec4<f32>(0.0);
    }
    let scale = max(mp.params[0].z, 0.5);
    let packed = mp.params[0].w;
    let white_blocked = packed >= 256.0;
    let rem = packed - select(0.0, 256.0, white_blocked);
    let slot = floor(rem * 0.03125);
    let fan_count = rem - slot * 32.0;
    let row_base = i32(slot) * 3;

    let logical_size = vec2<f32>(logical_w, logical_h);
    let tex_size = vec2<i32>(mp.input0_size.xy);
    let has_rows = mp.input0_size.z > 0.5
        && tex_size.x >= 10
        && row_base >= 0
        && row_base + 2 < tex_size.y;
    if !has_rows {
        return vec4<f32>(0.0);
    }

    let p = v.uv * logical_size;
    let min_dim = min(logical_w, logical_h);
    let beam_w = clamp(min_dim * 0.00185185, 1.0, 2.8);
    let inv_bw = 1.0 / beam_w;
    let warm = mp.params[3].rgb;

    var acc = vec3<f32>(0.0);

    // 1. Incoming collimated white beam + internal 550 nm prism caustic.
    if !white_blocked {
        let centre = logical_size * mp.params[1].xy;
        let h = min_dim * mp.params[1].z;
        let half_w = h * mp.params[1].w;
        let entry = centre + vec2<f32>(-0.5 * half_w, 0.0);
        let bdir = mp.params[2].xy;
        let dist_src = min(entry.x * 1.10337792, (logical_h - entry.y) * 2.36620158);
        let source = entry - bdir * dist_src;
        let exit550 = centre + mp.params[2].zw * h;

        acc = white_beam_add(acc, p, source, entry, beam_w, inv_bw, scale, warm, 1.0, true);

        let qc = max(1.0 - seg_dist(p, entry, exit550) * (inv_bw * 0.33333334), 0.0);
        let d_ex = length(p - exit550);
        let qf = max(1.0 - d_ex * (inv_bw * 0.07692308), 0.0);
        let qh = max(1.0 - d_ex * (inv_bw * 0.25), 0.0);
        let caustic = min(warm * (qc * qc * 0.68 + qf * qf * 0.95) + vec3<f32>(qh * qh), ONE3);
        acc = acc + caustic * (ONE3 - acc);
    }

    // 2. Up to 10 traced convex ray-fan quads from input0 (3 rows per cabinet:
    //    row 0 = [p0.xy, p1.xy], row 1 = [q0.xy, q1.xy], row 2 = [k_lo, k_hi, energy, flags],
    //    `k` as `spectrum_color` takes it).
    if fan_count > 0.5 {
        let y0 = row_base;
        let y1 = row_base + 1;
        let y2 = row_base + 2;
        let inv_rim_halo = inv_bw * 0.25;
        let inv_glow = inv_bw * 0.2;

        let fans = i32(fan_count);
        for (var i: i32 = 0; i < 10; i = i + 1) {
            if i < fans {
                let t0 = textureLoad(input0, vec2<i32>(i, y0), 0);
                let t1 = textureLoad(input0, vec2<i32>(i, y1), 0);
                let t2 = textureLoad(input0, vec2<i32>(i, y2), 0);
                let p0 = t0.xy;
                let p1 = t0.zw;
                let energy = t2.z;
                if t2.w > 1.5 {
                    acc = white_beam_add(
                        acc,
                        p,
                        p0,
                        p1,
                        beam_w,
                        inv_bw,
                        scale,
                        warm,
                        energy,
                        t2.w > 2.5,
                    );
                } else {
                    let q0 = t1.xy;
                    let q1 = t1.zw;
                    let s_p = edge_d(p, p0, p1);
                    let s_q = edge_d(p, q1, q0);

                    let e3 = p0 - q0;
                    let in_start = dot(p - q0, vec2<f32>(-e3.y, e3.x)) >= 0.0;
                    let e1 = q1 - p1;
                    let p_rel = p - p1;
                    let n_end = dot(p_rel, vec2<f32>(-e1.y, e1.x));
                    let along = in_start && n_end >= 0.0;
                    let m = min(s_p, s_q);
                    let cov = select(0.0, clamp(m * scale + 0.5, 0.0, 1.0), along);
                    let glow = select(0.0, max(1.0 - abs(m) * inv_glow, 0.0), along);

                    var rim_s = 0.0;
                    if t2.w > 0.5 {
                        // A rim is packed only on an end at least half a pixel long.
                        let d_rim = abs(n_end) * inverseSqrt(dot(e1, e1));
                        rim_s = max(1.0 - max(d_rim, -m) * inv_rim_halo, 0.0);
                    }

                    if max(max(cov, rim_s), glow) > 0.0 {
                        let v_eff = clamp(s_p / max(s_p + s_q, 1e-5), 0.0, 1.0);
                        let k = mix(t2.x, t2.y, v_eff);
                        let spec = spectrum_color(k);
                        // A soft glow straddles the outermost red and violet rays of the spectrum.
                        let g = select(0.0, glow * glow * 0.33, abs(k - 0.36887) > 0.17983);
                        let r2 = rim_s * rim_s;
                        let r4 = r2 * r2 * energy;
                        let w_spec = (cov + r2 * 0.35 + g) * energy + r4 * 0.6;
                        let col = min(spec * w_spec + vec3<f32>(r4 * 0.4), ONE3);
                        acc = mix(acc, ONE3, col);
                    }
                }
            }
        }
    }

    let a = clamp(max(acc.r, max(acc.g, acc.b)), 0.0, 1.0);
    if a <= 0.0001 {
        return vec4<f32>(0.0);
    }
    return vec4<f32>(min(acc / a, ONE3), a);
}
