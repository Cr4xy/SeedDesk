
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

fn glsl_mod(x: f32, y: f32) -> f32 {
    return x - y * floor(x / y);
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
    let t = mp.time.x;
    let density = mp.params[0].x;
    let drift_speed = mp.params[0].y;
    let twinkle = mp.params[0].z;
    let star = vec3<f32>(mp.params[0].w, mp.params[1].x, mp.params[1].y);
    let nebula = vec3<f32>(mp.params[1].z, mp.params[1].w, mp.params[2].x);
    let nebula_strength = mp.params[2].y;
    let horizon_strength = mp.params[2].z;
    let base = mp.base_color.rgb;
    let specks = mp.env.z < 0.5;
    let px = uv * size;
    var c = base;
    let q = vec2<f32>(px.x / size.y, uv.y) * 2.5;
    let drift = glsl_mod(t * 0.004, 64.0);
    let n = 0.6 * bg_noise(q + vec2<f32>(drift, 0.0))
        + 0.4 * bg_noise(q * 2.0 - vec2<f32>(drift * 2.0, 0.0));
    c = mix(c, nebula, nebula_strength * smoothstep(0.45, 0.9, n));
    if specks {
        for (var i: i32 = 0; i < 3; i += 1) {
            let layer = f32(i);
            let cell = 64.0 - 18.0 * layer;
            let speed = drift_speed / (1.0 + layer * 1.5);
            let at_p = vec2<f32>(px.x + glsl_mod(t * speed, 64.0 * cell), px.y) / cell;
            let home = floor(at_p);
            let key = home + vec2<f32>(0.0, 97.0 * layer);
            let h0 = bg_hash4(
                vec4<f32>(key.x, key.x + 11.0, key.x + 5.0, key.x + 23.0),
                vec4<f32>(key.y, key.y + 3.0, key.y + 17.0, key.y + 29.0),
            );
            if h0.x < density {
                let h1 = bg_hash4(
                    vec4<f32>(key.x + 41.0, key.x + 2.0, 0.0, 0.0),
                    vec4<f32>(key.y + 7.0, key.y + 59.0, 0.0, 0.0),
                );
                let at = vec2<f32>(0.25 + 0.5 * h0.y, 0.25 + 0.5 * h0.z);
                let radius = (1.2 + 1.3 * h0.w) * (1.0 - 0.25 * layer);
                let d = length((at_p - home - at) * cell);
                let glow = 1.0 - smoothstep(0.0, radius, d);
                let phase = 6.2831853 * h1.x;
                let pace = 0.4 + 0.8 * h1.y;
                let shine = 1.0 - twinkle * 0.5 * (1.0 + sin(t * pace + phase));
                c = mix(c, star, glow * shine * (1.0 - 0.3 * layer));
            }
        }
        let horizon = 0.7;
        if uv.y > horizon {
            let depth = (uv.y - horizon) * (1.0 / 0.3);
            let z = 1.0 / max(depth, 0.03);
            let rows = abs(fract(z * 0.6 - t * 0.04) - 0.5);
            let row_width = min(0.9 * z * z / (0.3 * size.y), 0.5);
            let across = (uv.x - 0.5) * size.x / size.y * z * 1.2;
            let columns = abs(fract(across) - 0.5);
            let column_width = min(1.8 * z / size.y, 0.5);
            let line = max(
                1.0 - smoothstep(0.0, row_width, 0.5 - rows),
                1.0 - smoothstep(0.0, column_width, 0.5 - columns),
            );
            c = mix(c, star, horizon_strength * line * smoothstep(0.0, 0.6, depth));
        }
    }
    c = mix(c, star, horizon_strength * 0.35 * exp(-abs(uv.y - 0.7) * 60.0));
    return vec4<f32>(clamp(c, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
