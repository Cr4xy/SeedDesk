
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

fn bg_hash4(cx: vec4<f32>, cy: vec4<f32>) -> vec4<f32> {
    let x = cx - 64.0 * floor((cx + 0.5) * 0.015625);
    let n0 = x * 37.0 + cy * 101.0 + 7.0;
    let n = n0 - 251.0 * floor((n0 + 0.5) * (1.0 / 251.0));
    let m0 = n * n + x * 13.0 + cy * 7.0;
    return (m0 - 257.0 * floor((m0 + 0.5) * (1.0 / 257.0))) * (1.0 / 257.0);
}

fn bg_noise(p: vec2<f32>) -> f32 {
    let cell = floor(p);
    let f = p - cell;
    let w = f * f * (vec2<f32>(3.0) - 2.0 * f);
    let h = bg_hash4(
        vec4<f32>(cell.x, cell.x + 1.0, cell.x, cell.x + 1.0),
        vec4<f32>(cell.y, cell.y, cell.y + 1.0, cell.y + 1.0),
    );
    return mix(mix(h.x, h.y, w.x), mix(h.z, h.w, w.x), w.y);
}

@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let size = max(mp.rect.zw - mp.rect.xy, vec2<f32>(1.0));
    let uv = v.uv;
    let sapphire = mp.params[0].xyz;
    let ruby = vec3<f32>(mp.params[0].w, mp.params[1].xy);
    let emerald = vec3<f32>(mp.params[1].zw, mp.params[2].x);
    let glow = mp.params[2].y;
    let speed = mp.params[2].z;
    let base = mp.base_color.rgb;
    let day = mp.env.x;
    let rain = mp.env.y;
    let specks = mp.env.z < 0.5;
    let px = uv * size;
    let t = mp.time.x * speed;
    let aspect = size.x / size.y;
    let pixel = 1.0 / select(1080.0, size.y, specks);
    let amethyst = mix(sapphire, ruby, 0.52);
    let amber = clamp(
        ruby * vec3<f32>(1.05, 0.72, 0.22) + emerald * vec3<f32>(0.45, 0.55, 0.08),
        vec3<f32>(0.0),
        vec3<f32>(1.0),
    );

    let dx = (uv.x - 0.58) * aspect;
    let dy = uv.y - 0.48;
    let r = length(vec2<f32>(dx, dy));
    let rose_r = 0.43 * min(aspect, 1.0);
    let inv_rose = 1.0 / max(rose_r, 0.001);
    let rn = r * inv_rose;
    let theta = select(0.0, atan2(dy, dx), r > 0.0001);
    let ang01 = fract((theta + 3.14159265) * (1.0 / 6.2831853) + 1.0);

    let gp = vec2<f32>(dx, dy) * inv_rose + vec2<f32>(20.0, 20.0);
    let ripple = 0.55 * bg_noise(gp * 6.5) + 0.45 * bg_noise(gp * 14.0);

    let lead_w = max(0.0115, pixel * inv_rose * 1.45);
    var came_d = 1.0;
    var colour_idx = 0.0;
    var rose_boost = 0.52;
    var pane_shade = 1.0;

    if rn < 1.035 {
        rose_boost = 1.0;
        if rn < 0.165 {
            let s6 = ang01 * 6.0;
            let sec6 = floor(s6);
            let f6 = s6 - sec6;
            let d_rad6 = min(f6, 1.0 - f6) * 1.04719755 * rn;
            came_d = min(abs(rn - 0.165), abs(rn - 0.058));
            if rn >= 0.058 {
                came_d = min(came_d, d_rad6);
                colour_idx = sec6 * 2.0 + 3.0;
                pane_shade = 0.96;
            } else {
                colour_idx = 4.0;
                pane_shade = 1.08;
            }
        } else if rn < 0.45 {
            let s12 = ang01 * 12.0;
            let sec12 = floor(s12);
            let f12 = s12 - sec12;
            let tip = abs(f12 - 0.5) * 2.0;
            let arch1 = 0.445 - 0.062 * tip * tip;
            let d_rad12 = min(f12, 1.0 - f12) * 0.52359878 * rn;
            came_d = min(abs(rn - 0.165), abs(rn - 0.45));
            came_d = min(came_d, min(d_rad12, abs(rn - arch1)));
            if rn < arch1 {
                colour_idx = sec12;
                pane_shade = 0.95;
            } else {
                colour_idx = sec12 + 4.0;
                pane_shade = 0.84;
            }
        } else if rn < 0.78 {
            let s24_raw = ang01 * 24.0 + 0.5;
            let sec24_unwrapped = floor(s24_raw);
            let f24 = s24_raw - sec24_unwrapped;
            let sec24 = sec24_unwrapped - 24.0 * floor((sec24_unwrapped + 0.5) * (1.0 / 24.0));
            let tip = abs(f24 - 0.5) * 2.0;
            let arch2 = 0.775 - 0.068 * tip * tip;
            let mid2 = 0.61 + 0.022 * cos(f24 * 6.2831853);
            let d_rad24 = min(f24, 1.0 - f24) * 0.26179939 * rn;
            came_d = min(abs(rn - 0.45), abs(rn - 0.78));
            came_d = min(came_d, min(d_rad24, min(abs(rn - arch2), abs(rn - mid2))));
            if rn < mid2 {
                colour_idx = sec24 + 1.0;
                pane_shade = 0.92;
            } else if rn < arch2 {
                colour_idx = sec24 * 2.0;
                pane_shade = 0.98;
            } else {
                colour_idx = sec24 + 2.0;
                pane_shade = 0.80;
            }
        } else if rn < 0.992 {
            let s24 = ang01 * 24.0;
            let sec24 = floor(s24);
            let f24 = s24 - sec24;
            let oc_dr = rn - 0.886;
            let oc_da = (f24 - 0.5) * 0.26179939 * 0.886;
            let oc_d = length(vec2<f32>(oc_dr, oc_da));
            let d_rad24 = min(f24, 1.0 - f24) * 0.26179939 * rn;
            came_d = min(abs(rn - 0.78), abs(rn - 0.992));
            came_d = min(came_d, abs(oc_d - 0.072));
            if oc_d < 0.072 {
                colour_idx = sec24 + 3.0;
                pane_shade = 1.02;
            } else {
                came_d = min(came_d, d_rad24);
                colour_idx = 0.0;
                pane_shade = 0.62;
            }
        } else {
            came_d = 0.0;
            colour_idx = 0.0;
            pane_shade = 0.25;
        }
    } else {
        let qscale = 4.2;
        let q = vec2<f32>(dx + dy, dx - dy) * inv_rose * qscale + vec2<f32>(32.0, 32.0);
        let qcell = floor(q);
        let qf = q - qcell;
        let qedge = min(min(qf.x, 1.0 - qf.x), min(qf.y, 1.0 - qf.y)) * (1.0 / 4.2);
        let mullion1 = abs(abs(dx) * inv_rose - 1.18);
        let mullion2 = abs(abs(dx) * inv_rose - 1.72);
        came_d = min(abs(rn - 1.035), min(qedge, min(mullion1, mullion2)));
        let qh = bg_hash4(
            vec4<f32>(qcell.x + 7.0, qcell.x + 29.0, 0.0, 0.0),
            vec4<f32>(qcell.y + 19.0, qcell.y + 11.0, 0.0, 0.0),
        );
        colour_idx = floor(qh.x * 5.0);
        let dist_fade = 0.36 + 0.44 * exp(-(rn - 1.035) * 1.15);
        let left_calm = mix(0.68, 1.0, smoothstep(0.05, 0.34, uv.x));
        pane_shade = dist_fade * left_calm * (0.78 + 0.30 * qh.y);
        rose_boost = 0.38 + 0.32 * exp(-(rn - 1.035) * 1.3);
    }

    let bucket = colour_idx - 5.0 * floor((colour_idx + 0.5) * 0.2);
    var jewel = sapphire;
    if bucket < 0.5 {
        jewel = sapphire;
    } else if bucket < 1.5 {
        jewel = amethyst;
    } else if bucket < 2.5 {
        jewel = emerald;
    } else if bucket < 3.5 {
        jewel = ruby;
    } else {
        jewel = amber;
    }

    let sun_angle = 0.52 + (day - 0.5) * 0.95;
    let beam_axis = dx * cos(sun_angle) + dy * sin(sun_angle);
    let s1 = 0.5 + 0.5 * sin(beam_axis * 7.2 - t * 0.16 + ripple * 1.35);
    let s2 = 0.5 + 0.5 * sin(beam_axis * 13.5 + t * 0.09 - dy * 2.1);
    let s1_sq = s1 * s1;
    let shaft = s1_sq * s1 * (0.65 + 0.35 * s2) * (1.0 - 0.42 * rain);

    let gr1 = 0.5 + 0.5 * sin(theta * 12.0 - t * 0.11 + sun_angle * 1.8);
    let gr2 = 0.5 + 0.5 * sin(theta * 6.0 + t * 0.07 - sun_angle * 1.1);
    let god_rays = gr1 * gr1 * (0.55 + 0.45 * gr2)
        * smoothstep(0.06, 0.30, rn)
        * exp(-rn * 0.55)
        * (1.0 - 0.55 * rain);
    let combined_shaft = clamp(shaft + god_rays * 0.52, 0.0, 1.0);

    let day_arc = sin(clamp((day - 0.18) * (1.0 / 0.64), 0.0, 1.0) * 3.14159265);
    let beam_tint = mix(
        mix(sapphire, amethyst, 0.42),
        mix(amber, vec3<f32>(0.95, 0.96, 1.0), 0.45),
        day_arc,
    );

    let pane_bevel = smoothstep(lead_w * 0.85, lead_w * 3.4, came_d);
    let rim_catch = exp(-abs(came_d - lead_w * 1.55) / max(lead_w * 0.95, 0.004));

    let glass_amount = glow
        * pane_shade
        * (0.56 + 0.44 * combined_shaft)
        * (0.76 + 0.24 * ripple)
        * (0.62 + 0.38 * pane_bevel);
    var c = mix(base, jewel, clamp(glass_amount, 0.0, 0.72));

    let caustic_lift = glow
        * (0.24 * shaft * rose_boost + 0.22 * god_rays)
        * (0.55 * pane_bevel + 0.45 * rim_catch);
    c = mix(c, beam_tint, clamp(caustic_lift, 0.0, 0.19));

    let came = 1.0 - smoothstep(lead_w * 0.52, lead_w * 1.18, came_d);
    let ridge = 1.0 - smoothstep(0.0, lead_w * 0.40, came_d);
    let lead_col = base * 0.24 + vec3<f32>(0.045, 0.055, 0.085) * ridge;
    c = mix(c, lead_col, came * 0.92);

    if specks {
        let gcell = 38.0;
        let gpos = px * (1.0 / 38.0);
        let ghome = floor(gpos);
        let gh0 = bg_hash4(
            vec4<f32>(ghome.x + 37.0, ghome.x + 11.0, ghome.x + 7.0, ghome.x + 29.0),
            vec4<f32>(ghome.y + 13.0, ghome.y + 5.0, ghome.y + 23.0, ghome.y + 17.0),
        );
        let col_i = floor(px.x * (1.0 / 9.0));
        let gh1 = bg_hash4(
            vec4<f32>(ghome.x + 3.0, ghome.x + 53.0, col_i, 0.0),
            vec4<f32>(ghome.y + 41.0, ghome.y + 11.0, floor(col_i * 0.015625) + 11.0, 0.0),
        );
        if gh0.x < 0.34 {
            let gat = vec2<f32>(0.22 + 0.56 * gh0.y, 0.22 + 0.56 * gh0.z);
            let grad = 1.0 + 1.3 * gh0.w;
            let gd = length((gpos - ghome - gat) * gcell);
            let gglow = 1.0 - smoothstep(0.0, grad, gd);
            let gphase = 6.2831853 * gh1.x;
            let gpace = 0.4 + 0.8 * gh1.y;
            let gshine = 0.25 + 0.75 * (0.5 + 0.5 * sin(t * gpace + gphase));
            let glint_col = mix(jewel, vec3<f32>(0.95, 0.97, 1.0), 0.65);
            c = mix(c, glint_col, gglow * gshine * (0.20 + 0.80 * rim_catch) * rose_boost * 0.65);
        }
        if rain > 0.5 {
            let lane = gh1.z;
            if lane < 0.36 {
                let s = fract(uv.y * 1.4 - t * (0.10 + 0.14 * lane) + lane * 7.0);
                let drop = smoothstep(0.0, 0.025, s) * (1.0 - smoothstep(0.025, 0.22, s));
                c = mix(c, vec3<f32>(0.75, 0.86, 1.0), drop * 0.14 * (1.0 - came));
            }
        }
    }

    return vec4<f32>(clamp(c, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
