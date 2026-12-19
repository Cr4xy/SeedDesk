//! Living backgrounds compile to GLSL ES 1.00 (`GpuScene.background_program`, see
//! `docs/agents/reference/HOT_RELOAD.md`) paired with an identical CPU evaluator (`LIBRARY`) for
//! GLES parity and `extremes` readability; themes never carry GLSL, and trailing slots receive
//! desktop colour, time of day, and rain.
//! Drawn only when using the theme's own desktop background and only where the desktop is visible,
//! advancing every `Program::step_millis` (still backgrounds redraw only when overlying content
//! moves).

use super::effect::{self, checked_parameters, fill_template, uniform, Kind, Parameter, Value};
use super::theme::Color;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

mod desk_light;
mod kintsugi;
mod lagoon;
mod lava;
mod starfield;
#[cfg(test)]
mod tests;
mod vitrail;

pub use lagoon::lagoon;
pub use vitrail::vitrail;

/// A reactive background simulated by the desktop on a bounded grid.
/// Nothing runs until the person grants this theme access to window geometry.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaveField {
    pub crest: Color,
    pub swell: Color,
    pub trough: Color,
    /// Propagation in cells per second.
    pub speed: f32,
    /// Exponential attenuation rate per second.
    pub damping: f32,
    /// Water displaced by one cell changing occupation.
    pub displacement: f32,
}

impl WaveField {
    pub(crate) fn validate(self) -> Result<(), String> {
        for (key, value, min, max) in [
            ("speed", self.speed, 20., 60.),
            ("damping", self.damping, 1., 4.),
            ("displacement", self.displacement, 0.1, 1.),
        ] {
            if !(min..=max).contains(&value) {
                return Err(format!("wave_field.{key} must be between {min} and {max}."));
            }
        }
        if [self.crest, self.swell, self.trough]
            .iter()
            .any(|c| c.to_rgba()[3] != 255)
        {
            return Err("The wave field needs opaque colours.".into());
        }
        Ok(())
    }
}

/// How many parameter slots a background's own parameters may take: the
/// rest carry what the generation hands every background.
pub const OWN_SLOTS: usize = 11;

/// The slots the generation fills: the desktop colour (three), the time of
/// day and the rain.
const BASE_SLOT: usize = 11;
const DAY_SLOT: usize = 14;
const RAIN_SLOT: usize = 15;

/// The fewest and most milliseconds the broker waits between two steps of a
/// moving background (`BackgroundProgram::step_millis`).
pub const MIN_STEP_MILLIS: u32 = 50;
pub const MAX_STEP_MILLIS: u32 = 60_000;

pub const BATTERY_SLOWDOWN: u32 = 4;

/// The longest background source the broker accepts.
pub const MAX_SOURCE_BYTES: usize = 64 * 1024;

pub const LIBRARY: [&Definition; 6] = [
    &starfield::BACKGROUND,
    &desk_light::BACKGROUND,
    &lava::BACKGROUND,
    &lagoon::BACKGROUND,
    &kintsugi::BACKGROUND,
    &vitrail::BACKGROUND,
];

pub struct Definition {
    pub name: &'static str,
    pub about: &'static str,
    /// Every parameter it takes, in the order they are packed.
    pub parameters: &'static [Parameter],
    template: &'static str,
    draw: fn(Point, &[f32]) -> [f32; 3],
    /// Whether, with these values and this weather, anything in it moves.
    moves: fn(&[f32], bool) -> bool,
    pace_millis: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    /// The point's place on its display, zero to one from the top left.
    pub uv: [f32; 2],
    /// The display's size in device pixels.
    pub size: [f32; 2],
    /// Seconds, for a moving background; zero for a still one.
    pub time: f32,
    /// The desktop's own colour, straight, zero to one.
    pub base: [f32; 3],
    /// The local time of day, zero at midnight to one.
    pub day: f32,
    /// One while it rains, else zero.
    pub rain: f32,
    /// Whether specks thinner than a stroke of text are drawn too — stars,
    /// grid lines, fibres, rain streaks. The broker always draws them; the
    /// readability checker measures the ground without them ([`extremes`]).
    pub specks: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spec {
    pub name: String,
    pub parameters: BTreeMap<String, Value>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Surroundings {
    pub base: Color,
    /// The local time of day, zero at midnight to one.
    pub day: f32,
    pub rain: bool,
    /// Whether it is held still: under Reduce motion.
    pub still: bool,
    pub on_battery: bool,
}

fn named(name: &str) -> Result<&'static Definition, String> {
    position(name).map(|index| LIBRARY[index])
}

fn position(name: &str) -> Result<usize, String> {
    LIBRARY
        .iter()
        .position(|definition| definition.name == name)
        .ok_or_else(|| {
            let known: Vec<&str> = LIBRARY.iter().map(|definition| definition.name).collect();
            format!(
                "its living background names {name:?}, which SeedDesk does not have; it has {}",
                known.join(", ")
            )
        })
}

fn slots(parameters: &[Parameter]) -> usize {
    parameters
        .iter()
        .map(|parameter| match parameter.kind {
            Kind::Colour => 3,
            Kind::Number { .. } | Kind::Whole { .. } => 1,
        })
        .sum()
}

pub fn validate(spec: &Spec) -> Result<(), String> {
    let definition = named(&spec.name)?;
    checked_parameters(
        definition.name,
        definition.parameters,
        &spec.parameters,
        false,
    )
    .map(|_| ())
}

#[derive(Clone, Debug, PartialEq)]
pub struct Program {
    /// The GLSL ES 1.00 function `vec3 seeddesk_background(vec2 uv)`, with
    /// the helpers it calls.
    pub source: String,
    /// The broker's sixteen parameters, in 1/1024.
    pub parameters: [i32; effect::PARAMETER_SLOTS],
    pub step_millis: u32,
    background: usize,
    values: Vec<f32>,
    moving: bool,
    base: [f32; 3],
    day: f32,
    rain: f32,
}

/// Exact integer mod (< 2^20) and 64-cell periodic hash so GPU GLSL and CPU evaluator agree.
const PRELUDE: &str = "\
float seeddesk_mod(float x, float y) { return x - y * floor((x + 0.5) / y); }
float seeddesk_hash(vec2 cell) {
    float x = seeddesk_mod(cell.x, 64.0);
    float n = seeddesk_mod(x * 37.0 + cell.y * 101.0 + 7.0, 251.0);
    return seeddesk_mod(n * n + x * 13.0 + cell.y * 7.0, 257.0) / 257.0;
}
float seeddesk_noise(vec2 p) {
    vec2 cell = floor(p);
    vec2 f = p - cell;
    vec2 w = f * f * (3.0 - 2.0 * f);
    float a = seeddesk_hash(cell);
    float b = seeddesk_hash(cell + vec2(1.0, 0.0));
    float c = seeddesk_hash(cell + vec2(0.0, 1.0));
    float d = seeddesk_hash(cell + vec2(1.0, 1.0));
    return mix(mix(a, b, w.x), mix(c, d, w.x), w.y);
}
";

pub fn program(spec: &Spec, surroundings: &Surroundings) -> Result<Program, String> {
    let definition = named(&spec.name)?;
    if slots(definition.parameters) > OWN_SLOTS {
        return Err(format!(
            "the {} background takes more than {OWN_SLOTS} parameters",
            definition.name
        ));
    }
    let (fixed, values) = checked_parameters(
        definition.name,
        definition.parameters,
        &spec.parameters,
        false,
    )?;
    let rain = if surroundings.rain { 1.0 } else { 0.0 };
    let moving = !surroundings.still && (definition.moves)(&values, surroundings.rain);
    let mut parameters = [0; effect::PARAMETER_SLOTS];
    parameters[..fixed.len()].copy_from_slice(&fixed);
    let base = surroundings
        .base
        .rgb_channels()
        .map(|channel| f64::from(channel) / 255.0);
    for (slot, channel) in base.iter().enumerate() {
        parameters[BASE_SLOT + slot] = to_fixed(*channel);
    }
    parameters[DAY_SLOT] = to_fixed(f64::from(surroundings.day.clamp(0.0, 1.0)));
    parameters[RAIN_SLOT] = to_fixed(rain);
    let mut names = BTreeMap::new();
    names.insert("fn", "seeddesk_background".to_owned());
    names.insert(
        "time",
        if moving {
            "time_seconds".to_owned()
        } else {
            "0.0".to_owned()
        },
    );
    names.insert(
        "base",
        format!(
            "vec3({}, {}, {})",
            uniform(BASE_SLOT),
            uniform(BASE_SLOT + 1),
            uniform(BASE_SLOT + 2)
        ),
    );
    names.insert("day", uniform(DAY_SLOT));
    names.insert("rain", uniform(RAIN_SLOT));
    let mut slot = 0;
    for parameter in definition.parameters {
        let expression = if parameter.kind == Kind::Colour {
            format!(
                "vec3({}, {}, {})",
                uniform(slot),
                uniform(slot + 1),
                uniform(slot + 2)
            )
        } else {
            uniform(slot)
        };
        names.insert(parameter.name, expression);
        slot += slots(std::slice::from_ref(parameter));
    }
    let mut source = String::from(PRELUDE);
    source.push_str(&fill_template(
        definition.name,
        definition.template,
        &names,
    )?);
    if source.len() > MAX_SOURCE_BYTES {
        return Err("its living background's program is longer than the broker allows".into());
    }
    let step_millis = if surroundings.on_battery {
        definition.pace_millis.saturating_mul(BATTERY_SLOWDOWN)
    } else {
        definition.pace_millis
    }
    .clamp(MIN_STEP_MILLIS, MAX_STEP_MILLIS);
    let unfixed = |value: i32| {
        // Every value is far inside an f32's whole numbers.
        #[allow(clippy::cast_precision_loss)]
        let value = value as f32 / effect::FIXED_POINT;
        value
    };
    Ok(Program {
        source,
        parameters,
        step_millis,
        background: position(&spec.name)?,
        values,
        moving,
        base: [BASE_SLOT, BASE_SLOT + 1, BASE_SLOT + 2].map(|slot| unfixed(parameters[slot])),
        day: unfixed(parameters[DAY_SLOT]),
        rain: unfixed(parameters[RAIN_SLOT]),
    })
}

fn to_fixed(value: f64) -> i32 {
    // Every value handed here lies between zero and one.
    #[allow(clippy::cast_possible_truncation)]
    let fixed = (value * f64::from(effect::FIXED_POINT)).round() as i32;
    fixed
}

impl Program {
    #[must_use]
    pub fn moves(&self) -> bool {
        self.moving
    }

    /// The colour it draws at `uv` of a display of `size` device pixels,
    /// `time` seconds in: straight, zero to one, in the very arithmetic the
    /// GLSL does, clamped as the broker stores it.
    #[must_use]
    pub fn evaluate(&self, uv: [f32; 2], size: [f32; 2], time: f32) -> [f32; 3] {
        self.drawn(uv, size, time, true)
    }

    /// What it draws at `uv` without its specks: the ground a label there
    /// stands on.
    #[must_use]
    pub fn ground(&self, uv: [f32; 2], size: [f32; 2], time: f32) -> [f32; 3] {
        self.drawn(uv, size, time, false)
    }

    fn drawn(&self, uv: [f32; 2], size: [f32; 2], time: f32, specks: bool) -> [f32; 3] {
        (LIBRARY[self.background].draw)(
            Point {
                uv,
                size,
                time: if self.moving { time } else { 0.0 },
                base: self.base,
                day: self.day,
                rain: self.rain,
                specks,
            },
            &self.values,
        )
        .map(|channel| channel.clamp(0.0, 1.0))
    }
}

/// Lightest and darkest speckle-free grounds (`Point::specks = false`) across every third hour,
/// rain/shine, and motion samples, used to verify desktop label readability.
/// Specks thinner than text strokes (stars, grid lines, fibres) are omitted, while the shared draw
/// function guarantees ground and rendered output never disagree.
#[must_use]
pub fn extremes(spec: &Spec, base: Color) -> Vec<[u8; 3]> {
    let size = effect::CHECKED_SIZE;
    let mut darkest = ([0_u8; 3], f64::INFINITY);
    let mut lightest = ([0_u8; 3], f64::NEG_INFINITY);
    for rain in [false, true] {
        for hour in (0..24_u8).step_by(3) {
            let Ok(program) = program(
                spec,
                &Surroundings {
                    base,
                    day: f32::from(hour) / 24.0,
                    rain,
                    still: false,
                    on_battery: false,
                },
            ) else {
                return Vec::new();
            };
            for time in [0.0, 31.0, 113.0, 271.0] {
                for y in 0..27_u8 {
                    for x in 0..48_u8 {
                        let uv = [(f32::from(x) + 0.5) / 48.0, (f32::from(y) + 0.5) / 27.0];
                        let shown = program.ground(uv, size, time).map(|channel| {
                            // Clamped to a byte, as the display stores it.
                            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                            let byte = (channel * 255.0).round() as u8;
                            byte
                        });
                        let luminance = super::luminance(shown);
                        if luminance < darkest.1 {
                            darkest = (shown, luminance);
                        }
                        if luminance > lightest.1 {
                            lightest = (shown, luminance);
                        }
                    }
                }
            }
        }
    }
    vec![darkest.0, lightest.0]
}

/// The background the style gallery and the tests show `name` with: as
/// the shipped theme that draws it writes it, so its colours are that
/// theme's data rather than colours of the library's own.
#[must_use]
pub fn example(name: &str) -> Option<Spec> {
    super::theme::SHIPPED
        .iter()
        .filter_map(|shipped| super::theme::named(shipped.name))
        .find_map(|theme| theme.living_background.filter(|spec| spec.name == name))
}

/// The shared hash, in the same arithmetic as the prelude's.
fn hash(cell: [f32; 2]) -> f32 {
    let x = effect::exact_mod(cell[0], 64.0);
    let n = effect::exact_mod(x * 37.0 + cell[1] * 101.0 + 7.0, 251.0);
    effect::exact_mod(n * n + x * 13.0 + cell[1] * 7.0, 257.0) / 257.0
}

fn noise(p: [f32; 2]) -> f32 {
    let cell = [p[0].floor(), p[1].floor()];
    let f = [p[0] - cell[0], p[1] - cell[1]];
    let w = [
        f[0] * f[0] * (3.0 - 2.0 * f[0]),
        f[1] * f[1] * (3.0 - 2.0 * f[1]),
    ];
    let a = hash(cell);
    let b = hash([cell[0] + 1.0, cell[1]]);
    let c = hash([cell[0], cell[1] + 1.0]);
    let d = hash([cell[0] + 1.0, cell[1] + 1.0]);
    effect::mix(effect::mix(a, b, w[0]), effect::mix(c, d, w[0]), w[1])
}

fn mix3(x: [f32; 3], y: [f32; 3], a: f32) -> [f32; 3] {
    [0, 1, 2].map(|index| effect::mix(x[index], y[index], a))
}

fn colour_at(values: &[f32], at: usize) -> [f32; 3] {
    [values[at], values[at + 1], values[at + 2]]
}
