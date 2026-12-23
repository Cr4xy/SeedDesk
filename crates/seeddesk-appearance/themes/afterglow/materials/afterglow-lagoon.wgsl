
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
    let u = uv.x;
    let y = uv.y;
    let aspect = size.x / size.y;
    let x = (u - 0.618) * aspect;
    let radius = 0.178 * min(aspect, 1.0);
    let specks = mp.env.z < 0.5;
    let pixel = 1.0 / select(1080.0, size.y, specks);
    let base = mp.base_color.rgb;
    let sky = mp.params[0].xyz;
    let haze = vec3<f32>(mp.params[0].w, mp.params[1].xy);
    let sun = vec3<f32>(mp.params[1].zw, mp.params[2].x);
    let depth = y - 0.61;
    var colour = base;
    if depth > 0.0 {
        let t = mp.time.x * mp.params[2].y;
        let row = depth * 270.0 / (1.0 + 3.0 * depth);
        let wave = bg_noise(vec2<f32>(x * 16.0 + sin(t * 0.63 + row) * 0.45, row));
        let crest = bg_noise(vec2<f32>(x * 29.0 - 1.2 * wave, row * 2.3 + 0.24 * sin(t + x)));
        let reach = abs(x + (wave - 0.5) * (0.09 + depth)) / radius;
        let shine = 1.0 - smoothstep(0.04, 1.0 + depth, reach);
        let band = smoothstep(0.44, 0.68, crest * 0.65 + wave * 0.35);
        var water = mix(sky, base, smoothstep(0.0, 0.42, depth) * 0.85);
        water = mix(water, haze, (0.08 + 0.24 * wave + 0.37 * shine) * (1.0 - 2.0 * depth));
        colour = mix(water, sun, shine * (0.18 + 0.82 * band) * (1.0 - 1.6 * depth));
    } else {
        let dy = y - (0.55 - radius * 0.84);
        let dist = length(vec2<f32>(x, dy));
        colour = mix(base, sky, smoothstep(0.0, 0.42, y));
        colour = mix(colour, haze, smoothstep(0.23, 0.62, y));
        colour = mix(colour, sun, 0.32 * (1.0 - smoothstep(radius, radius * 2.35, dist)));
        if specks {
            let cell = uv * size * (1.0 / 54.0);
            let key = floor(cell);
            let sh = bg_hash4(
                vec4<f32>(key.x, key.x + 3.0, key.x, 0.0),
                vec4<f32>(key.y, key.y, key.y + 1.0, 0.0),
            );
            let light = sh.x;
            if light > 0.61 {
                let sx = fract(cell.x) - 0.2 - 0.6 * sh.y;
                let sy = fract(cell.y) - 0.2 - 0.6 * sh.z;
                let d = length(vec2<f32>(sx, sy));
                let core = 1.0 - smoothstep(0.0, 0.036, d);
                let halo = 0.16 * (1.0 - smoothstep(0.0, 0.115, d));
                var star = max(core, halo);
                if light > 0.95 {
                    let ray = min(abs(sx), abs(sy)) + 0.13 * d;
                    star = max(star, 1.0 - smoothstep(0.0, 0.023, ray));
                }
                colour = mix(
                    colour,
                    vec3<f32>(1.0, 0.82, 0.71),
                    star * light * (1.0 - smoothstep(0.16, 0.44, y)),
                );
            }
        }
        let ring = 1.0 - smoothstep(0.0, pixel * 1.6, abs(dist - 1.22 * radius));
        colour = mix(colour, sun, ring * 0.88);
        let vv = dy / radius;
        let slit = -0.05 + 0.29 * smoothstep(-0.35, 0.85, vv);
        let stripe = smoothstep(slit, slit + 0.045, abs(fract(vv * 6.0) - 0.5));
        let disc = 1.0 - smoothstep(radius - pixel, radius + pixel, dist);
        let ink = mix(sun, haze, 0.96 * smoothstep(-0.94, 0.91, vv));
        colour = mix(colour, ink, disc * stripe);

        if y + pixel >= 0.18 {
            let p2 = u * 43.0;
            let c2 = floor(p2);
            let f2 = p2 - c2;
            let w2 = f2 * f2 * (3.0 - 2.0 * f2);
            for (var i: i32 = 0; i < 3; i += 1) {
                let k = f32(i);
                let gap = abs(u - 0.618 + 0.07 * (k - 1.0));
                let p1 = u * (9.0 + k * 3.0);
                let c1 = floor(p1);
                let f1 = p1 - c1;
                let w1 = f1 * f1 * (3.0 - 2.0 * f1);
                let mh = bg_hash4(
                    vec4<f32>(c1, c1 + 1.0, c2, c2 + 1.0),
                    vec4<f32>(k * 8.0, k * 8.0, k + 3.0, k + 3.0),
                );
                let ridge = mix(mh.x, mh.y, w1) + 0.24 * mix(mh.z, mh.w, w2);
                let shore = 0.57 + k * 0.055 - (0.23 + ridge * 0.35) * min(gap, 0.48) - 0.053 * ridge;
                let land = mix(sky, base, 0.23 + k * 0.38);
                let mist = 0.59 * (1.0 - k * 0.5) * smoothstep(min(shore, 0.6799), 0.68, y);
                colour = mix(
                    colour,
                    mix(land, haze, mist),
                    smoothstep(shore - pixel, shore + pixel, y),
                );
            }
        }
    }
    return vec4<f32>(clamp(colour, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
