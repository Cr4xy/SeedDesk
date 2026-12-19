//! A starfield (`starfield.glsl`): three layers of stars drifting sideways
//! in parallax, twinkling slowly, over a drifting nebula, with a grid
//! running toward a glowing horizon.

use super::{colour_at, hash, mix3, noise, Definition, Point};
use crate::appearance::effect::{fract, smoothstep, Kind, Parameter};

pub(super) const BACKGROUND: Definition = Definition {
    name: "starfield",
    about: "Stars drifting past in three layers over a slow nebula and a grid horizon.",
    parameters: &[
        // The share of cells holding a star.
        Parameter {
            name: "density",
            kind: Kind::Number {
                least: 0.05,
                most: 0.6,
            },
            reshapes: false,
        },
        // How many device pixels a second the nearest stars drift.
        Parameter {
            name: "speed",
            kind: Kind::Number {
                least: 0.0,
                most: 40.0,
            },
            reshapes: false,
        },
        // How far a star dims as it twinkles, from steady to out.
        Parameter {
            name: "twinkle",
            kind: Kind::Number {
                least: 0.0,
                most: 1.0,
            },
            reshapes: false,
        },
        // The colour of the stars, the grid and its horizon.
        Parameter {
            name: "star",
            kind: Kind::Colour,
            reshapes: false,
        },
        Parameter {
            name: "nebula",
            kind: Kind::Colour,
            reshapes: false,
        },
        Parameter {
            name: "nebula_strength",
            kind: Kind::Number {
                least: 0.0,
                most: 0.6,
            },
            reshapes: false,
        },
        // How strongly the grid and the horizon glow are drawn; none at 0.
        Parameter {
            name: "horizon",
            kind: Kind::Number {
                least: 0.0,
                most: 0.6,
            },
            reshapes: false,
        },
    ],
    template: include_str!("starfield.glsl"),
    draw,
    moves: |values, _| values[1] > 0.0 || values[2] > 0.0 || values[10] > 0.0,
    pace_millis: 100,
};

/// GLSL's `mod`.
fn modulo(x: f32, y: f32) -> f32 {
    x - y * (x / y).floor()
}

fn draw(point: Point, values: &[f32]) -> [f32; 3] {
    let (density, speed, twinkle) = (values[0], values[1], values[2]);
    let (star, nebula) = (colour_at(values, 3), colour_at(values, 6));
    let (nebula_strength, horizon_strength) = (values[9], values[10]);
    let size = point.size;
    let uv = point.uv;
    let px = [uv[0] * size[0], uv[1] * size[1]];
    let t = point.time;
    let mut c = point.base;
    let q = [px[0] / size[1] * 2.5, uv[1] * 2.5];
    let drift = modulo(t * 0.004, 64.0);
    let n = 0.6 * noise([q[0] + drift, q[1]]) + 0.4 * noise([q[0] * 2.0 - drift * 2.0, q[1] * 2.0]);
    c = mix3(c, nebula, nebula_strength * smoothstep(0.45, 0.9, n));
    for index in (0..3_u8).filter(|_| point.specks) {
        let layer = f32::from(index);
        let cell = 64.0 - 18.0 * layer;
        let speed = speed / (1.0 + layer * 1.5);
        let p = [
            (px[0] + modulo(t * speed, 64.0 * cell)) / cell,
            px[1] / cell,
        ];
        let home = [p[0].floor(), p[1].floor()];
        let key = [home[0], home[1] + 97.0 * layer];
        if hash(key) < density {
            let at = [
                0.25 + 0.5 * hash([key[0] + 11.0, key[1] + 3.0]),
                0.25 + 0.5 * hash([key[0] + 5.0, key[1] + 17.0]),
            ];
            let radius = (1.2 + 1.3 * hash([key[0] + 23.0, key[1] + 29.0])) * (1.0 - 0.25 * layer);
            let d = ((p[0] - home[0] - at[0]) * cell).hypot((p[1] - home[1] - at[1]) * cell);
            let glow = 1.0 - smoothstep(0.0, radius, d);
            let phase = std::f32::consts::TAU * hash([key[0] + 41.0, key[1] + 7.0]);
            let pace = 0.4 + 0.8 * hash([key[0] + 2.0, key[1] + 59.0]);
            let shine = 1.0 - twinkle * 0.5 * (1.0 + (t * pace + phase).sin());
            c = mix3(c, star, glow * shine * (1.0 - 0.3 * layer));
        }
    }
    let horizon = 0.7;
    if point.specks && uv[1] > horizon {
        let depth = (uv[1] - horizon) / (1.0 - horizon);
        let z = 1.0 / depth.max(0.03);
        let rows = (fract(z * 0.6 - t * 0.04) - 0.5).abs();
        let row_width = (0.9 * z * z / ((1.0 - horizon) * size[1])).min(0.5);
        let across = (uv[0] - 0.5) * size[0] / size[1] * z * 1.2;
        let columns = (fract(across) - 0.5).abs();
        let column_width = (1.8 * z / size[1]).min(0.5);
        let line = (1.0 - smoothstep(0.0, row_width, 0.5 - rows))
            .max(1.0 - smoothstep(0.0, column_width, 0.5 - columns));
        c = mix3(
            c,
            star,
            horizon_strength * line * smoothstep(0.0, 0.6, depth),
        );
    }
    mix3(
        c,
        star,
        horizon_strength * 0.35 * (-(uv[1] - horizon).abs() * 60.0).exp(),
    )
}
