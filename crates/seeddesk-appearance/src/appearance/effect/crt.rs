//! A curved glass that glows (`crt.glsl`): the screen bulging like a
//! tube's face, its corners going dark, every pixel taking some of the
//! light around it.

use super::{numbers, Definition, Fetch, Kind, Parameter, Point, Stage};

pub(super) const EFFECT: Definition = Definition {
    name: "crt",
    about: "The screen bulging like a tube's face, its corners dark, its light glowing.",
    parameters: &[
        // How far the glass bulges: 0 is flat. The middle is drawn larger and
        // the edges smaller, so nothing the desktop drew is cut off.
        Parameter {
            name: "curvature",
            kind: Kind::Number {
                least: 0.0,
                most: 0.2,
            },
            reshapes: true,
        },
        Parameter {
            name: "glow",
            kind: Kind::Number {
                least: 0.0,
                most: 0.3,
            },
            reshapes: false,
        },
    ],
    template: include_str!("crt.glsl"),
    stage: Stage::Sampling(read),
    changes_per_second: |_| 0.0,
    kept_still: true,
    moments: |_, _, _| Vec::new(),
    example,
};

pub(super) fn bulge(uv: [f32; 2], curvature: f32) -> [f32; 2] {
    let centred = [uv[0] * 2.0 - 1.0, uv[1] * 2.0 - 1.0];
    let factor =
        (1.0 + curvature * (centred[0] * centred[0] + centred[1] * centred[1])) / (1.0 + curvature);
    [
        centred[0] * factor * 0.5 + 0.5,
        centred[1] * factor * 0.5 + 0.5,
    ]
}

fn read(point: Point, values: &[f32], fetch: Fetch<'_>) -> [f32; 4] {
    let (curvature, glow) = (values[0], values[1]);
    let size = point.size;
    let at = bulge(point.uv, curvature);
    let beyond = [
        ((at[0] - 0.5).abs() - 0.5).max(0.0) * size[0],
        ((at[1] - 0.5).abs() - 0.5).max(0.0) * size[1],
    ];
    let shown = (1.0 - (beyond[0] * beyond[0] + beyond[1] * beyond[1]).sqrt()).clamp(0.0, 1.0);
    let inside = [
        at[0].clamp(0.5 / size[0], 1.0 - 0.5 / size[0]),
        at[1].clamp(0.5 / size[1], 1.0 - 0.5 / size[1]),
    ];
    let reach = [1.5 / size[0], 1.5 / size[1]];
    let colour = fetch(inside);
    let taps = [
        fetch([inside[0] + reach[0], inside[1]]),
        fetch([inside[0] - reach[0], inside[1]]),
        fetch([inside[0], inside[1] + reach[1]]),
        fetch([inside[0], inside[1] - reach[1]]),
    ];
    let around = [0, 1, 2].map(|channel| {
        (((taps[0][channel] + taps[1][channel]) + taps[2][channel]) + taps[3][channel]) * 0.25
    });
    [
        (colour[0] + glow * around[0] * around[0]) * shown,
        (colour[1] + glow * around[1] * around[1]) * shown,
        (colour[2] + glow * around[2] * around[2]) * shown,
        colour[3],
    ]
}

fn example() -> std::collections::BTreeMap<String, super::Value> {
    numbers(&[("curvature", 0.06), ("glow", 0.08)], &[])
}
