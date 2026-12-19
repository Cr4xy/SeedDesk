//! Runs screen effects as one GLSL ES 1.00 function (GpuScene.effect) with 16 fixed-point slots and
//! a matching CPU evaluator (Program::evaluate) for gallery, GLES tests, and Reading.
//! Themes only name LIBRARY effects (never arbitrary GLSL) because the readability checker cannot
//! analyze arbitrary GLSL and a compile failure rejects the whole desktop.

use super::contrast_ratio;
use super::luminance;
use super::theme::{Color, Theme};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};

mod aberration;
mod cathedral;
mod crt;
mod grain;
mod scanlines;
mod sweep;
#[cfg(test)]
mod tests;
mod vignette;

pub const PARAMETER_SLOTS: usize = 16;

/// The broker divides every parameter by this as it uploads it, so a
/// parameter is drawn at the nearest 1/1024 to what the theme wrote.
pub const FIXED_POINT: f32 = 1024.0;

pub const MAX_SOURCE_BYTES: usize = 64 * 1024;

/// How often, at most, a layer may change what a point of the screen shows:
/// three times a second, the rate WCAG 2.3.1 names for flashing. A fixed
/// bound of the library that every theme keeps.
pub const MAX_CHANGES_PER_SECOND: f32 = 3.0;

/// Broker redraws every refresh only when the shader source references one of these uniform names.
pub const MOVING_UNIFORMS: [&str; 2] = ["time_seconds", "pointer_position"];

pub const GALLERY_PREFIX: &str = "effect-";

pub const LIBRARY: [&Definition; 7] = [
    &scanlines::EFFECT,
    &vignette::EFFECT,
    &grain::EFFECT,
    &aberration::EFFECT,
    &crt::EFFECT,
    &sweep::EFFECT,
    &cathedral::EFFECT,
];

/// When a moving layer with these values is at its strongest at a point of
/// a display of a size.
type Moments = fn(&[f32], [f32; 2], [f32; 2]) -> Vec<f32>;

pub struct Definition {
    pub name: &'static str,
    pub about: &'static str,
    /// Every parameter it takes, in the order they are packed.
    pub parameters: &'static [Parameter],
    template: &'static str,
    stage: Stage,
    /// How many times a second, at most, the layer changes what a point of
    /// the screen shows, with these values: nothing for a layer that holds
    /// still.
    changes_per_second: fn(&[f32]) -> f32,
    /// Whether the layer stays, held at time zero, under Reduce motion; a
    /// layer whose whole point is moving is left out instead.
    kept_still: bool,
    /// The moments the readability checker looks at a point at: when the
    /// layer is at its strongest there, for a layer that moves.
    moments: Moments,
    example: fn() -> BTreeMap<String, Value>,
}

impl Definition {
    fn slots(&self) -> usize {
        self.parameters
            .iter()
            .map(|parameter| parameter.kind.slots())
            .sum()
    }

    const fn reads_the_screen(&self) -> bool {
        matches!(self.stage, Stage::Sampling(_))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Parameter {
    pub name: &'static str,
    pub kind: Kind,
    /// True for spatial-warp parameters that displace pixels without altering colours; the
    /// readability checker forces them to 0 while parameter bounds keep distortion gentle.
    pub reshapes: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Number {
        least: f64,
        most: f64,
    },
    Whole {
        least: u32,
        most: u32,
    },
    /// A colour, `#rrggbb`; its opacity is not read.
    Colour,
}

impl Kind {
    const fn slots(self) -> usize {
        match self {
            Self::Colour => 3,
            Self::Number { .. } | Self::Whole { .. } => 1,
        }
    }
}

/// Where and when a layer is evaluated: the point's place on its display,
/// zero to one from the top left, the time its moving layers stand at, and
/// the display's size in device pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub uv: [f32; 2],
    pub time: f32,
    pub size: [f32; 2],
}

/// How a layer of the screen is read: from where earlier layers moved it.
type Fetch<'a> = &'a dyn Fn([f32; 2]) -> [f32; 4];

enum Stage {
    /// A layer that reads the screen itself, elsewhere than the point it
    /// draws — a curved glass, a colour fringe. It comes before every layer
    /// that only recolours.
    Sampling(fn(Point, &[f32], Fetch<'_>) -> [f32; 4]),
    Pointwise(fn(Point, &[f32], [f32; 4]) -> [f32; 4]),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layer {
    pub name: String,
    pub parameters: BTreeMap<String, Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Value {
    Number(f64),
    Colour(Color),
}

/// A layer resolved against the library: which effect, where its
/// parameters sit among the broker's slots, and their values as the broker
/// hands them to the shader.
#[derive(Clone, Debug, PartialEq)]
struct Resolved {
    effect: usize,
    offset: usize,
    fixed: Vec<i32>,
    values: Vec<f32>,
    moving: bool,
}

impl Resolved {
    fn definition(&self) -> &'static Definition {
        LIBRARY[self.effect]
    }

    fn point(&self, uv: [f32; 2], uniforms: &Uniforms) -> Point {
        Point {
            uv,
            time: if self.moving {
                uniforms.time_seconds
            } else {
                0.0
            },
            size: uniforms.output_size,
        }
    }
}

fn named(name: &str) -> Result<usize, String> {
    LIBRARY
        .iter()
        .position(|definition| definition.name == name)
        .ok_or_else(|| {
            let known: Vec<&str> = LIBRARY.iter().map(|definition| definition.name).collect();
            format!(
                "its effect names {name:?}, which SeedDesk does not have; it has {}",
                known.join(", ")
            )
        })
}

fn fixed(value: f64) -> i32 {
    // Every bound below keeps a value far inside an i32 at this scale.
    #[allow(clippy::cast_possible_truncation)]
    let fixed = (value * f64::from(FIXED_POINT)).round() as i32;
    fixed
}

/// Validates layers: every effect exists in LIBRARY and appears at most once, Sampling precedes
/// Pointwise, all parameters are within bounds with no extras,
/// the total fits PARAMETER_SLOTS (16), and nothing exceeds MAX_CHANGES_PER_SECOND.
pub fn validate(layers: &[Layer]) -> Result<(), String> {
    resolve(layers, false, false)?;
    for layer in layers {
        let definition = LIBRARY[named(&layer.name)?];
        let changes = changes_per_second(definition, layer)?;
        if changes > MAX_CHANGES_PER_SECOND + 1e-6 {
            return Err(format!(
                "its {} would change {changes:.1} times a second, and no layer may change \
                 more than {MAX_CHANGES_PER_SECOND} times a second",
                definition.name
            ));
        }
    }
    Ok(())
}

/// How often the fastest of `layers` changes what a point shows, in changes
/// a second; a layer that cannot be drawn counts as none.
#[must_use]
pub fn fastest_change(layers: &[Layer]) -> f32 {
    layers
        .iter()
        .filter_map(|layer| {
            let definition = LIBRARY[named(&layer.name).ok()?];
            changes_per_second(definition, layer).ok()
        })
        .fold(0.0, f32::max)
}

fn changes_per_second(definition: &Definition, layer: &Layer) -> Result<f32, String> {
    let (_, values) = parameters(definition, &layer.parameters, false)?;
    Ok((definition.changes_per_second)(&values))
}

fn resolve(layers: &[Layer], still: bool, flat: bool) -> Result<Vec<Resolved>, String> {
    if layers.is_empty() {
        return Err("its effect lists no layer; write null for no effect".into());
    }
    let mut resolved = Vec::new();
    let mut offset = 0;
    let mut recolouring: Option<&str> = None;
    for (index, layer) in layers.iter().enumerate() {
        let effect = named(&layer.name)?;
        if layers[..index]
            .iter()
            .any(|earlier| earlier.name == layer.name)
        {
            return Err(format!("its effect names {:?} twice", layer.name));
        }
        let definition = LIBRARY[effect];
        if definition.reads_the_screen() {
            if let Some(before) = recolouring {
                return Err(format!(
                    "its effect lists {} after {before}: a layer that reads the screen \
                     elsewhere than it draws comes before every layer that recolours it",
                    definition.name
                ));
            }
        } else {
            recolouring.get_or_insert(definition.name);
        }
        let (fixed, values) = parameters(definition, &layer.parameters, flat)?;
        let changes = (definition.changes_per_second)(&values);
        if still && !definition.kept_still {
            continue;
        }
        resolved.push(Resolved {
            effect,
            offset,
            fixed,
            values,
            moving: !still && changes > 0.0,
        });
        offset += definition.slots();
    }
    let slots: usize = layers
        .iter()
        .filter_map(|layer| named(&layer.name).ok())
        .map(|effect| LIBRARY[effect].slots())
        .sum();
    if slots > PARAMETER_SLOTS {
        return Err(format!(
            "its effect's layers take {slots} parameters, and the screen effect has \
             {PARAMETER_SLOTS}"
        ));
    }
    Ok(resolved)
}

/// One layer's parameters as the broker carries them, checked against what
/// its effect takes. With `flat`, a parameter that only reshapes the screen
/// is taken at zero.
fn parameters(
    definition: &Definition,
    written: &BTreeMap<String, Value>,
    flat: bool,
) -> Result<(Vec<i32>, Vec<f32>), String> {
    checked_parameters(definition.name, definition.parameters, written, flat)
}

pub(crate) fn checked_parameters(
    name: &str,
    taken: &[Parameter],
    written: &BTreeMap<String, Value>,
    flat: bool,
) -> Result<(Vec<i32>, Vec<f32>), String> {
    struct Named<'a> {
        name: &'a str,
        parameters: &'a [Parameter],
    }
    let definition = Named {
        name,
        parameters: taken,
    };
    if let Some(unknown) = written.keys().find(|name| {
        !definition
            .parameters
            .iter()
            .any(|known| known.name == *name)
    }) {
        let known: Vec<&str> = definition
            .parameters
            .iter()
            .map(|parameter| parameter.name)
            .collect();
        return Err(format!(
            "its {} has no parameter {unknown:?}; it takes {}",
            definition.name,
            known.join(", ")
        ));
    }
    let mut fixed_values = Vec::new();
    for parameter in definition.parameters {
        let value = written.get(parameter.name).ok_or_else(|| {
            format!(
                "its {} does not give {}: every parameter is written",
                definition.name, parameter.name
            )
        })?;
        match (parameter.kind, value) {
            (Kind::Number { least, most }, Value::Number(number)) => {
                if !(least..=most).contains(number) {
                    return Err(format!(
                        "its {}'s {} is {number}, outside {least} to {most}",
                        definition.name, parameter.name
                    ));
                }
                fixed_values.push(if flat && parameter.reshapes {
                    0
                } else {
                    fixed(*number)
                });
            }
            (Kind::Whole { least, most }, Value::Number(number)) => {
                if number.fract() != 0.0 || !(f64::from(least)..=f64::from(most)).contains(number) {
                    return Err(format!(
                        "its {}'s {} is {number}, where a whole number from {least} to {most} \
                         is needed",
                        definition.name, parameter.name
                    ));
                }
                fixed_values.push(fixed(*number));
            }
            (Kind::Colour, Value::Colour(colour)) => {
                fixed_values.extend(
                    colour
                        .rgb_channels()
                        .map(|channel| fixed(f64::from(channel) / 255.0)),
                );
            }
            _ => {
                return Err(format!(
                    "its {}'s {} should be {}",
                    definition.name,
                    parameter.name,
                    if parameter.kind == Kind::Colour {
                        "a colour written #rrggbb"
                    } else {
                        "a number"
                    }
                ));
            }
        }
    }
    // The broker divides by 1024 in single precision; so does every
    // evaluator, for the same value.
    #[allow(clippy::cast_precision_loss)]
    let values = fixed_values
        .iter()
        .map(|value| *value as f32 / FIXED_POINT)
        .collect();
    Ok((fixed_values, values))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Uniforms {
    pub time_seconds: f32,
    /// The display's size in device pixels.
    pub output_size: [f32; 2],
}

#[derive(Clone, Debug, PartialEq)]
pub struct Program {
    /// The GLSL ES 1.00 function `vec4 seeddesk_effect(vec2 uv, vec4
    /// composed)`, with the helpers it calls.
    pub source: String,
    pub parameters: [i32; PARAMETER_SLOTS],
    layers: Vec<Resolved>,
}

/// The program `layers` draw, held at time zero and without the layers that
/// only move when `still` — under Reduce motion — or nothing when no layer
/// is left to draw.
pub fn program(layers: &[Layer], still: bool) -> Result<Option<Program>, String> {
    let resolved = resolve(layers, still, false)?;
    written(resolved)
}

/// The same program with every parameter that only reshapes the screen at
/// zero: what the readability checker measures.
fn flat_program(layers: &[Layer], still: bool) -> Result<Option<Program>, String> {
    written(resolve(layers, still, true)?)
}

/// GLSL ES 1.00 helpers: GPU-independent mod for ints < 2^20, and half-texel edge clamp independent
/// of texture wrap mode.
const PRELUDE: &str = "\
float seeddesk_mod(float x, float y) { return x - y * floor((x + 0.5) / y); }
vec4 seeddesk_screen(vec2 uv) {
    return texture2D(tex, clamp(uv, 0.5 / output_size, 1.0 - 0.5 / output_size));
}
";

fn written(layers: Vec<Resolved>) -> Result<Option<Program>, String> {
    if layers.is_empty() {
        return Ok(None);
    }
    let mut parameters = [0; PARAMETER_SLOTS];
    let mut source = String::from(PRELUDE);
    let mut previous = String::from("seeddesk_screen");
    let mut recolours = Vec::new();
    for (index, layer) in layers.iter().enumerate() {
        let definition = layer.definition();
        for (slot, value) in layer.fixed.iter().enumerate() {
            parameters[layer.offset + slot] = *value;
        }
        let function = format!("seeddesk_layer_{index}");
        let mut names = BTreeMap::new();
        names.insert("fn", function.clone());
        names.insert("prev", previous.clone());
        names.insert(
            "time",
            if layer.moving {
                "time_seconds".to_owned()
            } else {
                "0.0".to_owned()
            },
        );
        let mut slot = layer.offset;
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
            slot += parameter.kind.slots();
        }
        source.push_str(&filled(definition, &names)?);
        if definition.reads_the_screen() {
            previous = function;
        } else {
            recolours.push(function);
        }
    }
    source.push_str("vec4 seeddesk_effect(vec2 uv, vec4 composed) {\n");
    if previous == "seeddesk_screen" {
        source.push_str("    vec4 colour = composed;\n");
    } else {
        source.push_str(&format!("    vec4 colour = {previous}(uv);\n"));
    }
    for function in recolours {
        source.push_str(&format!("    colour = {function}(uv, colour);\n"));
    }
    source.push_str("    return colour;\n}\n");
    if source.len() > MAX_SOURCE_BYTES {
        return Err("its effect's program is longer than the screen effect allows".into());
    }
    Ok(Some(Program {
        source,
        parameters,
        layers,
    }))
}

pub(crate) fn uniform(slot: usize) -> String {
    format!(
        "theme_parameters[{}].{}",
        slot / 4,
        ["x", "y", "z", "w"][slot % 4]
    )
}

fn filled(definition: &Definition, names: &BTreeMap<&str, String>) -> Result<String, String> {
    fill_template(definition.name, definition.template, names)
}

/// `template`, of what is called `name`, with its comments left out and
/// every `${name}` replaced by `names`.
pub(crate) fn fill_template(
    name: &str,
    template: &str,
    names: &BTreeMap<&str, String>,
) -> Result<String, String> {
    struct Named<'a> {
        name: &'a str,
        template: &'a str,
    }
    let definition = Named { name, template };
    let mut filled = String::new();
    for line in definition.template.lines() {
        if line.trim_start().starts_with("//") {
            continue;
        }
        let mut rest = line;
        while let Some(start) = rest.find("${") {
            filled.push_str(&rest[..start]);
            let after = &rest[start + 2..];
            let end = after.find('}').ok_or_else(|| {
                format!("the {} effect's template is unfinished", definition.name)
            })?;
            let name = &after[..end];
            filled.push_str(names.get(name).ok_or_else(|| {
                format!(
                    "the {} effect's template names {name:?}, which it does not take",
                    definition.name
                )
            })?);
            rest = &after[end + 1..];
        }
        filled.push_str(rest);
        filled.push('\n');
    }
    Ok(filled)
}

impl Program {
    #[must_use]
    pub fn moves(&self) -> bool {
        MOVING_UNIFORMS
            .iter()
            .any(|uniform| self.source.contains(uniform))
    }

    /// CPU reference evaluator matching GLSL arithmetic for straight 0..1 colours at uv over
    /// composed, using sample for off-point reads.
    /// Returns unclamped RGBA channels just like the shader before framebuffer storage.
    #[must_use]
    pub fn evaluate(
        &self,
        uv: [f32; 2],
        composed: [f32; 4],
        uniforms: &Uniforms,
        sample: &dyn Fn([f32; 2]) -> [f32; 4],
    ) -> [f32; 4] {
        let reading = self
            .layers
            .iter()
            .take_while(|layer| layer.definition().reads_the_screen())
            .count();
        let mut colour = if reading == 0 {
            composed
        } else {
            self.fetch(reading, uv, uniforms, sample)
        };
        for layer in &self.layers[reading..] {
            if let Stage::Pointwise(recolour) = layer.definition().stage {
                colour = recolour(layer.point(uv, uniforms), &layer.values, colour);
            }
        }
        colour
    }

    /// The screen at `uv` as the first `through` layers show it.
    fn fetch(
        &self,
        through: usize,
        uv: [f32; 2],
        uniforms: &Uniforms,
        sample: &dyn Fn([f32; 2]) -> [f32; 4],
    ) -> [f32; 4] {
        if through == 0 {
            let size = uniforms.output_size;
            return sample([
                uv[0].clamp(0.5 / size[0], 1.0 - 0.5 / size[0]),
                uv[1].clamp(0.5 / size[1], 1.0 - 0.5 / size[1]),
            ]);
        }
        let layer = &self.layers[through - 1];
        let Stage::Sampling(read) = layer.definition().stage else {
            unreachable!("the layers that read the screen come first");
        };
        read(layer.point(uv, uniforms), &layer.values, &|at| {
            self.fetch(through - 1, at, uniforms, sample)
        })
    }

    fn reads_the_screen(&self) -> bool {
        self.layers
            .iter()
            .any(|layer| layer.definition().reads_the_screen())
    }
}

/// The display the readability checker measures an effect on, in device
/// pixels: the common one, whose corners a vignette darkens most.
pub const CHECKED_SIZE: [f32; 2] = [1920.0, 1080.0];

/// How far apart, in device pixels each way, a text's pixel and the ground
/// beside it may stand: a glyph's width and more, so every row of a period
/// of scanlines and many cells of grain fall between them.
pub const CHECKED_REACH: i32 = 8;

/// Readability checker measuring worst-case contrast within CHECKED_REACH (8 px) across
/// CHECKED_SIZE (1920x1080) and peak moments (plus time 0 under Reduce motion).
/// Sampling layers are tested on both an even field and an alternating pixel pattern; reshapes
/// parameters are zeroed because they move text without recolouring it.
pub struct Reading {
    programs: Vec<Program>,
    measured: RefCell<HashMap<Measured, f64>>,
}

type Measured = ([u8; 3], [u8; 3]);

impl Reading {
    #[must_use]
    pub fn of(layers: &[Layer]) -> Self {
        let programs = [false, true]
            .into_iter()
            .filter_map(|still| flat_program(layers, still).ok().flatten())
            .collect();
        Self {
            programs,
            measured: RefCell::new(HashMap::new()),
        }
    }

    /// The lowest contrast ratio `ink`, standing on `ground`, reaches
    /// through the effect anywhere on the screen at any moment.
    #[must_use]
    pub fn worst_ratio(&self, ink: [u8; 3], ground: [u8; 3]) -> f64 {
        if let Some(ratio) = self.measured.borrow().get(&(ink, ground)) {
            return *ratio;
        }
        let ratio = self
            .programs
            .iter()
            .flat_map(|program| {
                probes(program)
                    .into_iter()
                    .map(move |probe| (program, probe))
            })
            .map(|(program, (centre, time))| measure(program, centre, time, ink, ground))
            .fold(contrast_ratio(ink, ground), f64::min);
        self.measured.borrow_mut().insert((ink, ground), ratio);
        ratio
    }
}

/// Where and when the checker looks: the middle of the checked display, its
/// corners and the middles of its edges, each at every moment a layer is at
/// its strongest there and at time zero.
fn probes(program: &Program) -> Vec<([i32; 2], f32)> {
    let mut probes = Vec::new();
    #[allow(clippy::cast_possible_truncation)]
    let size = CHECKED_SIZE.map(|edge| edge as i32);
    for y in [0, size[1] / 2, size[1] - 1] {
        for x in [0, size[0] / 2, size[0] - 1] {
            let centre = [x, y];
            #[allow(clippy::cast_precision_loss)]
            let at = [x as f32 + 0.5, y as f32 + 0.5];
            let mut moments = vec![0.0];
            for layer in program.layers.iter().filter(|layer| layer.moving) {
                moments.extend((layer.definition().moments)(
                    &layer.values,
                    at,
                    CHECKED_SIZE,
                ));
            }
            moments.sort_by(f32::total_cmp);
            moments.dedup();
            probes.extend(moments.into_iter().map(|time| (centre, time)));
        }
    }
    probes
}

fn measure(program: &Program, centre: [i32; 2], time: f32, ink: [u8; 3], ground: [u8; 3]) -> f64 {
    let uniforms = Uniforms {
        time_seconds: time,
        output_size: CHECKED_SIZE,
    };
    let ink_range = shown_range(program, &uniforms, centre, ink, ground);
    let ground_range = shown_range(program, &uniforms, centre, ground, ink);
    let (lighter, darker) = if luminance(ink) >= luminance(ground) {
        (ink_range, ground_range)
    } else {
        (ground_range, ink_range)
    };
    if lighter.0 <= darker.1 {
        // Somewhere the text and its ground meet in one shade.
        return 1.0;
    }
    (lighter.0 + 0.05) / (darker.1 + 0.05)
}

/// The least and most luminance `own` takes, with `other` beside it,
/// anywhere within the checker's reach of `centre`.
fn shown_range(
    program: &Program,
    uniforms: &Uniforms,
    centre: [i32; 2],
    own: [u8; 3],
    other: [u8; 3],
) -> (f64, f64) {
    let straight = |rgb: [u8; 3]| {
        let [red, green, blue] = rgb.map(|channel| f32::from(channel) / 255.0);
        [red, green, blue, 1.0]
    };
    let (own, other) = (straight(own), straight(other));
    #[allow(clippy::cast_possible_truncation)]
    let size = uniforms.output_size.map(|edge| edge as i32);
    let mut range = (f64::INFINITY, f64::NEG_INFINITY);
    for y in (centre[1] - CHECKED_REACH).max(0)..=(centre[1] + CHECKED_REACH).min(size[1] - 1) {
        for x in (centre[0] - CHECKED_REACH).max(0)..=(centre[0] + CHECKED_REACH).min(size[0] - 1) {
            #[allow(clippy::cast_precision_loss)]
            let uv = [
                (x as f32 + 0.5) / uniforms.output_size[0],
                (y as f32 + 0.5) / uniforms.output_size[1],
            ];
            let even = |_: [f32; 2]| own;
            let beside = |at: [f32; 2]| {
                let apart = ((at[0] - uv[0]) * uniforms.output_size[0])
                    .hypot((at[1] - uv[1]) * uniforms.output_size[1])
                    .min(1.0);
                [0, 1, 2, 3].map(|channel| own[channel] + (other[channel] - own[channel]) * apart)
            };
            let mut shown = vec![program.evaluate(uv, own, uniforms, &even)];
            if program.reads_the_screen() {
                shown.push(program.evaluate(uv, own, uniforms, &beside));
            }
            for colour in shown {
                let rgb = [colour[0], colour[1], colour[2]].map(|channel| {
                    // Clamped to a byte, as the display stores it.
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let byte = (channel.clamp(0.0, 1.0) * 255.0).round() as u8;
                    byte
                });
                let shown = luminance(rgb);
                range = (range.0.min(shown), range.1.max(shown));
            }
        }
    }
    range
}

/// The style-gallery theme called `name`: Original with one effect of the
/// library at its example's values, or with several layered (`layers`). It
/// is generated for the gallery's pictures and never shipped.
#[must_use]
pub fn gallery_theme(name: &str) -> Option<Theme> {
    let shown = name.strip_prefix(GALLERY_PREFIX)?;
    let layers = if shown == "layers" {
        ["crt", "scanlines", "vignette", "grain"]
            .into_iter()
            .map(example)
            .collect::<Option<Vec<_>>>()?
    } else {
        vec![example(shown)?]
    };
    let mut theme = Theme::original();
    theme.name = name.to_owned();
    theme.label = format!("Original with {}", shown.replace('-', " "));
    theme.effect = Some(layers);
    Some(theme)
}

#[must_use]
pub fn gallery_names() -> Vec<String> {
    LIBRARY
        .iter()
        .map(|definition| definition.name)
        .chain(["layers"])
        .map(|shown| format!("{GALLERY_PREFIX}{shown}"))
        .collect()
}

#[must_use]
pub fn example(name: &str) -> Option<Layer> {
    let effect = named(name).ok()?;
    Some(Layer {
        name: name.to_owned(),
        parameters: (LIBRARY[effect].example)(),
    })
}

pub(crate) fn numbers(
    values: &[(&str, f64)],
    colours: &[(&str, Color)],
) -> BTreeMap<String, Value> {
    values
        .iter()
        .map(|(name, value)| ((*name).to_owned(), Value::Number(*value)))
        .chain(
            colours
                .iter()
                .map(|(name, colour)| ((*name).to_owned(), Value::Colour(*colour))),
        )
        .collect()
}

pub(crate) fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

pub(crate) fn fract(x: f32) -> f32 {
    x - x.floor()
}

pub(crate) fn mix(x: f32, y: f32, a: f32) -> f32 {
    x * (1.0 - a) + y * a
}

/// The prelude's `seeddesk_mod`: exact for whole numbers below 2^20.
pub(crate) fn exact_mod(x: f32, y: f32) -> f32 {
    x - y * ((x + 0.5) / y).floor()
}
