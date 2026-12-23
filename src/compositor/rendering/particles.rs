//! Particles as a frame draws them: each live particle one small quad whose
//! sprite is computed per pixel, at the place its emitter has it at the
//! moment the frame is presented.
//!
//! The particles come from the emitters the generation declared
//! (`GpuScene::particles`), simulated on the broker's own clock
//! (`PresentationTracks::particles_at`), so they move at every
//! refresh without a round trip. Each quad is a new element every frame, so
//! the damage a frame repaints is where its particles stood and stand: a
//! display draws its windows again only under them. The sprite arithmetic
//! is held equal to the generation's reference drawing
//! (`scene_primitives::particles`), which the headless tests compare it with.
use super::*;
use crate::desktop_protocol::{Particle, ParticleLayer, SCENE_UNITS_PER_PIXEL};
use smithay::backend::renderer::gles::{GlesTexProgram, GlesTexture};
use std::collections::HashMap;

/// Prepared GPU texture and metadata for one [`crate::desktop_protocol::CustomParticleSprite`].
#[derive(Clone, Debug)]
pub(in crate::compositor) struct PreparedCustomParticleSprite {
    pub(super) texture: GlesTexture,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) tumble_shade: bool,
    pub(super) digest: u64,
}

/// GLES 2.0 custom particle sprite shader: samples the premultiplied `(tint*a, hi*a, rim*a, a)`
/// template bitmap via four exact texel fetches (manual bilinear) so results agree with CPU
/// reference and Render Daemon Tier 0/1/2 within rounding regardless of hardware filter precision.
pub(super) const PARTICLE_SPRITE_MAIN: &str = r#"
uniform float linear_scene;
float srgb_forward(float x) { return x <= 0.04045 ? x/12.92 : pow((x+0.055)/1.055,2.4); }
float canonical_srgb(float x) {
    float p=clamp(x,0.0,1.0)*4095.0;float lo=floor(p);
    float a=floor(srgb_forward(lo/4095.0)*65535.0+0.5)/65535.0;
    float b=floor(srgb_forward(min(lo+1.0,4095.0)/4095.0)*65535.0+0.5)/65535.0;
    return mix(a,b,p-lo);
}
uniform vec2 region_origin;
uniform vec2 quad_size;
uniform vec2 particle_centre;
uniform vec2 particle_axis;
uniform vec2 particle_extent;
uniform float particle_flip;
uniform vec4 particle_colour;
uniform float particle_glow;
uniform vec2 sprite_size;
uniform float tumble_shade;
vec4 fetch_texel(vec2 c) {
    vec2 clamped = clamp(c, vec2(0.0), sprite_size - vec2(1.0));
    return texture2D(tex, (clamped + vec2(0.5)) / sprite_size);
}
vec4 sample_sprite(vec2 p_tex) {
    vec2 q = p_tex - vec2(0.5);
    vec2 lo = floor(q);
    vec2 f = q - lo;
    vec4 a = fetch_texel(lo);
    vec4 b = fetch_texel(lo + vec2(1.0, 0.0));
    vec4 c = fetch_texel(lo + vec2(0.0, 1.0));
    vec4 d = fetch_texel(lo + vec2(1.0, 1.0));
    return mix(mix(a, b, f.x), mix(c, d, f.x), f.y);
}
void main() {
    vec2 p = region_origin + v_coords * quad_size;
    vec2 d = p - particle_centre;
    float squeeze = max(abs(particle_flip), 0.08);
    vec2 extent = vec2(particle_extent.x * squeeze, particle_extent.y);
    vec2 q = vec2(dot(d, particle_axis), dot(d, vec2(-particle_axis.y, particle_axis.x))) / extent;
    float r = length(q);
    vec3 own = particle_colour.rgb;
    if (linear_scene > 0.5) own = vec3(canonical_srgb(own.r), canonical_srgb(own.g), canonical_srgb(own.b));
    float back = mix(0.78, 1.0, step(0.0, particle_flip));
    float tumble = tumble_shade > 0.5 ? (0.72 + 0.28 * abs(particle_flip)) * back : 1.0;
    vec2 inner = sprite_size - vec2(2.0);
    vec2 p_tex = clamp((q * 0.5 + vec2(0.5)) * inner + vec2(1.0), vec2(0.5), sprite_size - vec2(0.5));
    vec4 t = sample_sprite(p_tex);
    vec3 body_rgb = min(
        (own * t.r + vec3(1.0, 0.96, 0.86) * t.g + vec3(0.06, 0.05, 0.08) * t.b) * tumble,
        vec3(t.a)
    );
    vec4 body = vec4(body_rgb, t.a) * particle_colour.a;
    float fade = 1.0 - clamp(r * 0.5, 0.0, 1.0);
    float halo = particle_glow * fade * fade * 0.6;
    vec4 light = vec4(own * halo, halo) * particle_colour.a;
    gl_FragColor = (body + light * (1.0 - body.a)) * alpha;
}
"#;

pub(super) const PARTICLE_SPRITE_UNIFORMS: [(&str, UniformType); 11] = [
    ("linear_scene", UniformType::_1f),
    ("region_origin", UniformType::_2f),
    ("quad_size", UniformType::_2f),
    ("particle_centre", UniformType::_2f),
    ("particle_axis", UniformType::_2f),
    ("particle_extent", UniformType::_2f),
    ("particle_flip", UniformType::_1f),
    ("particle_colour", UniformType::_4f),
    ("particle_glow", UniformType::_1f),
    ("sprite_size", UniformType::_2f),
    ("tumble_shade", UniformType::_1f),
];

pub(super) const PARTICLE_MAIN: &str = r#"
uniform float linear_scene;
float srgb_forward(float x) { return x <= 0.04045 ? x/12.92 : pow((x+0.055)/1.055,2.4); }
float canonical_srgb(float x) {
    float p=clamp(x,0.0,1.0)*4095.0;float lo=floor(p);
    float a=floor(srgb_forward(lo/4095.0)*65535.0+0.5)/65535.0;
    float b=floor(srgb_forward(min(lo+1.0,4095.0)/4095.0)*65535.0+0.5)/65535.0;
    return mix(a,b,p-lo);
}
uniform vec2 region_origin;
uniform vec2 particle_centre;
uniform vec2 particle_axis;
uniform vec2 particle_extent;
uniform float particle_flip;
uniform vec4 particle_colour;
uniform float particle_glow;
uniform float particle_sprite;
uniform float particle_variant;
float cover(float d, float aa) { return clamp(0.5 - d / aa, 0.0, 1.0); }
float zed_segment(vec2 p, vec2 a, vec2 b) {
    vec2 along = p - a;
    vec2 way = b - a;
    float share = clamp(dot(along, way) / dot(way, way), 0.0, 1.0);
    return length(along - way * share);
}
void main() {
    vec2 p = region_origin + v_coords * size;
    vec2 d = p - particle_centre;
    float squeeze = max(abs(particle_flip), 0.08);
    vec2 extent = vec2(particle_extent.x * squeeze, particle_extent.y);
    vec2 q = vec2(dot(d, particle_axis), dot(d, vec2(-particle_axis.y, particle_axis.x))) / extent;
    float aa = 1.0 / max(min(extent.x, extent.y), 0.5);
    float r = length(q);
    float theta = r < 0.00001 ? 0.0 : atan(q.y, q.x);
    vec3 own = particle_colour.rgb;
    if (linear_scene > 0.5) own = vec3(canonical_srgb(own.r), canonical_srgb(own.g), canonical_srgb(own.b));
    vec3 rgb = own;
    float a = 0.0;
    float back = mix(0.78, 1.0, step(0.0, particle_flip));
    if (particle_sprite < 0.5) {
        a = 1.0 - smoothstep(0.55, 1.0, r);
    } else if (particle_sprite < 1.5) {
        float tail = clamp((q.x + 1.0) * 0.5, 0.0, 1.0);
        a = (1.0 - smoothstep(0.0, 1.0, abs(q.y))) * tail * tail * cover(abs(q.x) - 1.0, aa);
        rgb = mix(rgb, vec3(1.0), 0.6 * (1.0 - smoothstep(0.0, 0.5, abs(q.y))) * tail);
    } else if (particle_sprite < 2.5) {
        a = cover(max(abs(q.x), abs(q.y)) - 1.0, aa);
    } else if (particle_sprite < 3.5) {
        float slope = (particle_variant - 0.5) * 0.5;
        float e = max(abs(q.x) - 1.0, abs(q.y) - (0.7 + slope * q.x));
        e = max(e, (q.x + q.y - 1.3 + 0.4 * particle_variant) * 0.7071067811865476);
        a = cover(e, aa);
        rgb *= back;
    } else if (particle_sprite < 4.5) {
        float reach = 0.78 + 0.16 * sin(3.0 * theta + 6.283185307179586 * particle_variant)
            + 0.06 * sin(7.0 * theta + 3.0 * particle_variant);
        a = cover(r - reach, aa);
        rgb *= back;
    } else if (particle_sprite < 5.5) {
        float core = 1.0 - smoothstep(0.25, 0.6, r);
        a = 1.0 - smoothstep(0.45, 1.0, r);
        rgb = mix(rgb, vec3(1.0, 0.96, 0.85), 0.7 * core);
    } else if (particle_sprite < 6.5) {
        float spike = abs(cos(2.5 * theta));
        a = cover(r - (0.42 + 0.58 * spike * spike), aa);
    } else if (particle_sprite < 7.5) {
        float rim = 1.0 - smoothstep(0.0, 0.1 + aa, abs(r - 0.88));
        float shine = 1.0 - smoothstep(0.0, 0.25, length(q - vec2(-0.35, -0.38)));
        a = max(max(0.85 * rim, 0.14), 0.9 * shine) * cover(r - 1.0, aa);
        rgb = mix(rgb, vec3(1.0), shine);
    } else if (particle_sprite < 8.5) {
        a = cover(max(abs(q.x) - 1.0, abs(q.y) - 0.5), aa);
        rgb *= 0.6 + 0.4 * abs(particle_flip);
    } else if (particle_sprite < 9.5) {
        a = cover(abs(r - 0.82) - 0.12, aa);
    } else if (particle_sprite < 10.5) {
        float d = min(min(zed_segment(q, vec2(-0.62, -0.72), vec2(0.62, -0.72)),
            zed_segment(q, vec2(-0.62, 0.72), vec2(0.62, 0.72))),
            zed_segment(q, vec2(0.62, -0.72), vec2(-0.62, 0.72)));
        a = cover(d - 0.2, aa);
    } else {
        float aspect = 0.72 + 0.16 * particle_variant;
        float inv_aspect = 1.0 / aspect;
        float norm = sqrt(inv_aspect * inv_aspect + 1.0);
        float d_prism = (abs(q.x) * inv_aspect + abs(q.y) - 0.96) / norm;
        float fx = smoothstep(-0.06, 0.06, q.x);
        float fy = smoothstep(-0.06, 0.06, q.y);
        float lit = (1.0 - fx) * (1.0 - fy);
        float shade = fx * fy;
        float glint = 1.0 - smoothstep(0.0, 0.34, length(q - vec2(-0.14, -0.22)));
        float lead = smoothstep(-0.20, -0.04, d_prism);
        float tumble = (0.72 + 0.28 * abs(particle_flip)) * back;
        rgb *= (1.0 - 0.34 * shade) * tumble;
        rgb = mix(rgb, vec3(1.0, 0.96, 0.86), clamp(0.32 * lit + 0.55 * glint, 0.0, 0.85));
        rgb = mix(rgb, rgb * 0.28 + vec3(0.06, 0.05, 0.08), 0.75 * lead);
        a = cover(d_prism, aa);
    }
    float fade = 1.0 - clamp(r * 0.5, 0.0, 1.0);
    float halo = particle_glow * fade * fade * 0.6;
    vec4 body = vec4(rgb * a, a) * particle_colour.a;
    vec4 light = vec4(own * halo, halo) * particle_colour.a;
    gl_FragColor = (body + light * (1.0 - body.a)) * alpha;
}
"#;

pub(super) const PARTICLE_UNIFORMS: [(&str, UniformType); 10] = [
    ("linear_scene", UniformType::_1f),
    ("region_origin", UniformType::_2f),
    ("particle_centre", UniformType::_2f),
    ("particle_axis", UniformType::_2f),
    ("particle_extent", UniformType::_2f),
    ("particle_flip", UniformType::_1f),
    ("particle_colour", UniformType::_4f),
    ("particle_glow", UniformType::_1f),
    ("particle_sprite", UniformType::_1f),
    ("particle_variant", UniformType::_1f),
];

/// Every particle of `layer` among `particles` that reaches `grid`'s output,
/// front to back, as quads of `program` (or `sprite_program` for custom sprites).
pub(in crate::compositor) fn particle_elements(
    particles: &[Particle],
    layer: ParticleLayer,
    grid: scene::OutputGrid,
    program: &GlesPixelProgram,
    sprite_program: Option<&GlesTexProgram>,
    custom_sprites: &HashMap<u64, PreparedCustomParticleSprite>,
) -> Vec<GpuRenderElement> {
    let scale = f64::from(grid.scale_percent) / 100.0 / f64::from(SCENE_UNITS_PER_PIXEL);
    let origin = [
        f64::from(grid.rectangle.x) * f64::from(SCENE_UNITS_PER_PIXEL),
        f64::from(grid.rectangle.y) * f64::from(SCENE_UNITS_PER_PIXEL),
    ];
    let linear = if managed::active() { 1.0 } else { 0.0 };
    particles
        .iter()
        .filter(|particle| particle.layer == layer && particle.rgba[3] > 0.0)
        .filter_map(|particle| {
            let centre = [
                (particle.centre[0] - origin[0]) * scale,
                (particle.centre[1] - origin[1]) * scale,
            ];
            let reach = particle.reach().map(|reach| reach * scale + 1.0);
            let x = (centre[0] - reach[0]).floor().max(0.0) as i32;
            let y = (centre[1] - reach[1]).floor().max(0.0) as i32;
            let right = (centre[0] + reach[0])
                .ceil()
                .min(f64::from(grid.device_width)) as i32;
            let bottom = (centre[1] + reach[1])
                .ceil()
                .min(f64::from(grid.device_height)) as i32;
            if right <= x || bottom <= y {
                return None;
            }
            if let Some(sprite_id) = particle.custom_sprite {
                let sprite_program = sprite_program?;
                let prepared = custom_sprites.get(&sprite_id)?;
                let uniforms = vec![
                    Uniform::new("linear_scene", linear),
                    Uniform::new("region_origin", [x as f32, y as f32]),
                    Uniform::new("quad_size", [(right - x) as f32, (bottom - y) as f32]),
                    Uniform::new("particle_centre", centre.map(|value| value as f32)),
                    Uniform::new("particle_axis", particle.axis.map(|value| value as f32)),
                    Uniform::new(
                        "particle_extent",
                        [
                            (particle.length / 2.0 * scale) as f32,
                            (particle.size / 2.0 * scale) as f32,
                        ],
                    ),
                    Uniform::new("particle_flip", particle.flip as f32),
                    Uniform::new("particle_colour", particle.rgba.map(|value| value as f32)),
                    Uniform::new("particle_glow", particle.glow as f32),
                    Uniform::new(
                        "sprite_size",
                        [prepared.width as f32, prepared.height as f32],
                    ),
                    Uniform::new(
                        "tumble_shade",
                        if prepared.tumble_shade { 1.0 } else { 0.0 },
                    ),
                ];
                return Some(GpuRenderElement {
                    id: Id::new(),
                    rectangle: SmithayRectangle::new((x, y).into(), (right - x, bottom - y).into()),
                    program: GpuProgram::CustomParticle(
                        prepared.texture.clone(),
                        sprite_program.clone(),
                    ),
                    pass: crate::performance::GpuPass::Particles,
                    uniforms,
                    clip: Vec::new(),
                    damage: None,
                });
            }
            let uniforms = vec![
                Uniform::new("linear_scene", linear),
                Uniform::new("region_origin", [x as f32, y as f32]),
                Uniform::new("particle_centre", centre.map(|value| value as f32)),
                Uniform::new("particle_axis", particle.axis.map(|value| value as f32)),
                Uniform::new(
                    "particle_extent",
                    [
                        (particle.length / 2.0 * scale) as f32,
                        (particle.size / 2.0 * scale) as f32,
                    ],
                ),
                Uniform::new("particle_flip", particle.flip as f32),
                Uniform::new("particle_colour", particle.rgba.map(|value| value as f32)),
                Uniform::new("particle_glow", particle.glow as f32),
                Uniform::new("particle_sprite", particle.sprite.number() as f32),
                Uniform::new("particle_variant", particle.variant as f32),
            ];
            Some(GpuRenderElement {
                id: Id::new(),
                rectangle: SmithayRectangle::new((x, y).into(), (right - x, bottom - y).into()),
                program: GpuProgram::Box(program.clone()),
                pass: crate::performance::GpuPass::Particles,
                uniforms,
                clip: Vec::new(),
                damage: None,
            })
        })
        .collect()
}
