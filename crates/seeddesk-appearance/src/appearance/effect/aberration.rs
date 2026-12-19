//! Chromatic aberration (`aberration.glsl`): red read from a little
//! further out and blue from a little further in than green, more toward
//! the screen's edges, as a cheap lens fringes.

use super::{numbers, Definition, Fetch, Kind, Parameter, Point, Stage};

pub(super) const EFFECT: Definition = Definition {
    name: "aberration",
    about: "Red and blue drawn a little apart from green toward the edges, as a lens fringes.",
    parameters: &[
        // How many device pixels apart red and green stand at the screen's edges.
        Parameter {
            name: "offset",
            kind: Kind::Number {
                least: 0.0,
                most: 2.0,
            },
            reshapes: false,
        },
    ],
    template: include_str!("aberration.glsl"),
    stage: Stage::Sampling(read),
    changes_per_second: |_| 0.0,
    kept_still: true,
    moments: |_, _, _| Vec::new(),
    example,
};

fn read(point: Point, values: &[f32], fetch: Fetch<'_>) -> [f32; 4] {
    let offset = values[0];
    let shift = [
        (point.uv[0] * 2.0 - 1.0) * offset / point.size[0],
        (point.uv[1] * 2.0 - 1.0) * offset / point.size[1],
    ];
    let middle = fetch(point.uv);
    let red = fetch([point.uv[0] + shift[0], point.uv[1] + shift[1]])[0];
    let blue = fetch([point.uv[0] - shift[0], point.uv[1] - shift[1]])[2];
    [red, middle[1], blue, middle[3]]
}

fn example() -> std::collections::BTreeMap<String, super::Value> {
    numbers(&[("offset", 0.12)], &[])
}
