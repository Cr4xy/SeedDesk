//! A desk by a window (`desk_light.glsl`): the window's light travels
//! across it with the hour, a lamp's pool lights it after dark, and rain
//! streaks the light while the forecast says it rains.

use super::{colour_at, hash, mix3, Definition, Point};
use crate::appearance::effect::{fract, mix, smoothstep, Kind, Parameter};

pub(super) const BACKGROUND: Definition = Definition {
    name: "desk_light",
    about:
        "A desk whose window light moves with the hour, lamplit at night, streaked when it rains.",
    parameters: &[
        Parameter {
            name: "light",
            kind: Kind::Colour,
            reshapes: false,
        },
        // How much of the light's and the lamp's colour their pools lay down.
        Parameter {
            name: "strength",
            kind: Kind::Number {
                least: 0.0,
                most: 0.4,
            },
            reshapes: false,
        },
        // How much darker the desk is outside the pools.
        Parameter {
            name: "shade",
            kind: Kind::Number {
                least: 0.0,
                most: 0.3,
            },
            reshapes: false,
        },
        Parameter {
            name: "lamp",
            kind: Kind::Colour,
            reshapes: false,
        },
        // How dark the rain's streaks are in the window's light.
        Parameter {
            name: "streaks",
            kind: Kind::Number {
                least: 0.0,
                most: 0.6,
            },
            reshapes: false,
        },
        Parameter {
            name: "grain",
            kind: Kind::Number {
                least: 0.0,
                most: 0.1,
            },
            reshapes: false,
        },
    ],
    template: include_str!("desk_light.glsl"),
    draw,
    moves: |values, rain| rain && values[8] > 0.0,
    pace_millis: 100,
};

fn scaled(colour: [f32; 3], by: f32) -> [f32; 3] {
    colour.map(|channel| channel * by)
}

fn draw(point: Point, values: &[f32]) -> [f32; 3] {
    let light_colour = colour_at(values, 0);
    let (strength, shade) = (values[3], values[4]);
    let lamp = colour_at(values, 5);
    let (streaks, grain) = (values[8], values[9]);
    let (uv, size, t) = (point.uv, point.size, point.time);
    let px = [uv[0] * size[0], uv[1] * size[1]];
    let aspect = size[0] / size[1];
    let mut c = point.base;
    let sun = ((point.day - 0.25) / 0.583).clamp(0.0, 1.0);
    let height = (std::f32::consts::PI * sun).sin();
    let daylight = smoothstep(0.0, 0.2, height) * (1.0 - 0.45 * point.rain);
    let across = mix(0.82, 0.18, sun);
    let slant = (sun - 0.5) * 0.9;
    let width = 0.22 + 0.22 * (1.0 - height);
    let local = [
        (uv[0] - across - slant * (uv[1] - 0.5)) / width,
        (uv[1] - 0.5) / 0.64,
    ];
    let soft = 0.03 + 0.05 * (1.0 - height);
    let inside = (1.0 - smoothstep(0.5 - soft, 0.5 + soft, local[0].abs()))
        * (1.0 - smoothstep(0.5 - soft, 0.5 + soft, local[1].abs()));
    let bar = (1.0 - smoothstep(0.02, 0.02 + soft * 0.6, local[0].abs()))
        .max(1.0 - smoothstep(0.02, 0.02 + soft * 0.6, local[1].abs()));
    let mut light = inside * (1.0 - 0.85 * bar);
    let column = (px[0] / 7.0).floor();
    let lane = hash([column, (column / 64.0).floor() + 3.0]);
    if point.specks && lane < 0.4 {
        let s = fract(uv[1] * 1.3 - t * (0.08 + 0.12 * lane) + lane * 5.0);
        let drop = smoothstep(0.0, 0.03, s) * (1.0 - smoothstep(0.03, 0.25, s));
        light *= 1.0 - point.rain * streaks * drop;
    }
    c = scaled(c, 1.0 - shade * 0.3 * daylight * (1.0 - light));
    c = mix3(c, light_colour, strength * light * daylight);
    let lamp_on = 1.0 - smoothstep(0.0, 0.2, height);
    let pool = 1.0 - smoothstep(0.0, 1.1, ((uv[0] - 0.88) * aspect).hypot(uv[1] - 0.9));
    c = scaled(c, 1.0 - shade * lamp_on * (1.0 - pool));
    c = mix3(c, lamp, strength * pool * pool * lamp_on);
    if !point.specks {
        return c;
    }
    let fibre = hash([(px[0] / 2.0).floor(), (px[1] / 2.0).floor()]) - 0.5;
    scaled(c, 1.0 + grain * fibre)
}
