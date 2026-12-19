//! Film grain (`grain.glsl`): each cell of the screen lightened or darkened
//! a little, held still or drawn anew a few times a second.

use super::{exact_mod, numbers, Definition, Kind, Parameter, Point, Stage};

pub(super) const EFFECT: Definition = Definition {
    name: "grain",
    about: "Each few pixels lightened or darkened a little, as film's grain is.",
    parameters: &[
        Parameter {
            name: "strength",
            kind: Kind::Number {
                least: 0.0,
                most: 0.15,
            },
            reshapes: false,
        },
        // How many device pixels each way one cell of grain takes.
        Parameter {
            name: "size",
            kind: Kind::Whole { least: 1, most: 4 },
            reshapes: false,
        },
        // How many times a second the grain is drawn anew; nothing holds it.
        Parameter {
            name: "speed",
            kind: Kind::Number {
                least: 0.0,
                most: 3.0,
            },
            reshapes: false,
        },
    ],
    template: include_str!("grain.glsl"),
    stage: Stage::Pointwise(recolour),
    changes_per_second: |values| values[2],
    kept_still: true,
    moments,
    example,
};

/// The template's noise, in the same whole-number steps: every value below
/// 2^20, so single precision holds each exactly.
pub(super) fn noise(cell: [f32; 2], frame: f32) -> f32 {
    let mut a = exact_mod(cell[0], 1021.0);
    let mut b = exact_mod(cell[1], 1019.0);
    let g = exact_mod(frame, 1013.0);
    a = exact_mod(a * a + b + 17.0, 1009.0);
    b = exact_mod(b * b + a + 29.0, 1013.0);
    let mut v = exact_mod(a * b + g * 7.0, 1021.0);
    v = exact_mod(v * v + a + b, 1019.0);
    v = exact_mod(v * v + g, 1009.0);
    v / 1008.0
}

fn recolour(point: Point, values: &[f32], colour: [f32; 4]) -> [f32; 4] {
    let (strength, size, speed) = (values[0], values[1], values[2]);
    let cell = [
        (point.uv[0] * point.size[0] / size).floor(),
        (point.uv[1] * point.size[1] / size).floor(),
    ];
    let frame = (point.time * speed).floor();
    let grain = (noise(cell, frame) - 0.5) * 2.0 * strength;
    [
        colour[0] + grain,
        colour[1] + grain,
        colour[2] + grain,
        colour[3],
    ]
}

/// Drawn anew, the grain is looked at in its next few frames too.
fn moments(values: &[f32], _: [f32; 2], _: [f32; 2]) -> Vec<f32> {
    let speed = values[2];
    [0.5, 1.5, 2.5]
        .into_iter()
        .map(|frame| frame / speed)
        .collect()
}

fn example() -> std::collections::BTreeMap<String, super::Value> {
    numbers(&[("strength", 0.04), ("size", 1.0), ("speed", 0.0)], &[])
}
