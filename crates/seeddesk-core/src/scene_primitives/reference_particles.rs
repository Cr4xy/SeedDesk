//! The broker's particle sprites, drawn on the CPU: the arithmetic of its
//! GLES program (`src/compositor/rendering/particles.rs`) in double
//! precision, which the headless tests hold the two to and the galleries
//! draw particles with.
use super::*;
use crate::desktop_protocol::{CustomParticleSprite, Particle, ParticleSprite};

fn smoothstep(edge0: f64, edge1: f64, x: f64) -> f64 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn cover(distance: f64, aa: f64) -> f64 {
    (0.5 - distance / aa).clamp(0.0, 1.0)
}

fn sample_custom_sprite(sprite: &CustomParticleSprite, q: [f64; 2]) -> [f64; 4] {
    let expected_len = (sprite.width as usize)
        .checked_mul(sprite.height as usize)
        .and_then(|pixels| pixels.checked_mul(4));
    if sprite.width < 4 || sprite.height < 4 || expected_len != Some(sprite.rgba.len()) {
        return [0.0; 4];
    }
    let w = f64::from(sprite.width);
    let h = f64::from(sprite.height);
    let p_tex = [
        ((q[0] * 0.5 + 0.5) * (w - 2.0) + 1.0).clamp(0.5, w - 0.5),
        ((q[1] * 0.5 + 0.5) * (h - 2.0) + 1.0).clamp(0.5, h - 0.5),
    ];
    let q_tex = [p_tex[0] - 0.5, p_tex[1] - 0.5];
    let lo = [q_tex[0].floor(), q_tex[1].floor()];
    let f = [q_tex[0] - lo[0], q_tex[1] - lo[1]];
    let (ix, iy) = (lo[0] as i32, lo[1] as i32);
    let (max_x, max_y) = (sprite.width as i32 - 1, sprite.height as i32 - 1);
    let stride = sprite.width as usize;
    let texel = |cx: i32, cy: i32| -> [f64; 4] {
        let x = cx.clamp(0, max_x) as usize;
        let y = cy.clamp(0, max_y) as usize;
        let idx = (y * stride + x) * 4;
        [
            f64::from(sprite.rgba[idx]) / 255.0,
            f64::from(sprite.rgba[idx + 1]) / 255.0,
            f64::from(sprite.rgba[idx + 2]) / 255.0,
            f64::from(sprite.rgba[idx + 3]) / 255.0,
        ]
    };
    let a = texel(ix, iy);
    let b = texel(ix + 1, iy);
    let c = texel(ix, iy + 1);
    let d = texel(ix + 1, iy + 1);
    std::array::from_fn(|ch| {
        let top = a[ch] * (1.0 - f[0]) + b[ch] * f[0];
        let bot = c[ch] * (1.0 - f[0]) + d[ch] * f[0];
        top * (1.0 - f[1]) + bot * f[1]
    })
}

/// What `particle` lays over the point `point` (scene units) of a canvas
/// whose pixels are `pixel` scene units across, premultiplied, in whatever
/// space `own` — the particle's colour — is given in.
#[must_use]
pub fn particle_ink(particle: &Particle, own: [f64; 3], point: [f64; 2], pixel: f64) -> [f64; 4] {
    particle_ink_with_sprites(particle, own, point, pixel, &[])
}

/// Like [`particle_ink`], resolving any [`Particle::custom_sprite`] against `sprites`.
#[must_use]
pub fn particle_ink_with_sprites(
    particle: &Particle,
    own: [f64; 3],
    point: [f64; 2],
    pixel: f64,
    sprites: &[CustomParticleSprite],
) -> [f64; 4] {
    let d = [point[0] - particle.centre[0], point[1] - particle.centre[1]];
    let squeeze = particle.flip.abs().max(0.08);
    let extent = [
        particle.length / 2.0 * squeeze / pixel,
        particle.size / 2.0 / pixel,
    ];
    let [ax, ay] = particle.axis;
    let q = [
        (d[0] * ax + d[1] * ay) / pixel / extent[0],
        (d[0] * -ay + d[1] * ax) / pixel / extent[1],
    ];
    let aa = 1.0 / extent[0].min(extent[1]).max(0.5);
    let r = q[0].hypot(q[1]);
    let back = if particle.flip >= 0.0 { 1.0 } else { 0.78 };
    let opacity = particle.rgba[3];
    if let Some(sprite_id) = particle.custom_sprite {
        let Some(custom) = sprites.iter().find(|candidate| candidate.id == sprite_id) else {
            return [0.0; 4];
        };
        let t = sample_custom_sprite(custom, q);
        let tumble = if custom.tumble_shade {
            (0.72 + 0.28 * particle.flip.abs()) * back
        } else {
            1.0
        };
        let warm = [1.0, 0.96, 0.86];
        let rim = [0.06, 0.05, 0.08];
        let body_rgb: [f64; 3] = std::array::from_fn(|c| {
            ((own[c] * t[0] + warm[c] * t[1] + rim[c] * t[2]) * tumble).min(t[3])
        });
        let body = [body_rgb[0], body_rgb[1], body_rgb[2], t[3]].map(|c| c * opacity);
        let fade = 1.0 - (r * 0.5).clamp(0.0, 1.0);
        let halo = particle.glow * fade * fade * 0.6;
        let light = [own[0] * halo, own[1] * halo, own[2] * halo, halo].map(|c| c * opacity);
        return std::array::from_fn(|c| body[c] + light[c] * (1.0 - body[3]));
    }
    let theta = if r < 0.00001 { 0.0 } else { q[1].atan2(q[0]) };
    let mut rgb = own;
    let toward = |rgb: [f64; 3], to: [f64; 3], share: f64| {
        std::array::from_fn::<f64, 3, _>(|c| rgb[c] + (to[c] - rgb[c]) * share)
    };
    let a = match particle.sprite {
        ParticleSprite::Dot => 1.0 - smoothstep(0.55, 1.0, r),
        ParticleSprite::Spark => {
            let tail = ((q[0] + 1.0) * 0.5).clamp(0.0, 1.0);
            rgb = toward(
                rgb,
                [1.0; 3],
                0.6 * (1.0 - smoothstep(0.0, 0.5, q[1].abs())) * tail,
            );
            (1.0 - smoothstep(0.0, 1.0, q[1].abs())) * tail * tail * cover(q[0].abs() - 1.0, aa)
        }
        ParticleSprite::Pixel => cover(q[0].abs().max(q[1].abs()) - 1.0, aa),
        ParticleSprite::Scrap => {
            let slope = (particle.variant - 0.5) * 0.5;
            let e = (q[0].abs() - 1.0).max(q[1].abs() - (0.7 + slope * q[0]));
            let e = e.max(
                (q[0] + q[1] - 1.3 + 0.4 * particle.variant) * std::f64::consts::FRAC_1_SQRT_2,
            );
            rgb = rgb.map(|c| c * back);
            cover(e, aa)
        }
        ParticleSprite::Ash => {
            let reach = 0.78
                + 0.16 * (3.0 * theta + std::f64::consts::TAU * particle.variant).sin()
                + 0.06 * (7.0 * theta + 3.0 * particle.variant).sin();
            rgb = rgb.map(|c| c * back);
            cover(r - reach, aa)
        }
        ParticleSprite::Ember => {
            let core = 1.0 - smoothstep(0.25, 0.6, r);
            rgb = toward(rgb, [1.0, 0.96, 0.85], 0.7 * core);
            1.0 - smoothstep(0.45, 1.0, r)
        }
        ParticleSprite::Star => {
            let spike = (2.5 * theta).cos().abs();
            cover(r - (0.42 + 0.58 * spike * spike), aa)
        }
        ParticleSprite::Bubble => {
            let rim = 1.0 - smoothstep(0.0, 0.1 + aa, (r - 0.88).abs());
            let shine = 1.0 - smoothstep(0.0, 0.25, (q[0] + 0.35).hypot(q[1] + 0.38));
            rgb = toward(rgb, [1.0; 3], shine);
            (0.85 * rim).max(0.14).max(0.9 * shine) * cover(r - 1.0, aa)
        }
        ParticleSprite::Confetti => {
            rgb = rgb.map(|c| c * (0.6 + 0.4 * particle.flip.abs()));
            cover((q[0].abs() - 1.0).max(q[1].abs() - 0.5), aa)
        }
        ParticleSprite::Ring => cover((r - 0.82).abs() - 0.12, aa),
        ParticleSprite::Zed => {
            // Two bars joined by the diagonal from the top one's right end
            // to the bottom one's left, a stroke a fifth of the size thick.
            let segment = |from: [f64; 2], to: [f64; 2]| {
                let along = [q[0] - from[0], q[1] - from[1]];
                let way = [to[0] - from[0], to[1] - from[1]];
                let share = ((along[0] * way[0] + along[1] * way[1])
                    / (way[0] * way[0] + way[1] * way[1]))
                    .clamp(0.0, 1.0);
                (along[0] - way[0] * share).hypot(along[1] - way[1] * share)
            };
            let distance = segment([-0.62, -0.72], [0.62, -0.72])
                .min(segment([-0.62, 0.72], [0.62, 0.72]))
                .min(segment([0.62, -0.72], [-0.62, 0.72]));
            cover(distance - 0.2, aa)
        }
        ParticleSprite::Prism => {
            let aspect = 0.72 + 0.16 * particle.variant;
            let inv_aspect = 1.0 / aspect;
            let norm = inv_aspect.hypot(1.0);
            let d_prism = (q[0].abs() * inv_aspect + q[1].abs() - 0.96) / norm;
            let fx = smoothstep(-0.06, 0.06, q[0]);
            let fy = smoothstep(-0.06, 0.06, q[1]);
            let lit = (1.0 - fx) * (1.0 - fy);
            let shade = fx * fy;
            let glint = 1.0 - smoothstep(0.0, 0.34, (q[0] + 0.14).hypot(q[1] + 0.22));
            let lead = smoothstep(-0.20, -0.04, d_prism);
            let tumble = (0.72 + 0.28 * particle.flip.abs()) * back;
            rgb = rgb.map(|c| c * ((1.0 - 0.34 * shade) * tumble));
            rgb = toward(
                rgb,
                [1.0, 0.96, 0.86],
                (0.32 * lit + 0.55 * glint).clamp(0.0, 0.85),
            );
            let rim_ink = [
                rgb[0] * 0.28 + 0.06,
                rgb[1] * 0.28 + 0.05,
                rgb[2] * 0.28 + 0.08,
            ];
            rgb = toward(rgb, rim_ink, 0.75 * lead);
            cover(d_prism, aa)
        }
    };
    let fade = 1.0 - (r * 0.5).clamp(0.0, 1.0);
    let halo = particle.glow * fade * fade * 0.6;
    let body = [rgb[0] * a, rgb[1] * a, rgb[2] * a, a].map(|c| c * opacity);
    let light = [own[0] * halo, own[1] * halo, own[2] * halo, halo].map(|c| c * opacity);
    std::array::from_fn(|c| body[c] + light[c] * (1.0 - body[3]))
}

/// The canvas pixels `particle`'s quad reaches: left, top, right and bottom,
/// right and bottom exclusive.
fn reached(canvas: &RgbaCanvas<'_>, particle: &Particle) -> [u32; 4] {
    let pixel = canvas.pixel_width();
    let reach = particle.reach();
    let to_pixel = |value: f64, origin: i32| (value - f64::from(origin)) / pixel;
    let clamp = |value: f64, size: u32| value.clamp(0.0, f64::from(size)) as u32;
    [
        clamp(
            (to_pixel(particle.centre[0] - reach[0], canvas.viewport.x) - 1.0).floor(),
            canvas.size[0],
        ),
        clamp(
            (to_pixel(particle.centre[1] - reach[1], canvas.viewport.y) - 1.0).floor(),
            canvas.size[1],
        ),
        clamp(
            (to_pixel(particle.centre[0] + reach[0], canvas.viewport.x) + 1.0).ceil(),
            canvas.size[0],
        ),
        clamp(
            (to_pixel(particle.centre[1] + reach[1], canvas.viewport.y) + 1.0).ceil(),
            canvas.size[1],
        ),
    ]
}

/// Draws `particles`, given front to back as a frame lists them, over the
/// canvas's encoded straight pixels, as a display drawing without colour
/// management does.
pub fn draw_particles(canvas: &mut RgbaCanvas<'_>, particles: &[Particle]) -> Result<()> {
    draw_particles_with_sprites(canvas, particles, &[])
}

/// Like [`draw_particles`], resolving [`Particle::custom_sprite`] against `sprites`.
pub fn draw_particles_with_sprites(
    canvas: &mut RgbaCanvas<'_>,
    particles: &[Particle],
    sprites: &[CustomParticleSprite],
) -> Result<()> {
    canvas.validate()?;
    let pixel = canvas.pixel_width();
    for particle in particles.iter().rev() {
        let [left, top, right, bottom] = reached(canvas, particle);
        let own = [particle.rgba[0], particle.rgba[1], particle.rgba[2]];
        for y in top..bottom {
            for x in left..right {
                let ink =
                    particle_ink_with_sprites(particle, own, canvas.position(x, y), pixel, sprites);
                let index = (y as usize * canvas.size[0] as usize + x as usize) * 4;
                let blended = over(unpremultiply(ink), read(&canvas.pixels[index..index + 4]));
                write(&mut canvas.pixels[index..index + 4], blended);
            }
        }
    }
    Ok(())
}

/// The same, composed in linear light as a colour-managed display does.
pub fn draw_particles_linear(canvas: &mut RgbaCanvas<'_>, particles: &[Particle]) -> Result<()> {
    draw_particles_linear_with_sprites(canvas, particles, &[])
}

/// Like [`draw_particles_linear`], resolving [`Particle::custom_sprite`] against `sprites`.
pub fn draw_particles_linear_with_sprites(
    canvas: &mut RgbaCanvas<'_>,
    particles: &[Particle],
    sprites: &[CustomParticleSprite],
) -> Result<()> {
    let mut light = LinearCanvas::from_srgb(canvas)?;
    let pixel = canvas.pixel_width();
    let decode = |x: f64| {
        if x <= 0.04045 {
            x / 12.92
        } else {
            ((x + 0.055) / 1.055).powf(2.4)
        }
    };
    for particle in particles.iter().rev() {
        let [left, top, right, bottom] = reached(canvas, particle);
        let own = [
            decode(particle.rgba[0]),
            decode(particle.rgba[1]),
            decode(particle.rgba[2]),
        ];
        for y in top..bottom {
            for x in left..right {
                let ink =
                    particle_ink_with_sprites(particle, own, canvas.position(x, y), pixel, sprites);
                let at = y as usize * canvas.size[0] as usize + x as usize;
                let under = light.pixels[at];
                light.pixels[at] = std::array::from_fn(|c| ink[c] + under[c] * (1.0 - ink[3]));
            }
        }
    }
    light.write_srgb(canvas.pixels)
}
