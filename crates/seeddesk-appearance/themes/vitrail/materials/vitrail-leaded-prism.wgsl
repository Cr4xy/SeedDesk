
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

@fragment
fn fs_main(v: MaterialVertex) -> @location(0) vec4<f32> {
    let below = load_input0(v.position.xy);
    let base = select(mp.params[3], below, below.a > 0.0);
    let pitch = max(mp.params[1].x, 4.0);
    let diag = vec2<f32>(v.position.x + v.position.y, v.position.x - v.position.y) / pitch;
    let q = fract(diag);
    let edge_d = min(min(q.x, 1.0 - q.x), min(q.y, 1.0 - q.y));
    let quarry = (1.0 - smoothstep(0.0, 0.09, edge_d)) * mp.params[1].y;
    let size = max(mp.rect.zw - mp.rect.xy, vec2<f32>(1.0));
    let rim_d = min(min(v.uv.x, 1.0 - v.uv.x) * size.x, min(v.uv.y, 1.0 - v.uv.y) * size.y);
    let rim = 1.0 - smoothstep(0.0, max(mp.params[1].z, 1.0), rim_d);
    let near = 1.0 - smoothstep(0.0, max(mp.params[2].x, 1.0), distance(v.position.xy, mp.pointer.xy));
    let prism = mix(mp.params[2].yzw, vec3<f32>(0.76, 0.55, 1.0), clamp(v.uv.x, 0.0, 1.0));
    let glint = rim * mp.params[1].w * (0.32 + 0.68 * near) + quarry * (0.40 + 0.60 * near);
    let rgb = clamp(base.rgb + mp.params[0].rgb + prism * glint, vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(rgb, base.a);
}
