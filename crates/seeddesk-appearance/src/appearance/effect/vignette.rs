//! A vignette (`vignette.glsl`): the screen shaded toward a colour from
//! some way out to its corners.

use super::{mix, numbers, smoothstep, Definition, Kind, Parameter, Point, Stage};
use crate::appearance::theme::Color;

pub(super) const EFFECT: Definition = Definition {
    name: "vignette",
    about: "The screen shaded toward a colour from some way out to its corners.",
    parameters: &[
        Parameter {
            name: "strength",
            kind: Kind::Number {
                least: 0.0,
                most: 0.6,
            },
            reshapes: false,
        },
        // How far out the shade begins: 0 in the middle, 1 at the corners.
        Parameter {
            name: "radius",
            kind: Kind::Number {
                least: 0.0,
                most: 1.0,
            },
            reshapes: false,
        },
        // How much further out it reaches its full strength.
        Parameter {
            name: "softness",
            kind: Kind::Number {
                least: 0.05,
                most: 1.0,
            },
            reshapes: false,
        },
        Parameter {
            name: "colour",
            kind: Kind::Colour,
            reshapes: false,
        },
    ],
    template: include_str!("vignette.glsl"),
    stage: Stage::Pointwise(recolour),
    changes_per_second: |_| 0.0,
    kept_still: true,
    moments: |_, _, _| Vec::new(),
    example,
};

fn recolour(point: Point, values: &[f32], colour: [f32; 4]) -> [f32; 4] {
    let (strength, radius, softness) = (values[0], values[1], values[2]);
    let x = point.uv[0] * 2.0 - 1.0;
    let y = point.uv[1] * 2.0 - 1.0;
    let out_to_corner = (x * x + y * y).sqrt() * std::f32::consts::FRAC_1_SQRT_2;
    let shade = strength * smoothstep(radius, radius + softness, out_to_corner);
    [
        mix(colour[0], values[3], shade),
        mix(colour[1], values[4], shade),
        mix(colour[2], values[5], shade),
        colour[3],
    ]
}

fn example() -> std::collections::BTreeMap<String, super::Value> {
    numbers(
        &[("strength", 0.18), ("radius", 0.55), ("softness", 0.45)],
        &[("colour", Color::rgb(0, 0, 0))],
    )
}
