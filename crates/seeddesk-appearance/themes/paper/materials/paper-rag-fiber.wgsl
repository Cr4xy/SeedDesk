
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

fn fibre_hash(p: vec2<f32>) -> f32 {
    return fract(sin(dot(p, vec2<f32>(127.1, 311.7))) * 43758.5453);
}

@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let below = load_input0(v.position.xy);
    let sheet = select(mp.params[2], below, below.a > 0.0);
    let warp = fibre_hash(floor(v.position.xy * vec2<f32>(0.09, 0.41))) - 0.5;
    let weft = fibre_hash(floor(v.position.yx * vec2<f32>(0.23, 0.06)) + vec2<f32>(17.0, 3.0)) - 0.5;
    let fibre = (warp * 0.65 + weft * 0.35) * mp.params[1].w;
    let reach = max(mp.params[1].z, 0.05);
    let lamp = 1.0 - smoothstep(0.0, reach, distance(v.uv, mp.params[1].xy));
    let lift = mp.params[0].rgb * (0.5 + 1.5 * lamp);
    let rgb = clamp(sheet.rgb + vec3<f32>(fibre) + lift, vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(rgb, sheet.a);
}
