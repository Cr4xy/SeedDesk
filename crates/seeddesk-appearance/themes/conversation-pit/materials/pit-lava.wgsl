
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

fn bg_hash(cell: vec2<f32>) -> f32 {
    let x = cell.x - 64.0 * floor((cell.x + 0.5) * 0.015625);
    let n0 = x * 37.0 + cell.y * 101.0 + 7.0;
    let n = n0 - 251.0 * floor((n0 + 0.5) * (1.0 / 251.0));
    let m0 = n * n + x * 13.0 + cell.y * 7.0;
    return (m0 - 257.0 * floor((m0 + 0.5) * (1.0 / 257.0))) * (1.0 / 257.0);
}

@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let size = max(mp.rect.zw - mp.rect.xy, vec2<f32>(1.0));
    let uv = v.uv;
    let blob = vec3<f32>(mp.params[0].x, mp.params[0].y, mp.params[0].z);
    let glow = vec3<f32>(mp.params[0].w, mp.params[1].x, mp.params[1].y);
    let radius = mp.params[1].z;
    let speed = mp.params[1].w;
    let beams = mp.params[2].x;
    let shag = mp.params[2].y;
    let base = mp.base_color.rgb;
    let specks = mp.env.z < 0.5;
    let px = uv * size;
    let t = mp.time.x * speed;
    let aspect = size.x / size.y;
    let p = vec2<f32>(uv.x * aspect, uv.y);
    let r2 = radius * radius;
    let scale_xy = vec2<f32>(aspect, 1.0);
    var field = 0.0;
    for (var i: i32 = 0; i < 6; i += 1) {
        let k = f32(i);
        let phase = t * (vec2<f32>(0.010, 0.016) + vec2<f32>(0.004, 0.003) * k)
            + vec2<f32>(1.7, 2.9) * k;
        let centre = scale_xy * (vec2<f32>(0.5) + vec2<f32>(0.42, 0.4) * sin(phase));
        let d = p - centre;
        field += r2 / max(dot(d, d), 0.0001);
    }
    var c = base;
    let body = smoothstep(0.85, 1.15, field);
    let lava = mix(glow, blob, smoothstep(1.0, 3.0, field));
    c = mix(c, glow, 0.22 * smoothstep(0.35, 1.0, field) * (1.0 - body));
    c = mix(c, lava, 0.9 * body);
    let a = uv.x * aspect * 0.7 + uv.y;
    let wave = 0.5 + 0.5 * sin(a * 7.0 + sin(a * 2.3) * 1.6 - t * 0.02);
    let wave2 = wave * wave;
    let wave4 = wave2 * wave2;
    let beam = wave4 * wave4;
    c = c + (vec3<f32>(1.0) - c) * beams * beam * (1.0 - 0.6 * uv.y);
    if specks {
        let pile = bg_hash(floor(px * (1.0 / 3.0))) - 0.5;
        c = c * (1.0 + shag * pile);
    }
    return vec4<f32>(clamp(c, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
