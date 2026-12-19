//! Scanlines (`scanlines.glsl`): rows of the screen darkened in a
//! repeating period, as a tube's lines are, standing still or rolling.

use super::{fract, numbers, Definition, Kind, Parameter, Point, Stage};

pub(super) const EFFECT: Definition = Definition {
    name: "scanlines",
    about: "Rows of the screen darkened in a repeating period, as a tube's lines are.",
    parameters: &[
        Parameter {
            name: "strength",
            kind: Kind::Number {
                least: 0.0,
                most: 0.5,
            },
            reshapes: false,
        },
        // How many device pixels' rows one line takes.
        Parameter {
            name: "period",
            kind: Kind::Number {
                least: 2.0,
                most: 8.0,
            },
            reshapes: false,
        },
        // How many rows a second the lines roll down; nothing holds them still.
        Parameter {
            name: "speed",
            kind: Kind::Number {
                least: 0.0,
                most: 24.0,
            },
            reshapes: false,
        },
    ],
    template: include_str!("scanlines.glsl"),
    stage: Stage::Pointwise(recolour),
    changes_per_second,
    kept_still: true,
    moments,
    example,
};

fn recolour(point: Point, values: &[f32], colour: [f32; 4]) -> [f32; 4] {
    let (strength, period, speed) = (values[0], values[1], values[2]);
    let row = (point.uv[1] * point.size[1]).floor() + point.time * speed;
    let phase = fract(row / period);
    let dip = strength * (0.5 + 0.5 * (std::f32::consts::TAU * phase).cos());
    [
        colour[0] * (1.0 - dip),
        colour[1] * (1.0 - dip),
        colour[2] * (1.0 - dip),
        colour[3],
    ]
}

/// A point passes from a line's darkest row to its lightest and back once
/// for every period the lines roll.
fn changes_per_second(values: &[f32]) -> f32 {
    values[2] / values[1]
}

/// Checker reach already spans a full row period; only sub-pixel phase offsets matter.
fn moments(values: &[f32], _: [f32; 2], _: [f32; 2]) -> Vec<f32> {
    let speed = values[2];
    [0.25, 0.5, 0.75]
        .into_iter()
        .map(|rows| rows / speed)
        .collect()
}

fn example() -> std::collections::BTreeMap<String, super::Value> {
    numbers(&[("strength", 0.12), ("period", 3.0), ("speed", 0.0)], &[])
}
