//! Renders single particle snapshots while simulation stays in the broker
//! (src/compositor/rendering/particles.rs). Must match the broker's sprite arithmetic; uniforms
//! encode the particle centre relative to the pass bounds' top-left.

use seeddesk_scene::{MaterialInput, NodeKind, RectF, ResourceId};

use super::{mix, sstep, stepf, Rgba8Texels};

pub(super) const WGSL: &str = r#"
fn cover(d: f32, aa: f32) -> f32 {
    return clamp(0.5 - d / aa, 0.0, 1.0);
}

fn zed_segment(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>) -> f32 {
    let along = p - a;
    let way = b - a;
    let share = clamp(dot(along, way) / dot(way, way), 0.0, 1.0);
    return length(along - way * share);
}

@fragment
fn fs_effect(input: EffectOut) -> @location(0) vec4<f32> {
    let p = input.position.xy;
    if clipped(p) {
        discard;
    }
    let centre = fx.rect.xy + fx.params[0].xy;
    let axis = fx.params[0].zw;
    let flip = fx.params[1].z;
    let halo_glow = fx.params[1].w;
    let colour = fx.params[2];
    let sprite = fx.params[3].x;
    let variant = fx.params[3].y;
    let is_custom = fx.params[3].z;
    let tumble_shade = fx.params[3].w;
    let d = p - centre;
    let squeeze = max(abs(flip), 0.08);
    let extent = vec2<f32>(fx.params[1].x * squeeze, fx.params[1].y);
    let q = vec2<f32>(dot(d, axis), dot(d, vec2<f32>(-axis.y, axis.x))) / extent;
    let aa = 1.0 / max(min(extent.x, extent.y), 0.5);
    let r = length(q);
    let own = colour.rgb;
    let back = mix(0.78, 1.0, stepf(0.0, flip));
    if is_custom > 0.5 {
        if fx.source.x < 3.5 || fx.source.y < 3.5 {
            return vec4<f32>(0.0);
        }
        let inner = fx.source.xy - vec2<f32>(2.0);
        let p_tex = clamp(
            (q * 0.5 + vec2<f32>(0.5)) * inner + vec2<f32>(1.0),
            vec2<f32>(0.5),
            fx.source.xy - vec2<f32>(0.5)
        );
        let t = bilinear(p_tex, false);
        let tumble = select(1.0, (0.72 + 0.28 * abs(flip)) * back, tumble_shade > 0.5);
        let body_rgb = min(
            (own * t.r + vec3<f32>(1.0, 0.96, 0.86) * t.g + vec3<f32>(0.06, 0.05, 0.08) * t.b) * tumble,
            vec3<f32>(t.a)
        );
        let body = vec4<f32>(body_rgb, t.a) * colour.a;
        let fade = 1.0 - clamp(r * 0.5, 0.0, 1.0);
        let halo = halo_glow * fade * fade * 0.6;
        let light = vec4<f32>(own * halo, halo) * colour.a;
        return written_premul((body + light * (1.0 - body.a)) * clamp(fx.clock.z, 0.0, 1.0));
    }
    var theta = 0.0;
    if r >= 0.00001 {
        theta = atan2(q.y, q.x);
    }
    var rgb = own;
    var a = 0.0;
    if sprite < 0.5 {
        a = 1.0 - sstep(0.55, 1.0, r);
    } else if sprite < 1.5 {
        let tail = clamp((q.x + 1.0) * 0.5, 0.0, 1.0);
        a = (1.0 - sstep(0.0, 1.0, abs(q.y))) * tail * tail * cover(abs(q.x) - 1.0, aa);
        rgb = mix(rgb, vec3<f32>(1.0), 0.6 * (1.0 - sstep(0.0, 0.5, abs(q.y))) * tail);
    } else if sprite < 2.5 {
        a = cover(max(abs(q.x), abs(q.y)) - 1.0, aa);
    } else if sprite < 3.5 {
        let slope = (variant - 0.5) * 0.5;
        var e = max(abs(q.x) - 1.0, abs(q.y) - (0.7 + slope * q.x));
        e = max(e, (q.x + q.y - 1.3 + 0.4 * variant) * 0.7071067811865476);
        a = cover(e, aa);
        rgb = rgb * back;
    } else if sprite < 4.5 {
        let reach = 0.78 + 0.16 * sin(3.0 * theta + 6.283185307179586 * variant)
            + 0.06 * sin(7.0 * theta + 3.0 * variant);
        a = cover(r - reach, aa);
        rgb = rgb * back;
    } else if sprite < 5.5 {
        let core = 1.0 - sstep(0.25, 0.6, r);
        a = 1.0 - sstep(0.45, 1.0, r);
        rgb = mix(rgb, vec3<f32>(1.0, 0.96, 0.85), 0.7 * core);
    } else if sprite < 6.5 {
        let spike = abs(cos(2.5 * theta));
        a = cover(r - (0.42 + 0.58 * spike * spike), aa);
    } else if sprite < 7.5 {
        let rim = 1.0 - sstep(0.0, 0.1 + aa, abs(r - 0.88));
        let shine = 1.0 - sstep(0.0, 0.25, length(q - vec2<f32>(-0.35, -0.38)));
        a = max(max(0.85 * rim, 0.14), 0.9 * shine) * cover(r - 1.0, aa);
        rgb = mix(rgb, vec3<f32>(1.0), shine);
    } else if sprite < 8.5 {
        a = cover(max(abs(q.x) - 1.0, abs(q.y) - 0.5), aa);
        rgb = rgb * (0.6 + 0.4 * abs(flip));
    } else if sprite < 9.5 {
        a = cover(abs(r - 0.82) - 0.12, aa);
    } else if sprite < 10.5 {
        let dz = min(
            min(
                zed_segment(q, vec2<f32>(-0.62, -0.72), vec2<f32>(0.62, -0.72)),
                zed_segment(q, vec2<f32>(-0.62, 0.72), vec2<f32>(0.62, 0.72))
            ),
            zed_segment(q, vec2<f32>(0.62, -0.72), vec2<f32>(-0.62, 0.72))
        );
        a = cover(dz - 0.2, aa);
    } else {
        let aspect = 0.72 + 0.16 * variant;
        let inv_aspect = 1.0 / aspect;
        let norm = sqrt(inv_aspect * inv_aspect + 1.0);
        let d_prism = (abs(q.x) * inv_aspect + abs(q.y) - 0.96) / norm;
        let fx = sstep(-0.06, 0.06, q.x);
        let fy = sstep(-0.06, 0.06, q.y);
        let lit = (1.0 - fx) * (1.0 - fy);
        let shade = fx * fy;
        let glint = 1.0 - sstep(0.0, 0.34, length(q - vec2<f32>(-0.14, -0.22)));
        let lead = sstep(-0.20, -0.04, d_prism);
        let tumble = (0.72 + 0.28 * abs(flip)) * back;
        rgb = rgb * ((1.0 - 0.34 * shade) * tumble);
        rgb = mix(rgb, vec3<f32>(1.0, 0.96, 0.86), clamp(0.32 * lit + 0.55 * glint, 0.0, 0.85));
        rgb = mix(rgb, rgb * 0.28 + vec3<f32>(0.06, 0.05, 0.08), 0.75 * lead);
        a = cover(d_prism, aa);
    }
    let fade = 1.0 - clamp(r * 0.5, 0.0, 1.0);
    let halo = halo_glow * fade * fade * 0.6;
    let body = vec4<f32>(rgb * a, a) * colour.a;
    let light = vec4<f32>(own * halo, halo) * colour.a;
    return written_premul((body + light * (1.0 - body.a)) * clamp(fx.clock.z, 0.0, 1.0));
}
"#;

/// Per-particle render state; colour is straight encoded sRGB with opacity, sprite (0..=11)
/// must stay in sync with the broker's ParticleSprite numbering, and `custom_sprite` optionally
/// binds a registered premultiplied RGBA8 custom sprite template texture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ParticleSprite {
    pub centre: [f32; 2],
    pub axis: [f32; 2],
    pub extent: [f32; 2],
    pub flip: f32,
    pub colour: [f32; 4],
    pub glow: f32,
    pub sprite: u8,
    pub variant: f32,
    pub custom_sprite: Option<ResourceId>,
    pub tumble_shade: bool,
}

impl ParticleSprite {
    /// How far from its centre, either way, it draws anything: its halo
    /// fades out at twice its extent.
    pub fn reach(&self) -> f32 {
        2.0 * self.extent[0].max(self.extent[1]) + 1.0
    }

    pub fn bounds(&self) -> RectF {
        let reach = self.reach();
        RectF::new(
            self.centre[0] - reach,
            self.centre[1] - reach,
            reach * 2.0,
            reach * 2.0,
        )
    }

    pub fn uniforms(&self, origin: [f32; 2]) -> [f32; 16] {
        [
            self.centre[0] - origin[0],
            self.centre[1] - origin[1],
            self.axis[0],
            self.axis[1],
            self.extent[0],
            self.extent[1],
            self.flip,
            self.glow,
            self.colour[0],
            self.colour[1],
            self.colour[2],
            self.colour[3],
            f32::from(self.sprite),
            self.variant,
            if self.custom_sprite.is_some() {
                1.0
            } else {
                0.0
            },
            if self.tumble_shade { 1.0 } else { 0.0 },
        ]
    }
}

pub fn particle_node(particle: &ParticleSprite) -> NodeKind {
    let bounds = particle.bounds();
    NodeKind::MaterialPass {
        bounds,
        shader_id: super::BuiltinEffect::Particles.shader_id(),
        uniforms: particle.uniforms([bounds.x, bounds.y]),
        inputs: particle
            .custom_sprite
            .into_iter()
            .map(MaterialInput::Resource)
            .collect(),
        ping_pong_id: None,
        quality_cost: 0,
    }
}

fn cover(d: f32, aa: f32) -> f32 {
    (0.5 - d / aa).clamp(0.0, 1.0)
}

/// What the particle with uniforms `v`, its centre at `centre`, draws at
/// pixel centre `p`, premultiplied: the WGSL fragment stage (built-in sprites).
#[cfg(test)]
pub(crate) fn shade_pixel(v: &[f32; 16], centre: [f32; 2], p: [f32; 2]) -> [f32; 4] {
    shade_pixel_with_sprite(v, centre, p, None)
}

/// Like [`shade_pixel`], sampling `custom_sprite` when `v[14] > 0.5`.
pub(crate) fn shade_pixel_with_sprite(
    v: &[f32; 16],
    centre: [f32; 2],
    p: [f32; 2],
    custom_sprite: Option<Rgba8Texels<'_>>,
) -> [f32; 4] {
    let axis = [v[2], v[3]];
    let (flip, halo_glow) = (v[6], v[7]);
    let colour = [v[8], v[9], v[10], v[11]];
    let (sprite, variant, is_custom, tumble_shade) = (v[12], v[13], v[14], v[15]);
    let d = [p[0] - centre[0], p[1] - centre[1]];
    let squeeze = flip.abs().max(0.08);
    let extent = [v[4] * squeeze, v[5]];
    let q = [
        (d[0] * axis[0] + d[1] * axis[1]) / extent[0],
        (d[0] * -axis[1] + d[1] * axis[0]) / extent[1],
    ];
    let aa = 1.0 / extent[0].min(extent[1]).max(0.5);
    let r = (q[0] * q[0] + q[1] * q[1]).sqrt();
    let own = [colour[0], colour[1], colour[2]];
    let back = mix(0.78, 1.0, stepf(0.0, flip));
    if is_custom > 0.5 {
        let Some(tex) = custom_sprite.filter(|tex| tex.width >= 4 && tex.height >= 4) else {
            return [0.0; 4];
        };
        let w = tex.width as f32;
        let h = tex.height as f32;
        let p_tex = [
            ((q[0] * 0.5 + 0.5) * (w - 2.0) + 1.0).clamp(0.5, w - 0.5),
            ((q[1] * 0.5 + 0.5) * (h - 2.0) + 1.0).clamp(0.5, h - 0.5),
        ];
        let t = tex.bilinear(p_tex);
        let tumble = if tumble_shade > 0.5 {
            (0.72 + 0.28 * flip.abs()) * back
        } else {
            1.0
        };
        let warm = [1.0_f32, 0.96, 0.86];
        let rim = [0.06_f32, 0.05, 0.08];
        let body_rgb: [f32; 3] = std::array::from_fn(|c| {
            ((own[c] * t[0] + warm[c] * t[1] + rim[c] * t[2]) * tumble).min(t[3])
        });
        let body = [body_rgb[0], body_rgb[1], body_rgb[2], t[3]].map(|c| c * colour[3]);
        let fade = 1.0 - (r * 0.5).clamp(0.0, 1.0);
        let halo = halo_glow * fade * fade * 0.6;
        let light = [own[0] * halo, own[1] * halo, own[2] * halo, halo].map(|c| c * colour[3]);
        return std::array::from_fn(|i| body[i] + light[i] * (1.0 - body[3]));
    }
    let theta = if r >= 0.00001 { q[1].atan2(q[0]) } else { 0.0 };
    let mut rgb = own;
    let lerp3 = |a: [f32; 3], b: [f32; 3], t: f32| [0, 1, 2].map(|i| mix(a[i], b[i], t));
    let a = if sprite < 0.5 {
        1.0 - sstep(0.55, 1.0, r)
    } else if sprite < 1.5 {
        let tail = ((q[0] + 1.0) * 0.5).clamp(0.0, 1.0);
        rgb = lerp3(
            rgb,
            [1.0; 3],
            0.6 * (1.0 - sstep(0.0, 0.5, q[1].abs())) * tail,
        );
        (1.0 - sstep(0.0, 1.0, q[1].abs())) * tail * tail * cover(q[0].abs() - 1.0, aa)
    } else if sprite < 2.5 {
        cover(q[0].abs().max(q[1].abs()) - 1.0, aa)
    } else if sprite < 3.5 {
        let slope = (variant - 0.5) * 0.5;
        let mut e = (q[0].abs() - 1.0).max(q[1].abs() - (0.7 + slope * q[0]));
        e = e.max((q[0] + q[1] - 1.3 + 0.4 * variant) * std::f32::consts::FRAC_1_SQRT_2);
        rgb = rgb.map(|c| c * back);
        cover(e, aa)
    } else if sprite < 4.5 {
        let reach = 0.78
            + 0.16 * (3.0 * theta + std::f32::consts::TAU * variant).sin()
            + 0.06 * (7.0 * theta + 3.0 * variant).sin();
        rgb = rgb.map(|c| c * back);
        cover(r - reach, aa)
    } else if sprite < 5.5 {
        let core = 1.0 - sstep(0.25, 0.6, r);
        rgb = lerp3(rgb, [1.0, 0.96, 0.85], 0.7 * core);
        1.0 - sstep(0.45, 1.0, r)
    } else if sprite < 6.5 {
        let spike = (2.5 * theta).cos().abs();
        cover(r - (0.42 + 0.58 * spike * spike), aa)
    } else if sprite < 7.5 {
        let rim = 1.0 - sstep(0.0, 0.1 + aa, (r - 0.88).abs());
        let sx = q[0] + 0.35;
        let sy = q[1] + 0.38;
        let shine = 1.0 - sstep(0.0, 0.25, (sx * sx + sy * sy).sqrt());
        rgb = lerp3(rgb, [1.0; 3], shine);
        (0.85 * rim).max(0.14).max(0.9 * shine) * cover(r - 1.0, aa)
    } else if sprite < 8.5 {
        rgb = rgb.map(|c| c * (0.6 + 0.4 * flip.abs()));
        cover((q[0].abs() - 1.0).max(q[1].abs() - 0.5), aa)
    } else if sprite < 9.5 {
        cover((r - 0.82).abs() - 0.12, aa)
    } else if sprite < 10.5 {
        let segment = |from: [f32; 2], to: [f32; 2]| {
            let along = [q[0] - from[0], q[1] - from[1]];
            let way = [to[0] - from[0], to[1] - from[1]];
            let share = ((along[0] * way[0] + along[1] * way[1])
                / (way[0] * way[0] + way[1] * way[1]))
                .clamp(0.0, 1.0);
            (along[0] - way[0] * share).hypot(along[1] - way[1] * share)
        };
        let dz = segment([-0.62, -0.72], [0.62, -0.72])
            .min(segment([-0.62, 0.72], [0.62, 0.72]))
            .min(segment([0.62, -0.72], [-0.62, 0.72]));
        cover(dz - 0.2, aa)
    } else {
        let aspect = 0.72 + 0.16 * variant;
        let inv_aspect = 1.0 / aspect;
        let norm = inv_aspect.hypot(1.0);
        let d_prism = (q[0].abs() * inv_aspect + q[1].abs() - 0.96) / norm;
        let fx = sstep(-0.06, 0.06, q[0]);
        let fy = sstep(-0.06, 0.06, q[1]);
        let lit = (1.0 - fx) * (1.0 - fy);
        let shade = fx * fy;
        let glint = 1.0 - sstep(0.0, 0.34, (q[0] + 0.14).hypot(q[1] + 0.22));
        let lead = sstep(-0.20, -0.04, d_prism);
        let tumble = (0.72 + 0.28 * flip.abs()) * back;
        rgb = rgb.map(|c| c * ((1.0 - 0.34 * shade) * tumble));
        rgb = lerp3(
            rgb,
            [1.0, 0.96, 0.86],
            (0.32 * lit + 0.55 * glint).clamp(0.0, 0.85),
        );
        let rim_ink = [
            rgb[0] * 0.28 + 0.06,
            rgb[1] * 0.28 + 0.05,
            rgb[2] * 0.28 + 0.08,
        ];
        rgb = lerp3(rgb, rim_ink, 0.75 * lead);
        cover(d_prism, aa)
    };
    let fade = 1.0 - (r * 0.5).clamp(0.0, 1.0);
    let halo = halo_glow * fade * fade * 0.6;
    let body = [rgb[0] * a, rgb[1] * a, rgb[2] * a, a].map(|c| c * colour[3]);
    let light = [own[0] * halo, own[1] * halo, own[2] * halo, halo].map(|c| c * colour[3]);
    std::array::from_fn(|i| body[i] + light[i] * (1.0 - body[3]))
}
