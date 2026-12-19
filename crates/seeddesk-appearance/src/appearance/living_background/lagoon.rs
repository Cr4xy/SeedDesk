//! A sunset printed in bands of colour. Only the water moves.

use super::{colour_at, hash, mix3, noise, Definition, Point};
use crate::appearance::effect::{fract, smoothstep, Kind, Parameter, CHECKED_SIZE};

pub(super) const BACKGROUND: Definition = Definition {
    name: "lagoon",
    about: "A striped sun behind three headlands, reflected on slowly rippling water.",
    parameters: &[
        Parameter {
            name: "sky",
            kind: Kind::Colour,
            reshapes: false,
        },
        Parameter {
            name: "haze",
            kind: Kind::Colour,
            reshapes: false,
        },
        Parameter {
            name: "sun",
            kind: Kind::Colour,
            reshapes: false,
        },
        Parameter {
            name: "speed",
            kind: Kind::Number {
                least: 0.0,
                most: 2.0,
            },
            reshapes: false,
        },
    ],
    template: include_str!("lagoon.glsl"),
    draw: |point, values| {
        lagoon(
            point,
            colour_at(values, 0),
            colour_at(values, 3),
            colour_at(values, 6),
            values[9],
        )
    },
    moves: |values, _| values[9] > 0.0,
    pace_millis: 125,
};

/// The software renderer and the appearance checker share this drawing.
/// The sun keeps its aspect even in portrait. The headlands use the whole
/// width so the gap between them stays open at every aspect ratio.
#[must_use]
pub fn lagoon(point: Point, sky: [f32; 3], haze: [f32; 3], sun: [f32; 3], speed: f32) -> [f32; 3] {
    let [u, y] = point.uv;
    let [width, height] = point.size;
    let aspect = width / height;
    let x = (u - 0.618) * aspect;
    let radius = 0.178 * aspect.min(1.0);
    // The ground is sampled on grids of different densities. Keep its
    // antialiasing footprint at the reference display's pixel size.
    let pixel = 1.0
        / if point.specks {
            height
        } else {
            CHECKED_SIZE[1]
        };
    let base = point.base;
    let depth = y - 0.61;
    if depth > 0.0 {
        // Increasing the wavelength and width of the broken reflection
        // towards the viewer gives the flat water a vanishing point.
        let t = point.time * speed;
        let row = depth * 270.0 / (1.0 + 3.0 * depth);
        let wave = noise([x * 16.0 + (t * 0.63 + row).sin() * 0.45, row]);
        let crest = noise([x * 29.0 - 1.2 * wave, row * 2.3 + 0.24 * (t + x).sin()]);
        let reach = (x + (wave - 0.5) * (0.09 + depth)).abs() / radius;
        let shine = 1.0 - smoothstep(0.04, 1.0 + depth, reach);
        let band = smoothstep(0.44, 0.68, crest * 0.65 + wave * 0.35);
        let water = mix3(sky, base, smoothstep(0.0, 0.42, depth) * 0.85);
        let water = mix3(
            water,
            haze,
            (0.08 + 0.24 * wave + 0.37 * shine) * (1.0 - 2.0 * depth),
        );
        return mix3(
            water,
            sun,
            shine * (0.18 + 0.82 * band) * (1.0 - 1.6 * depth),
        );
    }

    let dy = y - (0.55 - radius * 0.84);
    let distance = (x * x + dy * dy).sqrt();
    let mut colour = mix3(base, sky, smoothstep(0.0, 0.42, y));
    colour = mix3(colour, haze, smoothstep(0.23, 0.62, y));
    colour = mix3(
        colour,
        sun,
        0.32 * (1.0 - smoothstep(radius, radius * 2.35, distance)),
    );
    if point.specks {
        let cell = [u * width / 54.0, y * height / 54.0];
        let key = cell.map(f32::floor);
        let light = hash(key);
        if light > 0.61 {
            let sx = fract(cell[0]) - 0.2 - 0.6 * hash([key[0] + 3.0, key[1]]);
            let sy = fract(cell[1]) - 0.2 - 0.6 * hash([key[0], key[1] + 1.0]);
            let d = (sx * sx + sy * sy).sqrt();
            let dot = 1.0 - smoothstep(0.0, 0.036, d);
            let halo = 0.16 * (1.0 - smoothstep(0.0, 0.115, d));
            let mut star = dot.max(halo);
            if light > 0.95 {
                let ray = sx.abs().min(sy.abs()) + 0.13 * d;
                star = star.max(1.0 - smoothstep(0.0, 0.023, ray));
            }
            colour = mix3(
                colour,
                [1.0, 0.82, 0.71],
                star * light * (1.0 - smoothstep(0.16, 0.44, y)),
            );
        }
    }
    // A fine orbit and a disc with progressively wider cuts at its foot.
    let ring = 1.0 - smoothstep(0.0, pixel * 1.6, (distance - 1.22 * radius).abs());
    colour = mix3(colour, sun, ring * 0.88);
    let v = dy / radius;
    let slit = -0.05 + 0.29 * smoothstep(-0.35, 0.85, v);
    let stripe = smoothstep(slit, slit + 0.045, (fract(v * 6.0) - 0.5).abs());
    let disc = 1.0 - smoothstep(radius - pixel, radius + pixel, distance);
    let ink = mix3(sun, haze, 0.96 * smoothstep(-0.94, 0.91, v));
    colour = mix3(colour, ink, disc * stripe);

    // Even the highest possible ridge starts below this line.
    if y + pixel < 0.18 {
        return colour;
    }
    for layer in 0..3_u8 {
        let k = f32::from(layer);
        let gap = (u - 0.618 + 0.07 * (k - 1.0)).abs();
        let ridge = noise([u * (9.0 + k * 3.0), k * 8.0]) + 0.24 * noise([u * 43.0, k + 3.0]);
        let shore = 0.57 + k * 0.055 - (0.23 + ridge * 0.35) * gap.min(0.48) - 0.053 * ridge;
        let land = mix3(sky, base, 0.23 + k * 0.38);
        let mist = 0.59 * (1.0 - k * 0.5) * smoothstep(shore, 0.68, y);
        colour = mix3(
            colour,
            mix3(land, haze, mist),
            smoothstep(shore - pixel, shore + pixel, y),
        );
    }
    colour
}
