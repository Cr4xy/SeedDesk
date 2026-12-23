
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
    let light_colour = vec3<f32>(mp.params[0].x, mp.params[0].y, mp.params[0].z);
    let strength = mp.params[0].w;
    let shade = mp.params[1].x;
    let lamp = vec3<f32>(mp.params[1].y, mp.params[1].z, mp.params[1].w);
    let streaks = mp.params[2].x;
    let grain = mp.params[2].y;
    let base = mp.base_color.rgb;
    let day = mp.env.x;
    let rain = mp.env.y;
    let specks = mp.env.z < 0.5;
    let px = uv * size;
    let aspect = size.x / size.y;
    var c = base;
    let sun = clamp((day - 0.25) * (1.0 / 0.583), 0.0, 1.0);
    let height = sin(3.1415927 * sun);
    let daylight = smoothstep(0.0, 0.2, height) * (1.0 - 0.45 * rain);
    let across = mix(0.82, 0.18, sun);
    let slant = (sun - 0.5) * 0.9;
    let width = 0.22 + 0.22 * (1.0 - height);
    let local = vec2<f32>((uv.x - across - slant * (uv.y - 0.5)) / width, (uv.y - 0.5) * (1.0 / 0.64));
    let soft = 0.03 + 0.05 * (1.0 - height);
    let inside = (1.0 - smoothstep(0.5 - soft, 0.5 + soft, abs(local.x)))
        * (1.0 - smoothstep(0.5 - soft, 0.5 + soft, abs(local.y)));
    let bar = max(
        1.0 - smoothstep(0.02, 0.02 + soft * 0.6, abs(local.x)),
        1.0 - smoothstep(0.02, 0.02 + soft * 0.6, abs(local.y)),
    );
    var light = inside * (1.0 - 0.85 * bar);
    if specks {
        let column = floor(px.x * (1.0 / 7.0));
        let lane = bg_hash(vec2<f32>(column, floor(column * 0.015625) + 3.0));
        if lane < 0.4 {
            let s = fract(uv.y * 1.3 - mp.time.x * (0.08 + 0.12 * lane) + lane * 5.0);
            let drop = smoothstep(0.0, 0.03, s) * (1.0 - smoothstep(0.03, 0.25, s));
            light = light * (1.0 - rain * streaks * drop);
        }
    }
    c = c * (1.0 - shade * 0.3 * daylight * (1.0 - light));
    c = mix(c, light_colour, strength * light * daylight);
    let lamp_on = 1.0 - smoothstep(0.0, 0.2, height);
    let from_lamp = vec2<f32>((uv.x - 0.88) * aspect, uv.y - 0.9);
    let pool = 1.0 - smoothstep(0.0, 1.1, length(from_lamp));
    c = c * (1.0 - shade * lamp_on * (1.0 - pool));
    c = mix(c, lamp, strength * pool * pool * lamp_on);
    if specks {
        let fibre = bg_hash(floor(px * 0.5)) - 0.5;
        c = c * (1.0 + grain * fibre);
    }
    return vec4<f32>(clamp(c, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
