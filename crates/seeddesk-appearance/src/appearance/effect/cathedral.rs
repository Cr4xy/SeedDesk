//! A Gothic cathedral archway screen frame (`cathedral.glsl`): sculpted
//! corner spandrels shaded softly toward dark cathedral stone and traced with
//! a fine gilded lancet filigree rib.

use super::{mix, numbers, smoothstep, Definition, Kind, Parameter, Point, Stage};
use crate::appearance::theme::Color;

pub(super) const EFFECT: Definition = Definition {
    name: "cathedral",
    about: "Gothic cathedral corner spandrels and gilded lancet arch tracery framing the display.",
    parameters: &[
        Parameter {
            name: "strength",
            kind: Kind::Number {
                least: 0.0,
                most: 0.45,
            },
            reshapes: false,
        },
        // How far inward the pointed Gothic corner spandrels sweep.
        Parameter {
            name: "arch",
            kind: Kind::Number {
                least: 0.10,
                most: 0.75,
            },
            reshapes: false,
        },
        Parameter {
            name: "filigree",
            kind: Kind::Number {
                least: 0.0,
                most: 0.40,
            },
            reshapes: false,
        },
        Parameter {
            name: "shadow",
            kind: Kind::Colour,
            reshapes: false,
        },
        Parameter {
            name: "gold",
            kind: Kind::Colour,
            reshapes: false,
        },
    ],
    template: include_str!("cathedral.glsl"),
    stage: Stage::Pointwise(recolour),
    changes_per_second: |_| 0.0,
    kept_still: true,
    moments: |_, _, _| Vec::new(),
    example,
};

fn recolour(point: Point, values: &[f32], colour: [f32; 4]) -> [f32; 4] {
    let (strength, arch, filigree) = (values[0], values[1], values[2]);
    let shadow = [values[3], values[4], values[5]];
    let gold = [values[6], values[7], values[8]];
    let cx = (point.uv[0] * 2.0 - 1.0).abs();
    let cy = (point.uv[1] * 2.0 - 1.0).abs();
    let top_weight = 1.0 - smoothstep(0.0, 0.55, point.uv[1]);
    let corner = (cx * cx) * (cy * cy) * (0.58 + 0.56 * top_weight);
    let edge_d = cx.max(cy);
    let perimeter = smoothstep(1.0 - arch * 0.45, 1.0, edge_d);
    let spandrel_lo = (0.55 - arch * 0.75).max(0.02);
    let spandrel = smoothstep(spandrel_lo, 1.0, corner);
    let shade = strength * (0.45 * perimeter + 0.85 * spandrel).clamp(0.0, 1.0);
    let rib_pos = (0.72 - arch * 0.65).max(0.08);
    let rib =
        (1.0 - smoothstep(0.0, 0.045, (corner - rib_pos).abs())) * smoothstep(0.35, 0.85, edge_d);
    let cusp = 0.5 + 0.5 * (std::f32::consts::TAU * (cx * 3.0 + cy * 3.0)).cos();
    let gate = (strength * 6.0).clamp(0.0, 1.0);
    let gilt = (filigree * gate * (0.30 * rib + 0.06 * spandrel * cusp)).clamp(0.0, 0.16);
    let shaded = [
        mix(colour[0], shadow[0], shade),
        mix(colour[1], shadow[1], shade),
        mix(colour[2], shadow[2], shade),
    ];
    [
        mix(shaded[0], gold[0], gilt),
        mix(shaded[1], gold[1], gilt),
        mix(shaded[2], gold[2], gilt),
        colour[3],
    ]
}

fn example() -> std::collections::BTreeMap<String, super::Value> {
    numbers(
        &[("strength", 0.08), ("arch", 0.30), ("filigree", 0.16)],
        &[
            ("shadow", Color::rgb(4, 7, 18)),
            ("gold", Color::rgb(184, 138, 46)),
        ],
    )
}
