//! Window transition effects pair a GLSL template with matching Rust arithmetic (Effect::apply for
//! CPU title bars, Effect::overlay for margins) verified against broker rendering; themes specify
//! parameters only, never GLSL.
//! Broker GLSL ABI: uniforms window_parameters[4] (/ FIXED_POINT), window_progress (0..1),
//! window_time (s), window_size (logical px); seeddesk_window_sample/effect use premultiplied
//! colour and 0..1 top-left UV, plus seeddesk_window_overlay over margin-expanded bounds.

use super::effect::{exact_mod, fract, smoothstep};
use super::theme::Color;
use serde::de::{self, Deserializer};
use serde::ser::{SerializeMap, Serializer};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// How many parameters the broker hands a window effect: the protocol's
/// first eight and its eight more.
pub const PARAMETER_SLOTS: usize = 16;

/// The broker divides every parameter by this as it uploads it.
pub const FIXED_POINT: f32 = 1024.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// The window eaten from the bottom up behind a glowing, scorched front.
    Burn,
    /// The window uncovered from one edge behind a shaded, lit front.
    Wipe,
    /// The window projected in from the top behind a scanning edge, crossed
    /// by interference bands until it settles.
    Hologram,
    /// The window cut into horizontal strips, each narrowing to its middle.
    Slices,
    /// The window arriving block by block, some blocks flashing as they land.
    Glitch,
    /// The window gathering out of glowing grains.
    Materialise,
    /// The window as a sheet folded like a map, flattening as it opens.
    Fold,
    /// The window fracturing into leaded stained-glass Voronoi shards with
    /// optical RGB chromatic dispersion and sparkling gilded bevels.
    Prism,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ParameterKind {
    /// A number between `least` and `most`, both included.
    Number { least: f32, most: f32 },
    /// A whole number between `least` and `most`, both included.
    Whole { least: u32, most: u32 },
    /// A colour, `#rrggbb`, taking three slots.
    Colour,
}

impl ParameterKind {
    const fn slots(self) -> usize {
        match self {
            Self::Colour => 3,
            Self::Number { .. } | Self::Whole { .. } => 1,
        }
    }
}

/// One parameter an effect takes, in the order they are packed.
#[derive(Clone, Copy, Debug)]
pub struct Parameter {
    pub name: &'static str,
    pub kind: ParameterKind,
    /// Whether a theme may leave it out, which draws it at nothing. Only a
    /// number whose bounds include nothing may be.
    pub optional: bool,
}

impl Parameter {
    const fn optional(self) -> Self {
        Self {
            optional: true,
            ..self
        }
    }
}

const fn colour(name: &'static str) -> Parameter {
    Parameter {
        name,
        kind: ParameterKind::Colour,
        optional: false,
    }
}

const fn number(name: &'static str, least: f32, most: f32) -> Parameter {
    Parameter {
        name,
        kind: ParameterKind::Number { least, most },
        optional: false,
    }
}

const fn whole(name: &'static str, least: u32, most: u32) -> Parameter {
    Parameter {
        name,
        kind: ParameterKind::Whole { least, most },
        optional: false,
    }
}

const BURN: &[Parameter] = &[
    colour("ember"),
    colour("scorch"),
    // How deep the glowing and scorched band is, as a share of the window.
    number("edge", 0.02, 0.4),
    // How large the front's ragged turns are, in logical pixels.
    number("grain", 8.0, 128.0),
    // 0: line front climbing from the bottom; 1: ring growing from the close origin.
    number("spread", 0.0, 1.0).optional(),
    number("flame", 0.0, 1.0).optional(),
    number("smoke", 0.0, 1.0).optional(),
    // How far the heat ahead of the fire makes the window waver, in logical
    // pixels.
    number("shimmer", 0.0, 6.0).optional(),
    number("ash", 0.0, 1.0).optional(),
    number("brown", 0.0, 1.0).optional(),
];

const WIPE: &[Parameter] = &[
    // Where the front sets out from: 0 the top, 1 the bottom, 2 the left,
    // 3 the right.
    whole("direction", 0, 3),
    colour("edge"),
    number("glow", 0.0, 1.0),
    // How deep the front is, in logical pixels.
    number("width", 1.0, 96.0),
    number("shade", 0.0, 0.6),
];

const HOLOGRAM: &[Parameter] = &[
    colour("tint"),
    // How far apart the interference bands stand, in logical pixels.
    number("bands", 2.0, 32.0),
    number("strength", 0.0, 1.0),
    // How deep the scanning edge is, in logical pixels.
    number("edge", 1.0, 96.0),
];

const SLICES: &[Parameter] = &[
    // How tall one slice is, in logical pixels.
    number("height", 2.0, 64.0),
    // How far apart in time the slices go, as a share of the way.
    number("spread", 0.0, 0.8),
    colour("glow"),
    // How long a slice's lit ends are, in logical pixels.
    number("fringe", 0.0, 48.0),
];

const GLITCH: &[Parameter] = &[
    // How wide one block is, in logical pixels.
    number("width", 4.0, 128.0),
    // How tall one block is, in logical pixels.
    number("height", 2.0, 64.0),
    colour("tint"),
    // The share of blocks that flash as they land, from none to all.
    number("jitter", 0.0, 1.0),
];

const MATERIALISE: &[Parameter] = &[
    colour("glow"),
    // How large a grain is, in logical pixels.
    number("grain", 1.0, 64.0),
    // How long a grain glows before it shows the window, as a share of the
    // way.
    number("edge", 0.02, 0.4),
];

const FOLD: &[Parameter] = &[
    whole("across", 1, 6),
    whole("down", 1, 6),
    number("shade", 0.0, 0.6),
    colour("crease"),
];

const PRISM: &[Parameter] = &[
    colour("sapphire"),
    // Secondary Venetian ruby stained glass (blended with sapphire for amethyst).
    colour("ruby"),
    // Gilded bevel highlight and leaded ridge tint (blended with sapphire for emerald).
    colour("gold"),
    // Average Voronoi glass shard pitch, in logical pixels.
    number("shard", 18.0, 128.0),
    // Optical RGB chromatic refraction spread, in logical pixels.
    number("dispersion", 0.0, 18.0),
    // Sculpted dark leaded-came fracture seam width, in logical pixels.
    number("lead", 1.0, 6.0),
    // Bevel sparkle intensity and flying diamond prism shards in the overlay.
    number("glint", 0.0, 1.0).optional(),
    // How far the shatter front bends into a radial wave from the origin: 0 to 1.
    number("spread", 0.0, 1.0).optional(),
];

/// The helper every source shares: an exact remainder of whole numbers below
/// 2^20, however the renderer divides.
const PRELUDE: &str =
    "float seeddesk_mod(float x, float y) { return x - y * floor((x + 0.5) / y); }\n";

const CELL: &str = include_str!("window_effect/cell.glsl");

/// What a cropped program calls its effect, and the crop round it: nothing
/// outside the frame is drawn, so a window whose program has not yet drawn
/// itself at the size it was given shows no more than its frame.
const UNCROPPED: &str = "seeddesk_window_uncropped";
const CROP: &str = "vec4 seeddesk_window_effect(vec2 point, vec4 colour) {\n    \
    if (point.x < 0.0 || point.y < 0.0 || point.x > 1.0 || point.y > 1.0) {\n        \
    return vec4(0.0);\n    }\n    return seeddesk_window_uncropped(point, colour);\n}\n";

fn uncropped(kind: Kind) -> String {
    kind.source().replace(
        "vec4 seeddesk_window_effect(",
        &format!("vec4 {UNCROPPED}("),
    )
}

/// The most parameter slots the effect of a window's morph — growing to fill
/// its screen or going back — may take: the last two carry how far the
/// window's frame reaches while it holds where it stood ([`morph_source`]).
pub const MORPH_SLOTS: usize = 6;

/// Encodes holding vs travel phase and pose progress (1=drawn, 0=far end) into progress: <0.5 while
/// holding, >=0.5 while travelling, so the shader can distinguish them from progress alone.
#[must_use]
pub fn morph_progress(holding: bool, shown: f32) -> f32 {
    let shown = shown.clamp(0.0, 1.0);
    if holding {
        HOLDING * (1.0 - shown)
    } else {
        0.5 + 0.5 * shown
    }
}

const HOLDING: f32 = 0.499;

#[must_use]
pub fn morph_decoded(progress: f32) -> (bool, f32) {
    if progress < 0.5 {
        (true, 1.0 - progress / HOLDING)
    } else {
        (false, progress * 2.0 - 1.0)
    }
}

/// Morph shader wrapper: reads initial right/bottom reach from the last two parameter slots and
/// widens each axis using stagger matching super::theme::motion::travelled.
/// Clips both old-size and new-size draws to the pose bounds while running the optional inner
/// effect at decoded pose progress.
#[must_use]
pub fn morph_source(effect: Option<Effect>, stagger: [f32; 2]) -> String {
    let inner = match effect {
        Some(effect) => uncropped(effect.kind).replace("window_progress", "seeddesk_window_shown"),
        None => format!(
            "{PRELUDE}vec4 {UNCROPPED}(vec2 point, vec4 colour) {{\n    return colour;\n}}\n"
        ),
    };
    let wait = stagger.map(|wait| wait.clamp(0.0, MORPH_MOST_WAIT));
    format!(
        "float seeddesk_window_shown;\n{inner}\
         vec4 seeddesk_window_effect(vec2 point, vec4 colour) {{\n    \
         bool holding = window_progress < 0.5;\n    \
         seeddesk_window_shown = holding ? 1.0 - window_progress / {HOLDING:.3} \
         : window_progress * 2.0 - 1.0;\n    \
         vec2 wait = vec2({:.6}, {:.6});\n    \
         vec2 along = holding ? vec2(0.0) \
         : max((vec2(seeddesk_window_shown) - wait) / (1.0 - wait), 0.0);\n    \
         vec2 reach = mix(window_parameters[1].zw, vec2(1.0), along);\n    \
         if (point.x < 0.0 || point.y < 0.0 || point.x > reach.x || point.y > reach.y) {{\n        \
         return vec4(0.0);\n    }}\n    \
         return seeddesk_window_uncropped(point, colour);\n}}\n",
        wait[0], wait[1]
    )
}

const MORPH_MOST_WAIT: f32 = super::theme::motion::MAX_STAGGER;

#[must_use]
pub fn morph_apply(
    effect: Option<Effect>,
    stagger: [f32; 2],
    reach: [f32; 2],
    point: [f32; 2],
    size: [f32; 2],
    progress: f32,
    colour: [f32; 4],
) -> [f32; 4] {
    let (holding, shown) = morph_decoded(progress);
    let reach = [0, 1].map(|axis| {
        let along = if holding {
            0.0
        } else {
            super::theme::motion::travelled(shown, stagger[axis])
        };
        reach[axis] + (1.0 - reach[axis]) * along
    });
    if point[0] < 0.0 || point[1] < 0.0 || point[0] > reach[0] || point[1] > reach[1] {
        return [0.0; 4];
    }
    effect.map_or(colour, |effect| effect.apply(point, size, shown, colour))
}

#[must_use]
pub fn crop_source() -> String {
    format!("vec4 {UNCROPPED}(vec2 point, vec4 colour) {{\n    return colour;\n}}\n{CROP}")
}

#[must_use]
pub fn cropped(point: [f32; 2], colour: [f32; 4]) -> [f32; 4] {
    if point.iter().all(|share| (0.0..=1.0).contains(share)) {
        colour
    } else {
        [0.0; 4]
    }
}

impl Kind {
    pub const ALL: [Self; 8] = [
        Self::Burn,
        Self::Wipe,
        Self::Hologram,
        Self::Slices,
        Self::Glitch,
        Self::Materialise,
        Self::Fold,
        Self::Prism,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Burn => "burn",
            Self::Wipe => "wipe",
            Self::Hologram => "hologram",
            Self::Slices => "slices",
            Self::Glitch => "glitch",
            Self::Materialise => "materialise",
            Self::Fold => "fold",
            Self::Prism => "prism",
        }
    }

    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }

    #[must_use]
    pub fn slots(self) -> usize {
        self.parameters()
            .iter()
            .map(|parameter| parameter.kind.slots())
            .sum()
    }

    #[must_use]
    pub const fn parameters(self) -> &'static [Parameter] {
        match self {
            Self::Burn => BURN,
            Self::Wipe => WIPE,
            Self::Hologram => HOLOGRAM,
            Self::Slices => SLICES,
            Self::Glitch => GLITCH,
            Self::Materialise => MATERIALISE,
            Self::Fold => FOLD,
            Self::Prism => PRISM,
        }
    }

    fn optional_names(self) -> String {
        let optional: Vec<&str> = self
            .parameters()
            .iter()
            .filter(|parameter| parameter.optional)
            .map(|parameter| parameter.name)
            .collect();
        if optional.is_empty() {
            String::new()
        } else {
            format!("but {} ", optional.join(", "))
        }
    }

    /// The two slots after its written parameters where the shell puts the
    /// point the effect starts from, as a share of its frame from the top
    /// left: where the person asked the window to close.
    #[must_use]
    pub const fn origin_slot(self) -> Option<usize> {
        match self {
            Self::Burn => Some(BURN_ORIGIN),
            Self::Prism => Some(PRISM_ORIGIN),
            _ => None,
        }
    }

    /// The GLSL ES 1.00 source the broker runs for it.
    #[must_use]
    pub fn source(self) -> String {
        let (shared, template) = match self {
            Self::Burn => ("", include_str!("window_effect/burn.glsl")),
            Self::Wipe => ("", include_str!("window_effect/wipe.glsl")),
            Self::Hologram => ("", include_str!("window_effect/hologram.glsl")),
            Self::Slices => (CELL, include_str!("window_effect/slices.glsl")),
            Self::Glitch => (CELL, include_str!("window_effect/glitch.glsl")),
            Self::Materialise => (CELL, include_str!("window_effect/materialise.glsl")),
            Self::Fold => ("", include_str!("window_effect/fold.glsl")),
            Self::Prism => (CELL, include_str!("window_effect/prism.glsl")),
        };
        format!("{PRELUDE}{shared}{template}")
    }
}

const BURN_ORIGIN: usize = 14;

const PRISM_ORIGIN: usize = 14;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Moment {
    /// The effect's frame, in logical pixels.
    pub size: [f32; 2],
    /// How far the transition stands, 0 to 1.
    pub progress: f32,
    pub seconds: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Effect {
    pub kind: Kind,
    /// The parameters in packing order, a colour as three channels from 0
    /// to 1, and every slot past the last zero.
    pub values: [f32; PARAMETER_SLOTS],
}

impl Effect {
    pub fn new(kind: Kind, written: &BTreeMap<String, Written>) -> Result<Self, String> {
        let name = kind.name();
        if let Some(unknown) = written
            .keys()
            .find(|key| !kind.parameters().iter().any(|known| known.name == *key))
        {
            return Err(format!("its {name} effect has no parameter {unknown:?}"));
        }
        let mut values = [0.0; PARAMETER_SLOTS];
        let mut slot = 0;
        for parameter in kind.parameters() {
            let Some(value) = written.get(parameter.name) else {
                if parameter.optional {
                    slot += parameter.kind.slots();
                    continue;
                }
                return Err(format!(
                    "its {name} effect does not give {}: every parameter {}is written",
                    parameter.name,
                    kind.optional_names()
                ));
            };
            match (parameter.kind, value) {
                (ParameterKind::Number { least, most }, Written::Number(number)) => {
                    if !number.is_finite() || !(least..=most).contains(number) {
                        return Err(format!(
                            "its {name} effect's {} is {number}, outside {least} to {most}",
                            parameter.name
                        ));
                    }
                    values[slot] = *number;
                    slot += 1;
                }
                (ParameterKind::Whole { least, most }, Written::Number(number)) => {
                    #[allow(clippy::cast_precision_loss)]
                    let (low, high) = (least as f32, most as f32);
                    if number.fract() != 0.0 || !(low..=high).contains(number) {
                        return Err(format!(
                            "its {name} effect's {} is {number}, where a whole number from \
                             {least} to {most} is needed",
                            parameter.name
                        ));
                    }
                    values[slot] = *number;
                    slot += 1;
                }
                (ParameterKind::Colour, Written::Colour(colour)) => {
                    for channel in colour.rgb_channels() {
                        values[slot] = f32::from(channel) / 255.0;
                        slot += 1;
                    }
                }
                (kind, _) => {
                    let expected = match kind {
                        ParameterKind::Colour => "a colour written #rrggbb",
                        ParameterKind::Number { .. } | ParameterKind::Whole { .. } => "a number",
                    };
                    return Err(format!(
                        "its {name} effect's {} should be {expected}",
                        parameter.name
                    ));
                }
            }
        }
        Ok(Self { kind, values })
    }

    #[must_use]
    pub fn written(self) -> BTreeMap<String, Written> {
        let mut written = BTreeMap::new();
        let mut slot = 0;
        for parameter in self.kind.parameters() {
            if parameter.kind == ParameterKind::Colour {
                let channel = |value: f32| {
                    // Every channel was read from a byte and stays in range.
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let byte = (value * 255.0).round().clamp(0.0, 255.0) as u8;
                    byte
                };
                written.insert(
                    parameter.name.to_owned(),
                    Written::Colour(Color::rgb(
                        channel(self.values[slot]),
                        channel(self.values[slot + 1]),
                        channel(self.values[slot + 2]),
                    )),
                );
                slot += 3;
            } else {
                // Omit zeroed optional parameters so older themes round-trip identically.
                if !(parameter.optional && self.values[slot] == 0.0) {
                    written.insert(
                        parameter.name.to_owned(),
                        Written::Number(self.values[slot]),
                    );
                }
                slot += 1;
            }
        }
        written
    }

    #[must_use]
    pub fn source(self) -> String {
        self.kind.source()
    }

    /// Sets the normalized top-left origin [0..1] for effects with an origin_slot; no-op otherwise.
    #[must_use]
    pub fn from_origin(mut self, origin: [f32; 2]) -> Self {
        if let Some(slot) = self.kind.origin_slot() {
            self.values[slot] = origin[0].clamp(0.0, 1.0);
            self.values[slot + 1] = origin[1].clamp(0.0, 1.0);
        }
        self
    }

    /// How far past its frame, left, top, right and bottom in logical
    /// pixels, the effect draws its overlay: nothing for an effect that
    /// draws none. The overlay reaches no further.
    #[must_use]
    pub fn margin(self) -> Option<[f32; 4]> {
        match self.kind {
            Kind::Burn => {
                let v = self.read();
                let (flame, smoke, ash) = (v[9], v[10], v[12]);
                (flame > 0.0 || smoke > 0.0 || ash > 0.0).then(|| {
                    let height = burn_flame_height(flame);
                    [20.0, (height * 1.8 + 4.0).ceil(), 20.0, 0.0]
                })
            }
            Kind::Prism => {
                let v = self.read();
                let glint = v[12];
                (glint > 0.0).then(|| {
                    let side = (20.0 * glint).ceil();
                    let top = (28.0 * glint + 8.0).ceil();
                    [side, top, side, side]
                })
            }
            _ => None,
        }
    }

    #[must_use]
    pub fn cropped_source(self) -> String {
        format!("{}{CROP}", uncropped(self.kind))
    }

    /// Its parameters as the broker carries them, in 1/[`FIXED_POINT`].
    #[must_use]
    pub fn fixed(self) -> [i32; PARAMETER_SLOTS] {
        // Every bound keeps a value far inside an i32 at this scale.
        #[allow(clippy::cast_possible_truncation)]
        self.values
            .map(|value| (value * FIXED_POINT).round() as i32)
    }

    /// Its parameters as the broker reads them.
    fn read(self) -> [f32; PARAMETER_SLOTS] {
        #[allow(clippy::cast_precision_loss)]
        self.fixed().map(|value| value as f32 / FIXED_POINT)
    }

    /// What the effect makes of `colour`, premultiplied, at `point` of a
    /// frame `size` logical pixels large, `progress` of the way through, at
    /// the start of its clock, its surface that one colour throughout.
    #[must_use]
    pub fn apply(
        self,
        point: [f32; 2],
        size: [f32; 2],
        progress: f32,
        colour: [f32; 4],
    ) -> [f32; 4] {
        self.apply_at(
            point,
            Moment {
                size,
                progress,
                seconds: 0.0,
            },
            colour,
            |_| colour,
        )
    }

    /// Evaluates premultiplied effect colour at point and moment using sample as
    /// seeddesk_window_sample.
    /// Must match the broker GLSL arithmetic and FIXED_POINT-quantized parameters (self.read()).
    #[must_use]
    pub fn apply_at(
        self,
        point: [f32; 2],
        moment: Moment,
        colour: [f32; 4],
        sample: impl Fn([f32; 2]) -> [f32; 4],
    ) -> [f32; 4] {
        let v = self.read();
        match self.kind {
            Kind::Burn => burn(&v, point, moment, colour, sample),
            Kind::Wipe => wipe(&v, point, moment.size, moment.progress, colour),
            Kind::Hologram => hologram(&v, point, moment.size, moment.progress, colour),
            Kind::Slices => slices(&v, point, moment.size, moment.progress, colour),
            Kind::Glitch => glitch(&v, point, moment.size, moment.progress, colour),
            Kind::Materialise => materialise(&v, point, moment.size, moment.progress, colour),
            Kind::Fold => fold(&v, point, moment.size, moment.progress, colour),
            Kind::Prism => prism(&v, point, moment, colour, sample),
        }
    }

    /// What the effect's overlay draws at `point` of its frame at `moment`,
    /// premultiplied: the same arithmetic as the broker's source, and
    /// nothing for an effect without a [`Self::margin`].
    #[must_use]
    pub fn overlay(self, point: [f32; 2], moment: Moment) -> [f32; 4] {
        let v = self.read();
        match self.kind {
            Kind::Burn => burn_overlay(&v, point, moment),
            Kind::Prism => prism_overlay(&v, point, moment),
            _ => [0.0; 4],
        }
    }
}

fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn hash(cell: [f32; 2]) -> f32 {
    let mut a = exact_mod(cell[0], 1021.0);
    let mut b = exact_mod(cell[1], 1019.0);
    a = exact_mod(a * a + b + 17.0, 1009.0);
    b = exact_mod(b * b + a + 29.0, 1013.0);
    let mut v = exact_mod(a * b, 1021.0);
    v = exact_mod(v * v + a + b, 1019.0);
    v = exact_mod(v * v, 1009.0);
    v / 1008.0
}

fn noise(p: [f32; 2]) -> f32 {
    let i = [p[0].floor(), p[1].floor()];
    let f = [p[0] - i[0], p[1] - i[1]];
    let u = f.map(|f| f * f * (3.0 - 2.0 * f));
    let a = hash(i);
    let b = hash([i[0] + 1.0, i[1]]);
    let c = hash([i[0], i[1] + 1.0]);
    let d = hash([i[0] + 1.0, i[1] + 1.0]);
    mix(mix(a, b, u[0]), mix(c, d, u[0]), u[1])
}

fn step(edge: f32, x: f32) -> f32 {
    if x < edge {
        0.0
    } else {
        1.0
    }
}

fn length(v: [f32; 2]) -> f32 {
    (v[0] * v[0] + v[1] * v[1]).sqrt()
}

/// What `front` composed over `back` makes, both premultiplied.
fn over(front: [f32; 4], back: [f32; 4]) -> [f32; 4] {
    std::array::from_fn(|channel| front[channel] + back[channel] * (1.0 - front[3]))
}

fn premultiplied(colour: [f32; 3], alpha: f32) -> [f32; 4] {
    [
        colour[0] * alpha,
        colour[1] * alpha,
        colour[2] * alpha,
        alpha,
    ]
}

fn straight(colour: [f32; 4]) -> [f32; 3] {
    let alpha = colour[3];
    if alpha > 0.0 {
        [colour[0] / alpha, colour[1] / alpha, colour[2] / alpha]
    } else {
        [0.0; 3]
    }
}

fn mix3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [mix(a[0], b[0], t), mix(a[1], b[1], t), mix(a[2], b[2], t)]
}

fn inside(pixel: [f32; 2], size: [f32; 2]) -> bool {
    pixel[0] >= 0.0 && pixel[1] >= 0.0 && pixel[0] <= size[0] && pixel[1] <= size[1]
}

/// How high a burn's flames reach, in logical pixels.
fn burn_flame_height(flame: f32) -> f32 {
    96.0 * flame + 24.0
}

struct Fire {
    ember: [f32; 3],
    scorch: [f32; 3],
    edge: f32,
    grain: f32,
    spread: f32,
    flame: f32,
    smoke: f32,
    shimmer: f32,
    ash: f32,
    brown: f32,
    origin: [f32; 2],
}

impl Fire {
    fn of(v: &[f32]) -> Self {
        Self {
            ember: [v[0], v[1], v[2]],
            scorch: [v[3], v[4], v[5]],
            edge: v[6],
            grain: v[7],
            spread: v[8],
            flame: v[9],
            smoke: v[10],
            shimmer: v[11],
            ash: v[12],
            brown: v[13],
            origin: [v[14], v[15]],
        }
    }

    /// `seeddesk_burn_base`.
    fn base(&self, point: [f32; 2], pixel: [f32; 2], size: [f32; 2]) -> f32 {
        let rising = 1.0 - point[1].clamp(0.0, 1.0);
        if self.spread <= 0.0 {
            return rising;
        }
        let origin = [self.origin[0] * size[0], self.origin[1] * size[1]];
        let reach = length([
            origin[0].max(size[0] - origin[0]),
            origin[1].max(size[1] - origin[1]),
        ])
        .max(1.0);
        mix(
            rising,
            length([pixel[0] - origin[0], pixel[1] - origin[1]]) / reach,
            self.spread,
        )
    }

    /// `seeddesk_burn_field`: the field, and the noise it is ragged by.
    fn field(&self, point: [f32; 2], pixel: [f32; 2], moment: Moment) -> (f32, f32) {
        let grain = self.grain;
        let n = noise(pixel.map(|p| p / grain)) * 0.65
            + noise(pixel.map(|p| p / (grain * 0.35) + 31.0)) * 0.35;
        let mut d = self.base(point, pixel, moment.size) * 0.6 + n * 0.4 - 0.2 * self.spread;
        if self.flame > 0.0 {
            let flicker = noise([
                pixel[0] / (grain * 0.5) + 77.0,
                pixel[1] / (grain * 0.5) + (77.0 + moment.seconds * 2.5),
            ]);
            d += (flicker - 0.5) * 0.04 * self.flame;
        }
        (d, n)
    }

    /// `seeddesk_burn_front`.
    fn front(&self, progress: f32) -> f32 {
        let lead = self.edge * (1.0 + 1.5 * self.brown) + 0.2 * self.spread + 0.021 * self.flame;
        let beyond = 0.03 * self.flame + 0.5 * self.flame * self.edge - 0.2 * self.spread;
        (1.0 - progress) * (1.0 + lead + 0.01 + beyond) - lead
    }

    /// `seeddesk_burn_least`: the least the field can be at a pixel, by its
    /// base alone.
    fn least(&self, point: [f32; 2], pixel: [f32; 2], size: [f32; 2]) -> f32 {
        self.base(point, pixel, size) * 0.6 - 0.02 * self.flame - 0.2 * self.spread - 0.001
    }
}

fn burn(
    v: &[f32],
    point: [f32; 2],
    moment: Moment,
    colour: [f32; 4],
    sample: impl Fn([f32; 2]) -> [f32; 4],
) -> [f32; 4] {
    let fire = Fire::of(v);
    let size = moment.size;
    let (ember, scorch, edge, flame) = (fire.ember, fire.scorch, fire.edge, fire.flame);
    let pixel = [point[0] * size[0], point[1] * size[1]];
    let front = fire.front(moment.progress);
    let band = 1.5 * fire.brown;
    let behind = 0.5 * flame;
    let haze = if fire.shimmer > 0.0 { 2.5 } else { 0.0 };
    let least = fire.least(point, pixel, size);
    if (least + 0.402 + 0.04 * flame - front) / edge < -behind {
        return [0.0; 4];
    }
    if (least - front) / edge >= 1.0 + band + haze {
        return colour;
    }
    let (d, n) = fire.field(point, pixel, moment);
    let e = (d - front) / edge;
    if e < -behind {
        return [0.0; 4];
    }
    if e >= 1.0 + band + haze {
        return colour;
    }
    let mut seen = colour;
    if fire.shimmer > 0.0 {
        let heat = (1.0 - smoothstep(1.0 + band * 0.5, 1.0 + band + haze, e))
            * smoothstep(0.0, 0.6, e)
            * ((1.0 - moment.progress) * 8.0).min(1.0);
        if heat > 0.0 {
            let t = moment.seconds * 2.0;
            let wave = [
                noise([pixel[0] / 11.0, pixel[1] / 11.0 + t]) - 0.5,
                noise([pixel[0] / 11.0 + 53.0, pixel[1] / 11.0 + t]) - 0.5,
            ];
            let reach = 2.0 * fire.shimmer * heat;
            seen = sample([
                point[0] + wave[0] * reach / size[0],
                point[1] + wave[1] * reach / size[1],
            ]);
        }
    }
    if e >= 1.0 + band {
        return seen;
    }
    let alpha = seen[3];
    let mut own = straight(seen);
    if fire.brown > 0.0 {
        let toward = if e < 1.0 { 1.0 } else { 1.0 - (e - 1.0) / band };
        let amount = (fire.brown * toward * toward * (0.75 + 0.5 * n * n)).clamp(0.0, 1.0);
        own = mix3(own, [own[0] * 0.86, own[1] * 0.66, own[2] * 0.44], amount);
        own = mix3(own, scorch, amount * amount * 0.45);
    }
    if e >= 1.0 {
        return premultiplied(own, alpha);
    }
    let hot = mix3(ember, [1.0, 0.85, 0.45], flame * 0.6);
    if e >= 0.0 {
        let mut glow = mix3(ember, scorch, smoothstep(0.0, 0.55, e));
        if flame > 0.0 {
            glow = mix3(glow, hot, 1.0 - smoothstep(0.0, 0.14, e));
            let speck = hash([
                (pixel[0] / 2.0).floor() + 401.0,
                (pixel[1] / 2.0).floor() + 401.0,
            ]);
            let twinkle = 0.55 + 0.45 * (moment.seconds * 12.566 + speck * 40.0).sin();
            let specks = step(0.9, speck)
                * smoothstep(0.08, 0.2, e)
                * (1.0 - smoothstep(0.15, 0.7, e))
                * twinkle
                * flame;
            glow = mix3(glow, ember, specks);
        }
        return premultiplied(mix3(glow, own, smoothstep(0.55, 1.0, e)), alpha);
    }
    let t = -e / behind;
    if hash([
        (pixel[0] / 3.0).floor() + 811.0,
        (pixel[1] / 3.0).floor() + 811.0,
    ]) < t
    {
        return [0.0; 4];
    }
    let vein = (1.0 - (fract(n * 9.0) * 2.0 - 1.0).abs()).powf(6.0);
    let shown = mix3(
        hot,
        [scorch[0] * 0.35, scorch[1] * 0.35, scorch[2] * 0.35],
        smoothstep(0.0, 0.35, t),
    );
    premultiplied(mix3(shown, ember, vein * (1.0 - t) * 0.85), alpha)
}

fn burn_overlay(v: &[f32], point: [f32; 2], moment: Moment) -> [f32; 4] {
    let fire = Fire::of(v);
    let size = moment.size;
    let (ember, scorch, edge, flame) = (fire.ember, fire.scorch, fire.edge, fire.flame);
    let (smoke, ash) = (fire.smoke, fire.ash);
    if flame <= 0.0 && smoke <= 0.0 && ash <= 0.0 {
        return [0.0; 4];
    }
    let time = moment.seconds;
    let pixel = [point[0] * size[0], point[1] * size[1]];
    let front = fire.front(moment.progress);
    let height = burn_flame_height(flame);
    let mut shown = [0.0; 4];
    let s = noise([pixel[0] / 40.0, pixel[1] / 40.0 + time * 1.0]);
    let below = [
        pixel[0] + (s - 0.5) * 30.0,
        pixel[1] + height * (0.8 + 1.0 * s),
    ];
    let mut near = 0.0;
    let mut burned = 0.0;
    if inside(below, size) {
        let place = [below[0] / size[0], below[1] / size[1]];
        let rough = (fire.least(place, below, size) + 0.201 - front) / edge;
        near = smoothstep(-2.0, 0.0, rough)
            * (1.0 - smoothstep(0.0, 2.0, rough))
            * smoothstep(0.0, 40.0, below[1]);
    }
    if inside(pixel, size) {
        let here = (fire.least(point, pixel, size) + 0.201 - front) / edge;
        burned = 1.0 - smoothstep(-3.0, -0.5, here);
    }
    if smoke > 0.0 {
        let puff = smoke * 0.55 * near * (0.4 + 0.6 * s);
        let grey = mix3(scorch, [0.42, 0.40, 0.38], 0.7);
        shown = over(premultiplied(grey, puff), shown);
    }
    if ash > 0.0 {
        let drift = [
            pixel[0] - (time * 2.0 + pixel[1] / 37.0).sin() * 6.0,
            pixel[1] - time * 40.0,
        ];
        let cell = drift.map(|p| (p / 22.0).floor());
        let h = hash([cell[0] + 613.0, cell[1] + 613.0]);
        let at = [
            (cell[0] + 0.2 + 0.6 * fract(h * 13.0)) * 22.0,
            (cell[1] + 0.2 + 0.6 * fract(h * 29.0)) * 22.0,
        ];
        let off = [(drift[0] - at[0]).abs(), (drift[1] - at[1]).abs()];
        let flake = step(1.0 - 0.3 * ash, h)
            * step(off[0], 1.5)
            * step(off[1], 1.0)
            * burned
            * (moment.progress * 6.0).min(1.0);
        let flakes = mix3(
            [scorch[0] * 0.5, scorch[1] * 0.5, scorch[2] * 0.5],
            [0.55, 0.53, 0.50],
            fract(h * 7.0),
        );
        shown = over(premultiplied(flakes, flake * 0.85), shown);
    }
    if flame > 0.0 {
        let lick = noise([pixel[0] / 13.0, pixel[1] / 30.0 + time * 2.4]) * 0.7
            + noise([pixel[0] / 7.0 + 19.0, pixel[1] / 16.0 + time * 2.4]) * 0.3;
        let mut heat: f32 = 0.0;
        for k in 0..3 {
            #[allow(clippy::cast_precision_loss)]
            let rise = height * lick * k as f32 * 0.5;
            let q = [pixel[0], pixel[1] + rise];
            if !inside(q, size) {
                continue;
            }
            let place = [q[0] / size[0], q[1] / size[1]];
            let least = fire.least(place, q, size);
            if (least + 0.402 + 0.04 * flame - front) / edge < -0.6 || (least - front) / edge > 0.5
            {
                continue;
            }
            let (d, _) = fire.field(place, q, moment);
            let e = (d - front) / edge;
            let source = smoothstep(-0.35, 0.0, e) * (1.0 - smoothstep(0.02, 0.25, e));
            heat = heat.max(source * (1.0 - 0.75 * rise / height));
        }
        let body = smoothstep(0.3, 0.75, heat * (0.45 + 0.9 * lick));
        let mut burning = mix3(
            [ember[0] * 0.85, ember[1] * 0.3, ember[2] * 0.1],
            ember,
            smoothstep(0.2, 0.55, body),
        );
        burning = mix3(burning, [1.0, 0.78, 0.3], smoothstep(0.6, 0.9, body));
        burning = mix3(burning, [1.0, 0.95, 0.8], smoothstep(0.97, 1.0, body));
        let glow = (body * 1.6).min(1.0) * (flame * 1.1).min(1.0) * 0.95;
        shown = over(premultiplied(burning, glow), shown);
    }
    if ash > 0.0 {
        let drift = [
            pixel[0] + (time * 2.5 + pixel[1] / 23.0).sin() * 4.0,
            pixel[1] + time * 110.0,
        ];
        let cell = drift.map(|p| (p / 18.0).floor());
        let h = hash([cell[0] + 211.0, cell[1] + 211.0]);
        let at = [
            (cell[0] + 0.2 + 0.6 * fract(h * 13.0)) * 18.0,
            (cell[1] + 0.2 + 0.6 * fract(h * 29.0)) * 18.0,
        ];
        let spark = step(1.0 - 0.25 * ash, h)
            * (1.0 - smoothstep(0.8, 2.0, length([drift[0] - at[0], drift[1] - at[1]])))
            * near;
        let sparks = mix3(ember, [1.0, 0.95, 0.78], 0.5);
        shown = over(premultiplied(sparks, spark), shown);
    }
    shown
}

fn wipe(v: &[f32], point: [f32; 2], size: [f32; 2], progress: f32, colour: [f32; 4]) -> [f32; 4] {
    let direction = v[0];
    let edge = [v[1], v[2], v[3]];
    let (glow, width, shade) = (v[4], v[5], v[6]);
    let (along, extent) = if direction > 2.5 {
        (1.0 - point[0], size[0])
    } else if direction > 1.5 {
        (point[0], size[0])
    } else if direction > 0.5 {
        (1.0 - point[1], size[1])
    } else {
        (point[1], size[1])
    };
    let behind = (progress - along) * extent;
    if behind < 0.0 {
        return [0.0; 4];
    }
    if behind >= width {
        return colour;
    }
    let t = behind / width;
    let lit = glow * (1.0 - t) * (1.0 - t);
    let alpha = colour[3];
    let mut shown = [0.0; 4];
    for channel in 0..3 {
        let own = colour[channel] * (1.0 - shade * (1.0 - t));
        shown[channel] = mix(own, edge[channel] * alpha, lit);
    }
    shown[3] = alpha;
    shown
}

fn hologram(
    v: &[f32],
    point: [f32; 2],
    size: [f32; 2],
    progress: f32,
    colour: [f32; 4],
) -> [f32; 4] {
    let tint = [v[0], v[1], v[2]];
    let (bands, strength, edge) = (v[3], v[4], v[5]);
    let extent = size[1];
    let behind = progress * (extent + edge) - point[1] * extent;
    if behind <= 0.0 {
        return [0.0; 4];
    }
    let settle = 1.0 - progress;
    let at = point[1] * extent / bands;
    let band = ((at - at.floor()) * 2.0 - 1.0).abs();
    let k = strength * settle;
    let lit = if behind < edge {
        1.0 - behind / edge
    } else {
        0.0
    };
    let side = point[0].min(1.0 - point[0]) * size[0];
    let fringe = if side < 6.0 {
        (1.0 - side.max(0.0) / 6.0) * settle
    } else {
        0.0
    };
    let keep = 1.0 - k * band * 0.7;
    let glow = k * 0.35 + lit * 0.9 + fringe * 0.6;
    let alpha = colour[3];
    [
        colour[0] * keep + tint[0] * alpha * glow,
        colour[1] * keep + tint[1] * alpha * glow,
        colour[2] * keep + tint[2] * alpha * glow,
        alpha,
    ]
}

fn slices(v: &[f32], point: [f32; 2], size: [f32; 2], progress: f32, colour: [f32; 4]) -> [f32; 4] {
    let (height, spread) = (v[0], v[1]);
    let glow = [v[2], v[3], v[4]];
    let fringe = v[5];
    let row = (point[1] * size[1] / height).floor();
    let delay = hash([row, 7.0]) * spread;
    let own = ((progress - delay) / (1.0 - spread)).clamp(0.0, 1.0);
    let half_width = own * 0.5;
    let from = (point[0] - 0.5).abs();
    if from > half_width {
        return [0.0; 4];
    }
    let rim = (half_width - from) * size[0];
    if own >= 1.0 || rim >= fringe {
        return colour;
    }
    let lit = 1.0 - rim / fringe;
    let alpha = colour[3];
    [
        mix(colour[0], glow[0] * alpha, lit),
        mix(colour[1], glow[1] * alpha, lit),
        mix(colour[2], glow[2] * alpha, lit),
        alpha,
    ]
}

fn glitch(v: &[f32], point: [f32; 2], size: [f32; 2], progress: f32, colour: [f32; 4]) -> [f32; 4] {
    let block = [v[0], v[1]];
    let tint = [v[2], v[3], v[4]];
    let jitter = v[5];
    let cell = [
        (point[0] * size[0] / block[0]).floor(),
        (point[1] * size[1] / block[1]).floor(),
    ];
    let since = progress - hash(cell) * 0.85;
    if since <= 0.0 {
        return [0.0; 4];
    }
    let mut fresh = if since < 0.15 {
        1.0 - since / 0.15
    } else {
        0.0
    };
    if hash([cell[0] + 57.0, cell[1] + 113.0]) >= jitter {
        fresh = 0.0;
    }
    if fresh <= 0.0 {
        return colour;
    }
    let own = straight(colour);
    let swapped = [own[1], own[2], own[0]];
    premultiplied(mix3(own, mix3(swapped, tint, 0.5), fresh), colour[3])
}

fn materialise(
    v: &[f32],
    point: [f32; 2],
    size: [f32; 2],
    progress: f32,
    colour: [f32; 4],
) -> [f32; 4] {
    let glow = [v[0], v[1], v[2]];
    let (grain, edge) = (v[3], v[4]);
    let pixel = [point[0] * size[0], point[1] * size[1]];
    let fine = (grain * 0.5).max(1.0);
    let n = hash(pixel.map(|p| (p / grain).floor())) * 0.7
        + hash(pixel.map(|p| (p / fine).floor() + 91.0)) * 0.3;
    let formed = progress * (1.0 + edge) - n;
    if formed <= 0.0 {
        return [0.0; 4];
    }
    if formed >= edge {
        return colour;
    }
    let t = formed / edge;
    premultiplied(mix3(glow, straight(colour), t * t), colour[3])
}

fn fold(v: &[f32], point: [f32; 2], size: [f32; 2], progress: f32, colour: [f32; 4]) -> [f32; 4] {
    let panels = [v[0], v[1]];
    let shade = v[2];
    let crease = [v[3], v[4], v[5]];
    let folded = 1.0 - progress;
    if folded <= 0.0 {
        return colour;
    }
    let across = [0, 1].map(|axis| point[axis].clamp(0.0, 1.0) * panels[axis]);
    let cell = [0, 1].map(|axis| across[axis].floor().min(panels[axis] - 1.0));
    let within = [0, 1].map(|axis| across[axis] - cell[axis]);
    let facing = exact_mod(cell[0] + cell[1], 2.0);
    let slope = if facing > 0.5 {
        within[0]
    } else {
        1.0 - within[0]
    };
    let dark = shade * folded * (0.35 + 0.65 * slope);
    let span = [size[0] / panels[0], size[1] / panels[1]];
    let mut near: f32 = 1000.0;
    for axis in 0..2 {
        if cell[axis] > 0.5 {
            near = near.min(within[axis] * span[axis]);
        }
        if cell[axis] < panels[axis] - 1.5 {
            near = near.min((1.0 - within[axis]) * span[axis]);
        }
    }
    let line = if near < 2.0 {
        (1.0 - near / 2.0) * folded
    } else {
        0.0
    };
    let alpha = colour[3];
    [
        mix(colour[0] * (1.0 - dark), crease[0] * alpha, line * 0.8),
        mix(colour[1] * (1.0 - dark), crease[1] * alpha, line * 0.8),
        mix(colour[2] * (1.0 - dark), crease[2] * alpha, line * 0.8),
        alpha,
    ]
}

fn prism_base(v: &[f32], point: [f32; 2], pixel: [f32; 2], size: [f32; 2]) -> f32 {
    let spread = v[13];
    let rising = 1.0 - point[1].clamp(0.0, 1.0);
    if spread <= 0.0 {
        return rising;
    }
    let raw_origin = [v[14], v[15]];
    let origin_uv = if raw_origin[0] <= 0.0 && raw_origin[1] <= 0.0 {
        [0.5, 0.5]
    } else {
        raw_origin
    };
    let origin = [origin_uv[0] * size[0], origin_uv[1] * size[1]];
    let reach = length([
        origin[0].max(size[0] - origin[0]),
        origin[1].max(size[1] - origin[1]),
    ])
    .max(1.0);
    mix(
        rising,
        length([pixel[0] - origin[0], pixel[1] - origin[1]]) / reach,
        spread,
    )
}

fn prism_jewel(idx: f32, sapphire: [f32; 3], ruby: [f32; 3], gold: [f32; 3]) -> [f32; 3] {
    let amethyst = mix3(sapphire, ruby, 0.52);
    let emerald = mix3(sapphire, gold, 0.48);
    let bucket = exact_mod(idx.floor(), 5.0);
    if bucket < 0.5 {
        sapphire
    } else if bucket < 1.5 {
        amethyst
    } else if bucket < 2.5 {
        emerald
    } else if bucket < 3.5 {
        ruby
    } else {
        gold
    }
}

fn prism_cell_order(v: &[f32], cell: [f32; 2], shard: f32, ch: f32, size: [f32; 2]) -> f32 {
    let cell_px = [(cell[0] + 0.5) * shard, (cell[1] + 0.5) * shard];
    let cell_uv = [
        (cell_px[0] / size[0].max(1.0)).clamp(0.0, 1.0),
        (cell_px[1] / size[1].max(1.0)).clamp(0.0, 1.0),
    ];
    (prism_base(v, cell_uv, cell_px, size) * 0.58 + ch * 0.42).clamp(0.0, 1.0)
}

fn prism(
    v: &[f32],
    point: [f32; 2],
    moment: Moment,
    colour: [f32; 4],
    sample: impl Fn([f32; 2]) -> [f32; 4],
) -> [f32; 4] {
    if moment.progress >= 1.0 {
        return colour;
    }
    if moment.progress <= 0.0 {
        return [0.0; 4];
    }
    let size = moment.size;
    let sapphire = [v[0], v[1], v[2]];
    let ruby = [v[3], v[4], v[5]];
    let gold = [v[6], v[7], v[8]];
    let shard = v[9].max(1.0);
    let dispersion = v[10];
    let lead = v[11].max(1.0);
    let glint = v[12];
    let pixel = [point[0] * size[0], point[1] * size[1]];
    let g = [pixel[0] / shard, pixel[1] / shard];
    let base_cell = [g[0].floor(), g[1].floor()];
    let mut d1 = 100.0_f32;
    let mut d2 = 100.0_f32;
    let mut cell1 = base_cell;
    let mut cell2 = base_cell;
    let mut off1 = [0.0_f32; 2];
    for oy in -1..=1 {
        for ox in -1..=1 {
            let c = [base_cell[0] + ox as f32, base_cell[1] + oy as f32];
            let hx = hash([c[0] + 13.0, c[1] + 7.0]);
            let hy = hash([c[0] + 41.0, c[1] + 29.0]);
            let site = [c[0] + 0.18 + 0.64 * hx, c[1] + 0.18 + 0.64 * hy];
            let diff = [g[0] - site[0], g[1] - site[1]];
            let dist = length(diff);
            if dist < d1 {
                d2 = d1;
                cell2 = cell1;
                d1 = dist;
                cell1 = c;
                off1 = diff;
            } else if dist < d2 {
                d2 = dist;
                cell2 = c;
            }
        }
    }
    let edge_px = (d2 - d1) * shard * 0.5;
    let interior = smoothstep(0.0, (lead * 0.75).max(0.75), edge_px);
    let ch1 = hash([cell1[0] + 71.0, cell1[1] + 19.0]);
    let ch2_a = hash([cell1[0] + 107.0, cell1[1] + 53.0]);
    let ch1_b = hash([cell2[0] + 71.0, cell2[1] + 19.0]);
    let order1 = prism_cell_order(v, cell1, shard, ch1, size);
    let order2 = prism_cell_order(v, cell2, shard, ch1_b, size);
    let order = mix(0.5 * (order1 + order2), order1, interior);
    let band = 0.28;
    let raw = (moment.progress * (1.0 + band) - order) / band;
    if raw <= 0.0 {
        return [0.0; 4];
    }
    let formed = raw.clamp(0.0, 1.0);
    let presence = smoothstep(0.0, 0.22, formed);
    let settle_cap = 1.0 - smoothstep(0.88, 1.0, moment.progress);
    let local_fx = (1.0 - smoothstep(0.32, 1.0, formed)) * settle_cap;
    let veil_fx = (1.0 - moment.progress) * settle_cap * 0.58;
    let crystal = local_fx.max(veil_fx).clamp(0.0, 1.0);
    let tilt = [ch1 - 0.5, ch2_a - 0.5];
    let tlen = length(tilt).max(0.001);
    let dir = [tilt[0] / tlen, tilt[1] / tlen];
    let (own, alpha) = if dispersion > 0.0 && crystal * interior > 0.001 {
        let shift = [
            dir[0] * (dispersion * crystal * interior) / size[0].max(1.0),
            dir[1] * (dispersion * crystal * interior) / size[1].max(1.0),
        ];
        let sr = sample([point[0] + shift[0] * 1.15, point[1] + shift[1] * 1.15]);
        let sg = sample([point[0] + shift[0] * 0.25, point[1] + shift[1] * 0.25]);
        let sb = sample([point[0] - shift[0] * 0.95, point[1] - shift[1] * 0.95]);
        let a = sg[3].max(0.5 * (sr[3] + sb[3]));
        let rgb = [
            if sr[3] > 0.0 { sr[0] / sr[3] } else { 0.0 },
            if sg[3] > 0.0 { sg[1] / sg[3] } else { 0.0 },
            if sb[3] > 0.0 { sb[2] / sb[3] } else { 0.0 },
        ];
        (rgb, a)
    } else {
        (straight(colour), colour[3])
    };
    let jewel1 = prism_jewel((ch1 * 5.0).floor(), sapphire, ruby, gold);
    let jewel2 = prism_jewel((ch1_b * 5.0).floor(), sapphire, ruby, gold);
    let jewel = mix3(mix3(jewel1, jewel2, 0.5), jewel1, interior);
    let dot_off = off1[0] * dir[0] + off1[1] * dir[1];
    let facet = mix(
        0.84,
        0.68 + 0.32 * (0.5 + 0.75 * dot_off).clamp(0.0, 1.0),
        interior,
    );
    let mut tinted = mix3(
        own,
        [jewel[0] * facet, jewel[1] * facet, jewel[2] * facet],
        crystal * 0.62,
    );
    let bevel = (-((edge_px - lead * 1.35).abs()) / (lead * 0.85).max(0.85)).exp();
    let ten_pi = 10.0 * std::f32::consts::PI;
    let tw1 = 0.55 + 0.45 * (moment.seconds * 8.0 + ch1 * ten_pi).sin();
    let tw2 = 0.55 + 0.45 * (moment.seconds * 8.0 + ch1_b * ten_pi).sin();
    let twinkle = mix(0.5 * (tw1 + tw2), tw1, interior);
    let sheen = mix3(gold, [1.0, 0.98, 0.92], 0.45);
    tinted = mix3(
        tinted,
        sheen,
        (bevel * crystal * (0.42 + 0.58 * glint) * twinkle).clamp(0.0, 0.85),
    );
    let came =
        (1.0 - smoothstep(lead * 0.45, lead * 1.15, edge_px)) * smoothstep(0.0, 0.16, crystal);
    let ridge = 1.0 - smoothstep(0.0, lead * 0.42, edge_px);
    let lead_col = mix3(
        [0.04, 0.03, 0.07],
        [gold[0] * 0.38, gold[1] * 0.38, gold[2] * 0.38],
        ridge,
    );
    let shown = mix3(tinted, lead_col, came).map(|c| c.clamp(0.0, 1.0));
    let out_a = (alpha * presence).clamp(0.0, 1.0);
    premultiplied(shown, out_a)
}

fn prism_overlay(v: &[f32], point: [f32; 2], moment: Moment) -> [f32; 4] {
    let glint = v[12];
    if glint <= 0.0 || moment.progress <= 0.0 || moment.progress >= 1.0 {
        return [0.0; 4];
    }
    let size = moment.size;
    let pixel = [point[0] * size[0], point[1] * size[1]];
    let side = (20.0 * glint).ceil();
    let top_m = (28.0 * glint + 8.0).ceil();
    if pixel[0] < -side
        || pixel[0] > size[0] + side
        || pixel[1] < -top_m
        || pixel[1] > size[1] + side
    {
        return [0.0; 4];
    }
    let sapphire = [v[0], v[1], v[2]];
    let ruby = [v[3], v[4], v[5]];
    let gold = [v[6], v[7], v[8]];
    let env = (moment.progress.clamp(0.0, 1.0) * std::f32::consts::PI).sin() * glint;
    let out_x = (-pixel[0]).max(pixel[0] - size[0]).max(0.0);
    let out_top = (-pixel[1]).max(0.0);
    let out_bot = (pixel[1] - size[1]).max(0.0);
    let m_fade = (1.0 - smoothstep(side * 0.5, side, out_x))
        * (1.0 - smoothstep(top_m * 0.55, top_m, out_top))
        * (1.0 - smoothstep(side * 0.5, side, out_bot));
    let clamped_px = [pixel[0].clamp(0.0, size[0]), pixel[1].clamp(0.0, size[1])];
    let clamped_uv = [
        clamped_px[0] / size[0].max(1.0),
        clamped_px[1] / size[1].max(1.0),
    ];
    let base_w = prism_base(v, clamped_uv, clamped_px, size);
    let front = moment.progress * 1.28;
    let near_front = 1.0 - smoothstep(0.08, 0.42, (base_w - front * 0.78).abs());
    let rim = 1.0
        - smoothstep(
            0.0,
            26.0,
            pixel[0]
                .abs()
                .min((pixel[0] - size[0]).abs())
                .min(pixel[1].abs().min((pixel[1] - size[1]).abs())),
        );
    let activity = near_front.max(rim * 0.85).clamp(0.0, 1.0) * env * m_fade;
    if activity <= 0.002 {
        return [0.0; 4];
    }
    let drift = [
        pixel[0] + (moment.seconds * 2.2 + pixel[1] * 0.04).sin() * 5.0,
        pixel[1] + moment.seconds * 38.0 + (1.0 - moment.progress) * 26.0,
    ];
    let cell = [(drift[0] / 22.0).floor(), (drift[1] / 22.0).floor()];
    let h = hash([cell[0] + 311.0, cell[1] + 173.0]);
    let h2 = hash([cell[0] + 509.0, cell[1] + 227.0]);
    let thresh = 1.0 - 0.55 * glint;
    let active_cell = smoothstep(thresh - 0.06, thresh + 0.06, h);
    let centre = [
        (cell[0] + 0.25 + 0.50 * h2) * 22.0,
        (cell[1] + 0.25 + 0.50 * fract(h * 19.0)) * 22.0,
    ];
    let d = [(drift[0] - centre[0]).abs(), (drift[1] - centre[1]).abs()];
    let diamond = d[0] * 1.15 + d[1] * 0.95;
    let rad = 2.0 + 2.0 * fract(h * 11.0);
    let shard_a = (1.0 - smoothstep(rad - 0.9, rad + 0.9, diamond)) * active_cell * activity;
    let core = 1.0 - smoothstep(0.0, rad * 0.48, diamond);
    let jewel = prism_jewel((h2 * 5.0).floor(), sapphire, ruby, gold);
    let col = mix3(jewel, mix3(gold, [1.0, 0.99, 0.95], 0.65), core * 0.85);
    let a = (shard_a * 0.95).clamp(0.0, 1.0);
    premultiplied(col, a)
}

/// A parameter as a theme file writes it: a number, or a colour `#rrggbb`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Written {
    Number(f32),
    Colour(Color),
}

impl Serialize for Effect {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(2))?;
        map.serialize_entry("name", self.kind.name())?;
        map.serialize_entry("parameters", &self.written())?;
        map.end()
    }
}

impl<'de> Deserialize<'de> for Effect {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct File {
            name: String,
            parameters: BTreeMap<String, Written>,
        }
        let file = File::deserialize(deserializer)?;
        let kind = Kind::named(&file.name).ok_or_else(|| {
            de::Error::custom(format!(
                "{:?} is no window effect SeedDesk has; it has {}",
                file.name,
                Kind::ALL.map(Kind::name).join(", ")
            ))
        })?;
        Self::new(kind, &file.parameters).map_err(de::Error::custom)
    }
}

#[cfg(test)]
#[path = "window_effect/tests.rs"]
mod tests;
