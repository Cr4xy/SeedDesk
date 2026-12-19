//! A lava lamp on a shag carpet (`lava.glsl`): six blobs drifting, merging
//! and parting, sunbeams slanting over them, and the carpet's pile.

use super::{colour_at, hash, mix3, Definition, Point};
use crate::appearance::effect::{smoothstep, Kind, Parameter};

pub(super) const BACKGROUND: Definition = Definition {
    name: "lava",
    about: "Lava-lamp blobs drifting over a shag carpet, with slanting sunbeams.",
    parameters: &[
        Parameter {
            name: "blob",
            kind: Kind::Colour,
            reshapes: false,
        },
        // The colour of its rim and of the glow around it.
        Parameter {
            name: "glow",
            kind: Kind::Colour,
            reshapes: false,
        },
        // A blob's radius, as a part of the display's height.
        Parameter {
            name: "size",
            kind: Kind::Number {
                least: 0.04,
                most: 0.2,
            },
            reshapes: false,
        },
        // How fast the blobs drift: at 1, one of them crosses the display in
        // about three minutes; at 0 they stand still.
        Parameter {
            name: "speed",
            kind: Kind::Number {
                least: 0.0,
                most: 3.0,
            },
            reshapes: false,
        },
        Parameter {
            name: "beams",
            kind: Kind::Number {
                least: 0.0,
                most: 0.3,
            },
            reshapes: false,
        },
        Parameter {
            name: "shag",
            kind: Kind::Number {
                least: 0.0,
                most: 0.12,
            },
            reshapes: false,
        },
    ],
    template: include_str!("lava.glsl"),
    draw,
    moves: |values, _| values[7] > 0.0,
    pace_millis: 125,
};

fn draw(point: Point, values: &[f32]) -> [f32; 3] {
    let (blob, glow) = (colour_at(values, 0), colour_at(values, 3));
    let (size, speed, beams, shag) = (values[6], values[7], values[8], values[9]);
    let (uv, display) = (point.uv, point.size);
    let px = [uv[0] * display[0], uv[1] * display[1]];
    let t = point.time * speed;
    let aspect = display[0] / display[1];
    let p = [uv[0] * aspect, uv[1]];
    let mut field = 0.0;
    for index in 0..6_u8 {
        let k = f32::from(index);
        let centre = [
            aspect * (0.5 + 0.42 * (t * (0.010 + 0.004 * k) + k * 1.7).sin()),
            0.5 + 0.4 * (t * (0.016 + 0.003 * k) + k * 2.9).sin(),
        ];
        let d = [p[0] - centre[0], p[1] - centre[1]];
        field += size * size / (d[0] * d[0] + d[1] * d[1]).max(0.0001);
    }
    let mut c = point.base;
    let body = smoothstep(0.85, 1.15, field);
    let lava = mix3(glow, blob, smoothstep(1.0, 3.0, field));
    c = mix3(c, glow, 0.22 * smoothstep(0.35, 1.0, field) * (1.0 - body));
    c = mix3(c, lava, 0.9 * body);
    let a = uv[0] * aspect * 0.7 + uv[1];
    let wave = 0.5 + 0.5 * (a * 7.0 + (a * 2.3).sin() * 1.6 - t * 0.02).sin();
    let wave2 = wave * wave;
    let wave4 = wave2 * wave2;
    let beam = wave4 * wave4;
    c = c.map(|channel| channel + (1.0 - channel) * beams * beam * (1.0 - 0.6 * uv[1]));
    if !point.specks {
        return c;
    }
    let pile = hash([(px[0] / 3.0).floor(), (px[1] / 3.0).floor()]) - 0.5;
    c.map(|channel| channel * (1.0 + shag * pile))
}
