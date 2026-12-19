//! Pairs with sweep.glsl (diagonal band of light); omitted under Reduce motion rather than frozen
//! at time 0 because motion is its entire purpose.

use super::{fract, mix, numbers, smoothstep, Definition, Kind, Parameter, Point, Stage};
use crate::appearance::theme::Color;

pub(super) const EFFECT: Definition = Definition {
    name: "sweep",
    about: "A soft band of light crossing the screen slowly, over and over.",
    parameters: &[
        Parameter {
            name: "strength",
            kind: Kind::Number {
                least: 0.0,
                most: 0.25,
            },
            reshapes: false,
        },
        // How wide the band is, as a part of the screen's diagonal.
        Parameter {
            name: "width",
            kind: Kind::Number {
                least: 0.02,
                most: 0.5,
            },
            reshapes: false,
        },
        // How many seconds one crossing takes.
        Parameter {
            name: "period",
            kind: Kind::Number {
                least: 4.0,
                most: 120.0,
            },
            reshapes: false,
        },
        Parameter {
            name: "colour",
            kind: Kind::Colour,
            reshapes: false,
        },
    ],
    template: include_str!("sweep.glsl"),
    stage: Stage::Pointwise(recolour),
    changes_per_second: |values| 1.0 / values[2],
    kept_still: false,
    moments,
    example,
};

/// How far along the diagonal from the top left a point stands, 0 to 1.
fn along(point: [f32; 2], size: [f32; 2]) -> f32 {
    (point[0] + point[1]) / (size[0] + size[1])
}

fn recolour(point: Point, values: &[f32], colour: [f32; 4]) -> [f32; 4] {
    let (strength, width, period) = (values[0], values[1], values[2]);
    let at = along(
        [point.uv[0] * point.size[0], point.uv[1] * point.size[1]],
        point.size,
    );
    let travel = fract(point.time / period) * (1.0 + 2.0 * width) - width;
    let band = 1.0 - smoothstep(0.0, width, (at - travel).abs());
    [
        mix(colour[0], values[3], strength * band),
        mix(colour[1], values[4], strength * band),
        mix(colour[2], values[5], strength * band),
        colour[3],
    ]
}

/// When the band's middle crosses `point`.
fn moments(values: &[f32], point: [f32; 2], size: [f32; 2]) -> Vec<f32> {
    let (width, period) = (values[1], values[2]);
    vec![period * (along(point, size) + width) / (1.0 + 2.0 * width)]
}

fn example() -> std::collections::BTreeMap<String, super::Value> {
    numbers(
        &[("strength", 0.12), ("width", 0.12), ("period", 12.0)],
        &[("colour", Color::rgb(0x9a, 0xd7, 0xff))],
    )
}
