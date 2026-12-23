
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

const V_HALF: vec4<f32> = vec4<f32>(0.5);
const V_SEVEN: vec4<f32> = vec4<f32>(7.0);
const V_HALF_257: vec4<f32> = vec4<f32>(0.5 / 257.0);
const V_EPS: vec4<f32> = vec4<f32>(0.0001);
const V_BIG: vec4<f32> = vec4<f32>(16.0);
const V_0101: vec4<f32> = vec4<f32>(0.0, 1.0, 0.0, 1.0);
const V_0011: vec4<f32> = vec4<f32>(0.0, 0.0, 1.0, 1.0);
const V2_THREE: vec2<f32> = vec2<f32>(3.0);
const V2_HALF: vec2<f32> = vec2<f32>(0.5);
const V3_ZERO: vec3<f32> = vec3<f32>(0.0);
const V3_ONE: vec3<f32> = vec3<f32>(1.0);
const OX0: vec4<f32> = vec4<f32>(-1.0, 0.0, 1.0, -1.0);
const OY0: vec4<f32> = vec4<f32>(-1.0, -1.0, -1.0, 0.0);
const OX1: vec4<f32> = vec4<f32>(1.0, -1.0, 0.0, 1.0);
const OY1: vec4<f32> = vec4<f32>(0.0, 1.0, 1.0, 1.0);
const OX0_11: vec4<f32> = vec4<f32>(10.0, 11.0, 12.0, 10.0);
const OY0_3: vec4<f32> = vec4<f32>(2.0, 2.0, 2.0, 3.0);
const OX0_5: vec4<f32> = vec4<f32>(4.0, 5.0, 6.0, 4.0);
const OY0_17: vec4<f32> = vec4<f32>(16.0, 16.0, 16.0, 17.0);
const OX1_11: vec4<f32> = vec4<f32>(12.0, 10.0, 11.0, 12.0);
const OY1_3: vec4<f32> = vec4<f32>(3.0, 4.0, 4.0, 4.0);
const OX1_5: vec4<f32> = vec4<f32>(6.0, 4.0, 5.0, 6.0);
const OY1_17: vec4<f32> = vec4<f32>(17.0, 18.0, 18.0, 18.0);
const OX0_17: vec4<f32> = vec4<f32>(16.0, 17.0, 18.0, 16.0);
const OY0_7: vec4<f32> = vec4<f32>(6.0, 6.0, 6.0, 7.0);
const OX0_29: vec4<f32> = vec4<f32>(28.0, 29.0, 30.0, 28.0);
const OY0_13: vec4<f32> = vec4<f32>(12.0, 12.0, 12.0, 13.0);
const OX1_17: vec4<f32> = vec4<f32>(18.0, 16.0, 17.0, 18.0);
const OY1_7: vec4<f32> = vec4<f32>(7.0, 8.0, 8.0, 8.0);
const OX1_29: vec4<f32> = vec4<f32>(30.0, 28.0, 29.0, 30.0);
const OY1_13: vec4<f32> = vec4<f32>(13.0, 14.0, 14.0, 14.0);

fn bg_hash4(cx: vec4<f32>, cy: vec4<f32>) -> vec4<f32> {
    let x = cx - 64.0 * floor((cx + V_HALF) * 0.015625);
    let n0 = x * 37.0 + cy * 101.0 + V_SEVEN;
    let n = n0 - 251.0 * floor((n0 + V_HALF) * (1.0 / 251.0));
    let m0 = n * n + x * 13.0 + cy * 7.0;
    return fract((m0 + V_HALF) * (1.0 / 257.0)) - V_HALF_257;
}

fn bg_noise(p: vec2<f32>) -> f32 {
    let cell = floor(p);
    let f = p - cell;
    let w = f * f * (V2_THREE - 2.0 * f);
    let h = bg_hash4(vec4<f32>(cell.x) + V_0101, vec4<f32>(cell.y) + V_0011);
    let r = mix(h.xz, h.yw, vec2<f32>(w.x));
    return mix(r.x, r.y, w.y);
}

fn best4(d2: vec4<f32>, rx: vec4<f32>, ry: vec4<f32>, ox: vec4<f32>, oy: vec4<f32>) -> vec4<f32> {
    let m01 = min(d2.x, d2.y);
    let m23 = min(d2.z, d2.w);
    let a = select(vec4<f32>(rx.y, ry.y, ox.y, oy.y), vec4<f32>(rx.x, ry.x, ox.x, oy.x), d2.x <= d2.y);
    let b = select(vec4<f32>(rx.w, ry.w, ox.w, oy.w), vec4<f32>(rx.z, ry.z, ox.z, oy.z), d2.z <= d2.w);
    return select(b, a, m01 <= m23);
}

fn edge4(rx: vec4<f32>, ry: vec4<f32>, mrx: vec4<f32>, mry: vec4<f32>) -> f32 {
    let dx = rx - mrx;
    let dy = ry - mry;
    let dd = dx * dx + dy * dy;
    let dist4 = ((mrx + rx) * dx + (mry + ry) * dy) * inverseSqrt(max(dd, V_EPS));
    let masked = select(V_BIG, dist4, dd > V_EPS);
    return min(min(masked.x, masked.y), min(masked.z, masked.w));
}

fn top2_of_4(d2: vec4<f32>) -> vec2<f32> {
    let a0 = min(d2.x, d2.y);
    let b0 = max(d2.x, d2.y);
    let a1 = min(d2.z, d2.w);
    let b1 = max(d2.z, d2.w);
    return vec2<f32>(min(a0, a1), min(max(a0, a1), min(b0, b1)));
}

@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let size = max(mp.rect.zw - mp.rect.xy, vec2<f32>(1.0));
    let uv = v.uv;
    let gold = mp.params[0].xyz;
    let amber = vec3<f32>(mp.params[0].w, mp.params[1].xy);
    let scale = mp.params[1].z;
    let vein = mp.params[1].w;
    let sheen = mp.params[2].x;
    let dust = mp.params[2].y;
    let speed = mp.params[2].z;
    let base = mp.base_color.rgb;
    let specks = mp.env.z < 0.5;
    let px = uv * size;
    let t = mp.time.x * speed;
    let aspect = size.x / size.y;
    let p = vec2<f32>(uv.x * aspect, uv.y) * scale;
    var c = base;

    let glaze = 0.6 * bg_noise(p * 0.85 + vec2<f32>(4.0, 9.0))
        + 0.4 * bg_noise(p * 1.9 + vec2<f32>(17.0, 5.0));
    let rake = 0.5 + 0.5 * sin((uv.x * 1.6 + uv.y * 1.1) * 3.1415927 - t * 0.06);
    c = mix(c, amber, sheen * (0.45 * glaze + 0.55 * rake * rake) * 0.32);

    if specks {
        let p_warp = p * 1.85;
        let warp = vec2<f32>(
            bg_noise(p_warp + vec2<f32>(3.1, 7.4)),
            bg_noise(p_warp + vec2<f32>(19.3, 11.7)),
        ) - V2_HALF;
        let p_micro = p * 6.2;
        let micro = vec2<f32>(
            bg_noise(p_micro + vec2<f32>(13.0, 2.0)),
            bg_noise(p_micro + vec2<f32>(5.0, 29.0)),
        ) - V2_HALF;
        let q = p + warp * 0.42 + micro * 0.055 + vec2<f32>(16.0, 16.0);
        let cell_base = floor(q);
        let frac_q = q - cell_base;

        let hc = bg_hash4(
            vec4<f32>(cell_base.x + 11.0, cell_base.x + 5.0, 0.0, 0.0),
            vec4<f32>(cell_base.y + 3.0, cell_base.y + 17.0, 0.0, 0.0),
        );
        let rc = vec2<f32>(0.18 + 0.64 * hc.x, 0.18 + 0.64 * hc.y) - frac_q;
        var md = dot(rc, rc);
        var mr = rc;
        var win_off = vec2<f32>(0.0);

        let cbx = vec4<f32>(cell_base.x);
        let cby = vec4<f32>(cell_base.y);
        let fqx = vec4<f32>(0.18 - frac_q.x);
        let fqy = vec4<f32>(0.18 - frac_q.y);

        let rx0 = OX0 + fqx + bg_hash4(cbx + OX0_11, cby + OY0_3) * 0.64;
        let ry0 = OY0 + fqy + bg_hash4(cbx + OX0_5, cby + OY0_17) * 0.64;
        let d2_0 = rx0 * rx0 + ry0 * ry0;
        let gm0 = min(min(d2_0.x, d2_0.y), min(d2_0.z, d2_0.w));
        if gm0 < md {
            md = gm0;
            let b0 = best4(d2_0, rx0, ry0, OX0, OY0);
            mr = b0.xy;
            win_off = b0.zw;
        }

        let rx1 = OX1 + fqx + bg_hash4(cbx + OX1_11, cby + OY1_3) * 0.64;
        let ry1 = OY1 + fqy + bg_hash4(cbx + OX1_5, cby + OY1_17) * 0.64;
        let d2_1 = rx1 * rx1 + ry1 * ry1;
        let gm1 = min(min(d2_1.x, d2_1.y), min(d2_1.z, d2_1.w));
        if gm1 < md {
            let b1 = best4(d2_1, rx1, ry1, OX1, OY1);
            mr = b1.xy;
            win_off = b1.zw;
        }

        let win_cell = cell_base + win_off;
        var edge = 16.0;
        let drc = rc - mr;
        let drc2 = dot(drc, drc);
        if drc2 > 0.0001 {
            edge = min(edge, dot(mr + rc, drc) * inverseSqrt(drc2));
        }
        let mrx = vec4<f32>(mr.x);
        let mry = vec4<f32>(mr.y);
        edge = min(edge, min(edge4(rx0, ry0, mrx, mry), edge4(rx1, ry1, mrx, mry)));
        edge = max(edge * 0.5, 0.0);

        let dp = px * (1.0 / 44.0);
        let dhome = floor(dp);
        let sh_and_dust = bg_hash4(
            vec4<f32>(win_cell.x + 23.0, dhome.x + 43.0, dhome.x + 11.0, dhome.x + 7.0),
            vec4<f32>(win_cell.y + 31.0, dhome.y + 19.0, dhome.y + 5.0, dhome.y + 23.0),
        );
        let shard_id = sh_and_dust.x;

        let w = max(vein, 0.0001);
        c = c * (1.0 + (shard_id - 0.5) * 0.22 * smoothstep(0.0, w * 2.0, edge));
        c = c * (1.0 - 0.55 * (1.0 - smoothstep(w * 0.6, w * 3.4, edge)));

        let collar = 1.0 - smoothstep(w * 0.4, w * 1.95, edge);
        let core = 1.0 - smoothstep(0.0, w * 0.92, edge);
        let halo = exp(-edge / max(w * 2.8, 0.01));

        let hammer = 0.78 + 0.32 * bg_noise(p * 16.0 + vec2<f32>(7.0, 19.0));
        let glint_wave = 0.5 + 0.5 * sin(uv.x * 4.2 + uv.y * 2.4 - t * 0.24 + glaze * 2.4);
        let glint2 = glint_wave * glint_wave;
        let bright_gold = mix(gold, vec3<f32>(1.0, 0.96, 0.84), 0.58 * glint2 * glint2);
        let vein_col = mix(amber, bright_gold * hammer, core);

        c = mix(c, amber, 0.28 * halo);
        c = mix(c, vein_col, clamp(collar * 0.82 + core * 0.95, 0.0, 1.0));

        if shard_id > 0.56 {
            let sp = vec2<f32>(p.x * 0.8 - p.y * 0.6, p.x * 0.6 + p.y * 0.8) * 1.75
                + warp * 0.35 + vec2<f32>(41.0, 29.0);
            let sb = floor(sp);
            let sf = sp - sb;
            let hsc = bg_hash4(
                vec4<f32>(sb.x + 17.0, sb.x + 29.0, 0.0, 0.0),
                vec4<f32>(sb.y + 7.0, sb.y + 13.0, 0.0, 0.0),
            );
            let rsc = vec2<f32>(0.16 + 0.68 * hsc.x, 0.16 + 0.68 * hsc.y) - sf;
            let sbx = vec4<f32>(sb.x);
            let sby = vec4<f32>(sb.y);
            let sfx = vec4<f32>(0.16 - sf.x);
            let sfy = vec4<f32>(0.16 - sf.y);

            let srx0 = OX0 + sfx + bg_hash4(sbx + OX0_17, sby + OY0_7) * 0.68;
            let sry0 = OY0 + sfy + bg_hash4(sbx + OX0_29, sby + OY0_13) * 0.68;
            let t0 = top2_of_4(srx0 * srx0 + sry0 * sry0);

            let srx1 = OX1 + sfx + bg_hash4(sbx + OX1_17, sby + OY1_7) * 0.68;
            let sry1 = OY1 + sfy + bg_hash4(sbx + OX1_29, sby + OY1_13) * 0.68;
            let t1 = top2_of_4(srx1 * srx1 + sry1 * sry1);

            let g1 = min(t0.x, t1.x);
            let g2 = min(min(t0.y, t1.y), max(t0.x, t1.x));
            let dc = dot(rsc, rsc);
            let f1 = min(dc, g1);
            let f2 = min(g2, max(dc, g1));
            let fdiff = sqrt(f2) - sqrt(f1);
            let h_mask = smoothstep(0.56, 0.70, shard_id) * smoothstep(w * 1.1, w * 3.0, edge);
            let hairline = (1.0 - smoothstep(0.0, 0.030, fdiff)) * h_mask * (0.42 + 0.58 * exp(-edge * 2.8));
            c = mix(c, mix(amber, bright_gold, 0.55), hairline * 0.48);
        }

        if sh_and_dust.y < dust {
            let near_vein = exp(-edge * 4.5);
            let dh1 = bg_hash4(
                vec4<f32>(dhome.x + 29.0, dhome.x + 3.0, dhome.x + 53.0, 0.0),
                vec4<f32>(dhome.y + 13.0, dhome.y + 47.0, dhome.y + 11.0, 0.0),
            );
            let dat = vec2<f32>(0.25 + 0.5 * sh_and_dust.z, 0.25 + 0.5 * sh_and_dust.w);
            let drad = 0.9 + 1.1 * dh1.x;
            let dd = length((dp - dhome - dat) * 44.0);
            let dglow = 1.0 - smoothstep(0.0, drad, dd);
            let dshine = 0.35 + 0.65 * (0.5 + 0.5 * sin(t * (0.35 + 0.75 * dh1.z) + 6.2831853 * dh1.y));
            c = mix(c, bright_gold, dglow * dshine * (0.35 + 0.65 * near_vein));
        }
    }
    return vec4<f32>(clamp(c, V3_ZERO, V3_ONE), 1.0);
}
