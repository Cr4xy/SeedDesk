//! A reaction or a notification's personality written down: what is drawn at each moment of it, by
//! arithmetic over its progress and the box it decorates.
//!
//! A recipe is data. It has no loops but a counted repetition, reads no file, names no picture and
//! cannot spell words of its own: [`RecipeDraw::Word`] sets the one word SeedDesk hands it, so
//! nothing a theme writes can pass for a message. The limits below refuse one written past them,
//! and the renderer (`skin::reaction`) holds every frame to its own budget of arithmetic, drawing
//! and reach.

use super::super::Color;
use serde::{Deserialize, Deserializer, Serialize};
use std::sync::OnceLock;

/// Named values one recipe works out before it draws, and one step for each of its repetitions.
pub const MAX_VALUES: usize = 32;
pub const MAX_STEP_VALUES: usize = 16;
/// Steps in one recipe, all parts of a personality's together.
pub const MAX_STEPS: usize = 32;
/// Things one step draws.
pub const MAX_STEP_DRAWS: usize = 8;
/// Conditions listed in one place.
pub const MAX_CONDITIONS: usize = 4;
/// Times one step is repeated. A count worked out to more is cut off here.
pub const MAX_REPEAT: u32 = 64;
/// Entries of one sum, product, minimum, maximum or pick.
pub const MAX_PARTS: usize = 8;
/// Corners of one polygon.
pub const MAX_POINTS: usize = 32;
/// Numbers, names, operations and colours in one recipe together.
pub const MAX_NODES: usize = 1024;
/// How deep arithmetic or colours stand inside one another.
pub const MAX_DEPTH: usize = 16;
/// The largest number written, either side of nothing.
pub const MAX_NUMBER: f32 = 65_536.0;
/// Characters in the name of a value.
pub const MAX_NAME: usize = 32;

/// What a reaction draws over the box it concerns, afresh from its progress at every frame and, for
/// one of several pulses, in each of them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReactionRecipe {
    /// Worked out in order, each from the ones before it.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "at_most::<_, _, MAX_VALUES>"
    )]
    pub values: Vec<RecipeValue>,
    /// Drawn in order, each over the ones before it.
    #[serde(deserialize_with = "at_most::<_, _, MAX_STEPS>")]
    pub steps: Vec<RecipeStep>,
}

/// What a personality draws on and round a notification's card.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PersonalityRecipe {
    #[serde(
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "at_most::<_, _, MAX_VALUES>"
    )]
    pub values: Vec<RecipeValue>,
    /// Part of the card for as long as it stands, and so without progress. Whatever would lie on
    /// the card's words is left out.
    #[serde(
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "at_most::<_, _, MAX_STEPS>"
    )]
    pub inside: Vec<RecipeStep>,
    /// Played behind the card once it has landed.
    #[serde(
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "at_most::<_, _, MAX_STEPS>"
    )]
    pub under: Vec<RecipeStep>,
    /// Played over the card once it has landed.
    #[serde(
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "at_most::<_, _, MAX_STEPS>"
    )]
    pub over: Vec<RecipeStep>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reveal: Option<RecipeReveal>,
}

/// Uncovers the card's words in reading order once it has landed, rather than all at once. Only the
/// drawing of them waits: a screen reader has them from the start, and they are never held back
/// under reduced motion, high contrast or with screen effects off.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecipeReveal {
    /// How far through the personality the first word is uncovered, and how far the last, from 0
    /// to 1. Between them it only ever goes on, so no word is taken away again.
    #[serde(default, skip_serializing_if = "is_default")]
    pub from: f32,
    #[serde(default = "end", skip_serializing_if = "is_end")]
    pub to: f32,
    #[serde(default, skip_serializing_if = "is_default")]
    pub ease: RecipeEase,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecipeValue {
    pub name: String,
    pub is: RecipeExpr,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecipeStep {
    /// How many times the step is drawn, with [`RecipeOp::Index`] counting from nothing; once
    /// where unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat: Option<RecipeExpr>,
    /// Worked out for each repetition on its own, from the recipe's values and the ones before it.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "at_most::<_, _, MAX_STEP_VALUES>"
    )]
    pub values: Vec<RecipeValue>,
    /// Drawn while all of these hold. Looked at for each repetition on its own.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "at_most::<_, _, MAX_CONDITIONS>"
    )]
    pub when: Vec<RecipeCondition>,
    #[serde(deserialize_with = "at_most::<_, _, MAX_STEP_DRAWS>")]
    pub draw: Vec<RecipeDraw>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecipeCondition {
    /// The first is less than the second.
    Less(RecipeExpr, RecipeExpr),
    /// The first is less than the second or as large.
    AtMost(RecipeExpr, RecipeExpr),
}

/// Places are measured from the top left corner of the box the recipe decorates, wherever that
/// stands, and like sizes in the surface's own units, [`RecipeOp::Unit`] of them to a logical pixel.
/// The sizes of corners, outlines, glows and words are in logical pixels.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum RecipeDraw {
    Fill {
        #[serde(default, skip_serializing_if = "is_default")]
        area: RecipeArea,
        color: RecipeColor,
    },
    /// A box, with a fill, an outline just inside it and a glow, each optional.
    Box {
        #[serde(default, skip_serializing_if = "is_default")]
        area: RecipeArea,
        #[serde(default, skip_serializing_if = "is_default")]
        corners: RecipeCorners,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fill: Option<RecipeFill>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        edge: Option<RecipeEdge>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        glow: Option<RecipeGlow>,
    },
    /// The light round a box alone.
    Glow {
        #[serde(default, skip_serializing_if = "is_default")]
        area: RecipeArea,
        #[serde(default, skip_serializing_if = "is_default")]
        corners: RecipeCorners,
        glow: RecipeGlow,
    },
    Line {
        from: [RecipeExpr; 2],
        to: [RecipeExpr; 2],
        width: RecipeExpr,
        color: RecipeColor,
    },
    Polygon {
        #[serde(deserialize_with = "at_most::<_, _, MAX_POINTS>")]
        points: Vec<[RecipeExpr; 2]>,
        color: RecipeColor,
    },
    /// The word SeedDesk says with the reaction, centred in `area` in the theme's heading face.
    /// Nothing is drawn for a reaction it says none with.
    Word {
        #[serde(default, skip_serializing_if = "is_default")]
        area: RecipeArea,
        size: RecipeExpr,
        /// How high its line is, to the nearest whole pixel.
        line_height: RecipeExpr,
        color: RecipeColor,
    },
}

/// Where something stands; the box the recipe decorates where nothing is written. Its sides are
/// rounded to whole units, and it is never narrower or lower than one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RecipeArea {
    #[serde(skip_serializing_if = "is_default")]
    pub left: RecipeExpr,
    #[serde(skip_serializing_if = "is_default")]
    pub top: RecipeExpr,
    #[serde(skip_serializing_if = "is_width")]
    pub width: RecipeExpr,
    #[serde(skip_serializing_if = "is_height")]
    pub height: RecipeExpr,
    /// Drawn in by this on every side, to the nearest whole unit, after its sides are rounded.
    #[serde(skip_serializing_if = "is_default")]
    pub inset: RecipeExpr,
    /// Cut off at the sides of the box the recipe decorates.
    #[serde(skip_serializing_if = "is_default")]
    pub clip: bool,
}

impl Default for RecipeArea {
    fn default() -> Self {
        Self {
            left: RecipeExpr::default(),
            top: RecipeExpr::default(),
            width: RecipeOp::Width.into(),
            height: RecipeOp::Height.into(),
            inset: RecipeExpr::default(),
            clip: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum RecipeCorners {
    #[default]
    Square,
    /// Those of the box the recipe decorates.
    Own,
    Round(RecipeCorner),
    /// One straight cut across each corner.
    Cut(RecipeCorner),
    /// Carved inward.
    Scoop(RecipeCorner),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecipeCorner {
    pub size: RecipeExpr,
    /// Which corners take the form, clockwise from the top left; the others are square.
    #[serde(default = "all_four", skip_serializing_if = "is_all_four")]
    pub keep: [bool; 4],
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum RecipeFill {
    Solid(RecipeColor),
    /// From one point of the box to another, both as shares of it.
    Linear {
        from: [f32; 2],
        to: [f32; 2],
        colors: [RecipeColor; 2],
    },
    Radial {
        center: [f32; 2],
        radius: f32,
        colors: [RecipeColor; 2],
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecipeEdge {
    pub width: RecipeExpr,
    pub color: RecipeColor,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecipeGlow {
    #[serde(default, skip_serializing_if = "is_default")]
    pub offset: [RecipeExpr; 2],
    pub blur: RecipeExpr,
    #[serde(default, skip_serializing_if = "is_default")]
    pub spread: RecipeExpr,
    pub color: RecipeColor,
}

/// A number, written as itself, or one worked out.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum RecipeExpr {
    Number(f32),
    Op(Box<RecipeOp>),
}

impl Default for RecipeExpr {
    fn default() -> Self {
        Self::Number(0.0)
    }
}

impl From<RecipeOp> for RecipeExpr {
    fn from(op: RecipeOp) -> Self {
        Self::Op(Box::new(op))
    }
}

/// Written by hand rather than derived as untagged, so that a misspelt operation is named.
impl<'de> Deserialize<'de> for RecipeExpr {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Expr;
        impl<'de> serde::de::Visitor<'de> for Expr {
            type Value = RecipeExpr;
            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a number or an operation")
            }
            fn visit_f64<E>(self, number: f64) -> Result<RecipeExpr, E> {
                Ok(RecipeExpr::Number(number as f32))
            }
            fn visit_i64<E>(self, number: i64) -> Result<RecipeExpr, E> {
                Ok(RecipeExpr::Number(number as f32))
            }
            fn visit_u64<E>(self, number: u64) -> Result<RecipeExpr, E> {
                Ok(RecipeExpr::Number(number as f32))
            }
            fn visit_str<E: serde::de::Error>(self, name: &str) -> Result<RecipeExpr, E> {
                RecipeOp::deserialize(serde::de::value::StrDeserializer::new(name)).map(Into::into)
            }
            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                map: M,
            ) -> Result<RecipeExpr, M::Error> {
                RecipeOp::deserialize(serde::de::value::MapAccessDeserializer::new(map))
                    .map(Into::into)
            }
        }
        deserializer.deserialize_any(Expr)
    }
}

/// The name of a value, and once validated which of those in reach it is, so that nobody compares
/// names while drawing.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub struct RecipeName {
    name: String,
    at: OnceLock<usize>,
}

impl RecipeName {
    /// Where it stands among the recipe's values and, after them, its step's.
    #[must_use]
    pub fn at(&self) -> Option<usize> {
        self.at.get().copied()
    }

    #[must_use]
    pub fn is(&self, name: &str) -> bool {
        self.name == name
    }
}

impl PartialEq for RecipeName {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

impl From<String> for RecipeName {
    fn from(name: String) -> Self {
        Self {
            name,
            at: OnceLock::new(),
        }
    }
}

impl From<RecipeName> for String {
    fn from(name: RecipeName) -> Self {
        name.name
    }
}

/// One that comes to no finite number leaves out whatever is made from it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum RecipeOp {
    /// How far through it is, from 0 to 1: a pulse of a reaction, or a personality from the moment
    /// its card has landed.
    Progress,
    /// How long that takes, in milliseconds.
    Duration,
    /// How wide and how high the box is that the recipe decorates.
    Width,
    Height,
    /// How many of the surface's units a logical pixel is.
    Unit,
    Pi,
    /// How many colours the reaction or personality names.
    Colours,
    /// How many letters the reaction's word has.
    Letters,
    /// Which repetition of its step this is, from 0, and how many there are.
    Index,
    Count,
    /// Where the next word is to be uncovered ([`PersonalityRecipe::reveal`]), and after the last
    /// word once all are: how far along its line, and that line's top and height.
    CaretLeft,
    CaretTop,
    CaretHeight,
    /// One of the recipe's or step's own values.
    Value(RecipeName),
    /// A share from 0 to 1 drawn by lot, the same for the same number as long as one reaction
    /// plays.
    Scatter(RecipeExpr),
    Add(#[serde(deserialize_with = "at_most::<_, _, MAX_PARTS>")] Vec<RecipeExpr>),
    Sub(RecipeExpr, RecipeExpr),
    Mul(#[serde(deserialize_with = "at_most::<_, _, MAX_PARTS>")] Vec<RecipeExpr>),
    Div(RecipeExpr, RecipeExpr),
    /// What is left of the first after taking away the second as often as it goes.
    Mod(RecipeExpr, RecipeExpr),
    Min(#[serde(deserialize_with = "at_most::<_, _, MAX_PARTS>")] Vec<RecipeExpr>),
    Max(#[serde(deserialize_with = "at_most::<_, _, MAX_PARTS>")] Vec<RecipeExpr>),
    Floor(RecipeExpr),
    Ceil(RecipeExpr),
    Round(RecipeExpr),
    Abs(RecipeExpr),
    Sin(RecipeExpr),
    Cos(RecipeExpr),
    /// How far `of` has come from `from` to `to`, held between 0 and 1 and eased.
    Phase {
        #[serde(default = "progress", skip_serializing_if = "is_progress")]
        of: RecipeExpr,
        #[serde(default, skip_serializing_if = "is_default")]
        from: RecipeExpr,
        #[serde(default = "whole", skip_serializing_if = "is_whole")]
        to: RecipeExpr,
        #[serde(default, skip_serializing_if = "is_default")]
        ease: RecipeEase,
    },
    /// Up from 0 to 1 over the first `rise` of the way and back down over the last `fall`.
    Envelope {
        #[serde(default = "progress", skip_serializing_if = "is_progress")]
        of: RecipeExpr,
        #[serde(default, skip_serializing_if = "is_default")]
        rise: RecipeExpr,
        #[serde(default, skip_serializing_if = "is_default")]
        fall: RecipeExpr,
    },
    /// The entry at `by`, starting over after the last.
    Pick {
        #[serde(deserialize_with = "at_most::<_, _, MAX_PARTS>")]
        of: Vec<RecipeExpr>,
        by: RecipeExpr,
    },
    /// `then` while all of `when` hold, and `or` otherwise.
    Choose {
        #[serde(deserialize_with = "at_most::<_, _, MAX_CONDITIONS>")]
        when: Vec<RecipeCondition>,
        then: RecipeExpr,
        or: RecipeExpr,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecipeEase {
    #[default]
    Linear,
    /// Slow at either end.
    Smooth,
    EaseIn,
    EaseOut,
    /// Past the end and back to it.
    EaseOutBack,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum RecipeColor {
    /// The first colour the reaction or personality names, or the surface's own for it.
    Main,
    /// The colour it names at `at`, counting from 0, or `or` where it names fewer: `main` where
    /// that is unset.
    Colour {
        at: RecipeExpr,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        or: Option<Box<RecipeColor>>,
    },
    /// What the event itself is shown in: a passing gate's green, a failing one's red.
    Event,
    /// A notification's accent, the colour its words are set in, and the card under them.
    Accent,
    Ink,
    Ground,
    Literal(Color),
    /// The colour at a share of its strength.
    Fade(Box<RecipeColor>, RecipeExpr),
    /// From the first towards the second by a share from 0 to 1.
    Mix(Box<RecipeColor>, Box<RecipeColor>, RecipeExpr),
    /// Towards black below zero and white above, keeping its strength.
    Shade(Box<RecipeColor>, RecipeExpr),
    /// The colour at `by`, starting over after the last.
    Pick {
        #[serde(deserialize_with = "at_most::<_, _, MAX_PARTS>")]
        of: Vec<RecipeColor>,
        by: RecipeExpr,
    },
}

/// What a number or a colour is worked out from that not every part of a recipe has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reading {
    Progress,
    Scatter,
    Letters,
    Event,
    Card,
    Caret,
    Count,
}

#[derive(Clone, Copy, Default)]
struct Readings(u8);

impl Readings {
    fn of(readings: &[Reading]) -> Self {
        readings
            .iter()
            .fold(Self::default(), |all, one| all.with(*one))
    }

    const fn with(self, reading: Reading) -> Self {
        Self(self.0 | 1 << reading as u8)
    }

    const fn has(self, reading: Reading) -> bool {
        self.0 & (1 << reading as u8) != 0
    }
}

impl Reading {
    const ALL: [Self; 7] = [
        Self::Progress,
        Self::Scatter,
        Self::Letters,
        Self::Event,
        Self::Card,
        Self::Caret,
        Self::Count,
    ];

    const fn refusal(self) -> &'static str {
        match self {
            Self::Progress => "moves what stands still: only `under` and `over` have progress",
            Self::Scatter => "scatters where nothing is drawn by lot: on a card only `under` is",
            Self::Letters => "uses a reaction's word, which a notification has none of",
            Self::Event => "uses `event`, which a notification has none of: use `accent` or `ink`",
            Self::Card => "uses a notification's `accent`, `ink` or `ground` in a reaction",
            Self::Caret => "uses the caret outside `over`, or without a `reveal`",
            Self::Count => "uses `index` or `count` outside a repeated step",
        }
    }
}

impl ReactionRecipe {
    pub(in crate::appearance) fn validate(&self) -> Result<(), String> {
        let readings = Readings::of(&[
            Reading::Progress,
            Reading::Scatter,
            Reading::Letters,
            Reading::Event,
        ]);
        let mut check = Check::default();
        check.values(&self.values, MAX_VALUES, readings)?;
        if self.steps.is_empty() {
            return Err("has no steps".into());
        }
        check.steps(&self.steps, readings)
    }
}

impl PersonalityRecipe {
    pub(in crate::appearance) fn validate(&self) -> Result<(), String> {
        let under = Readings::of(&[Reading::Progress, Reading::Scatter, Reading::Card]);
        let mut over = Readings::of(&[Reading::Progress, Reading::Card]);
        let mut check = Check::default();
        check.values(&self.values, MAX_VALUES, under)?;
        if let Some(reveal) = &self.reveal {
            // A NaN is in no range.
            if !(0.0..1.0).contains(&reveal.from)
                || !(0.0..=1.0).contains(&reveal.to)
                || reveal.from >= reveal.to
            {
                return Err("has a `reveal` that does not run on from 0 to 1".into());
            }
            if reveal.ease == RecipeEase::EaseOutBack {
                return Err("has a `reveal` that would cover words again".into());
            }
            over = over.with(Reading::Caret);
        }
        if self.reveal.is_none()
            && [&self.inside, &self.under, &self.over]
                .iter()
                .all(|steps| steps.is_empty())
        {
            return Err("has no steps".into());
        }
        check
            .steps(&self.inside, Readings::of(&[Reading::Card]))
            .map_err(|reason| format!("{reason} (in `inside`)"))?;
        check
            .steps(&self.under, under)
            .map_err(|reason| format!("{reason} (in `under`)"))?;
        check
            .steps(&self.over, over)
            .map_err(|reason| format!("{reason} (in `over`)"))
    }
}

#[derive(Default)]
struct Check<'a> {
    /// The values named so far, and what each was worked out from.
    known: Vec<(&'a str, Readings)>,
    /// What the expression being looked at is worked out from.
    read: Readings,
    nodes: usize,
    steps: usize,
}

impl<'a> Check<'a> {
    fn node(&mut self, depth: usize) -> Result<(), String> {
        self.nodes += 1;
        within("numbers and colours", self.nodes, MAX_NODES)?;
        within("levels of arithmetic", depth + 1, MAX_DEPTH)
    }

    fn reads(&mut self, reading: Reading, allowed: Readings) -> Result<(), String> {
        self.read = self.read.with(reading);
        if allowed.has(reading) {
            Ok(())
        } else {
            Err(reading.refusal().into())
        }
    }

    fn values(
        &mut self,
        values: &'a [RecipeValue],
        most: usize,
        allowed: Readings,
    ) -> Result<(), String> {
        within("values in one place", values.len(), most)?;
        for value in values {
            if value.name.is_empty()
                || value.name.len() > MAX_NAME
                || !value
                    .name
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
            {
                return Err(format!(
                    "names a value {:?}: use up to {MAX_NAME} lowercase letters, digits and underscores",
                    shortened(&value.name)
                ));
            }
            if self.known.iter().any(|(name, _)| *name == value.name) {
                return Err(format!("names the value {:?} twice", value.name));
            }
            self.read = Readings::default();
            self.number(&value.is, allowed, 0)?;
            self.known.push((&value.name, self.read));
        }
        Ok(())
    }

    fn steps(&mut self, steps: &'a [RecipeStep], allowed: Readings) -> Result<(), String> {
        self.steps += steps.len();
        within("steps", self.steps, MAX_STEPS)?;
        for step in steps {
            self.step(step, allowed)?;
        }
        Ok(())
    }

    fn step(&mut self, step: &'a RecipeStep, mut allowed: Readings) -> Result<(), String> {
        within("drawings in one step", step.draw.len(), MAX_STEP_DRAWS)?;
        if step.draw.is_empty() {
            return Err("has a step drawing nothing".into());
        }
        if let Some(repeat) = &step.repeat {
            if let RecipeExpr::Number(count) = repeat {
                if !(1.0..=MAX_REPEAT as f32).contains(count) {
                    return Err(format!(
                        "repeats a step {count} times, not 1 to {MAX_REPEAT}"
                    ));
                }
            }
            self.number(repeat, allowed, 0)?;
            allowed = allowed.with(Reading::Count);
        }
        let outside = self.known.len();
        self.values(&step.values, MAX_STEP_VALUES, allowed)?;
        self.conditions(&step.when, allowed, 0)?;
        for draw in &step.draw {
            self.draw(draw, allowed)?;
        }
        self.known.truncate(outside);
        Ok(())
    }

    fn conditions(
        &mut self,
        conditions: &'a [RecipeCondition],
        allowed: Readings,
        depth: usize,
    ) -> Result<(), String> {
        within("conditions in one place", conditions.len(), MAX_CONDITIONS)?;
        for condition in conditions {
            let (RecipeCondition::Less(left, right) | RecipeCondition::AtMost(left, right)) =
                condition;
            self.number(left, allowed, depth)?;
            self.number(right, allowed, depth)?;
        }
        Ok(())
    }

    fn draw(&mut self, draw: &'a RecipeDraw, allowed: Readings) -> Result<(), String> {
        match draw {
            RecipeDraw::Fill { area, color } => {
                self.area(area, allowed)?;
                self.color(color, allowed, 0)
            }
            RecipeDraw::Box {
                area,
                corners,
                fill,
                edge,
                glow,
            } => {
                if fill.is_none() && edge.is_none() && glow.is_none() {
                    return Err("draws a box without a fill, an edge or a glow".into());
                }
                self.area(area, allowed)?;
                self.corners(corners, allowed)?;
                if let Some(fill) = fill {
                    self.fill(fill, allowed)?;
                }
                if let Some(edge) = edge {
                    self.number(&edge.width, allowed, 0)?;
                    self.color(&edge.color, allowed, 0)?;
                }
                glow.as_ref()
                    .map_or(Ok(()), |glow| self.glow(glow, allowed))
            }
            RecipeDraw::Glow {
                area,
                corners,
                glow,
            } => {
                self.area(area, allowed)?;
                self.corners(corners, allowed)?;
                self.glow(glow, allowed)
            }
            RecipeDraw::Line {
                from,
                to,
                width,
                color,
            } => {
                for number in from.iter().chain(to).chain([width]) {
                    self.number(number, allowed, 0)?;
                }
                self.color(color, allowed, 0)
            }
            RecipeDraw::Polygon { points, color } => {
                within("points in one polygon", points.len(), MAX_POINTS)?;
                if points.len() < 3 {
                    return Err("has a polygon of fewer than 3 points".into());
                }
                for number in points.iter().flatten() {
                    self.number(number, allowed, 0)?;
                }
                self.color(color, allowed, 0)
            }
            RecipeDraw::Word {
                area,
                size,
                line_height,
                color,
            } => {
                self.reads(Reading::Letters, allowed)?;
                self.area(area, allowed)?;
                self.number(size, allowed, 0)?;
                self.number(line_height, allowed, 0)?;
                self.color(color, allowed, 0)
            }
        }
    }

    fn area(&mut self, area: &'a RecipeArea, allowed: Readings) -> Result<(), String> {
        for number in [
            &area.left,
            &area.top,
            &area.width,
            &area.height,
            &area.inset,
        ] {
            self.number(number, allowed, 0)?;
        }
        Ok(())
    }

    fn corners(&mut self, corners: &'a RecipeCorners, allowed: Readings) -> Result<(), String> {
        match corners {
            RecipeCorners::Square | RecipeCorners::Own => Ok(()),
            RecipeCorners::Round(corner)
            | RecipeCorners::Cut(corner)
            | RecipeCorners::Scoop(corner) => self.number(&corner.size, allowed, 0),
        }
    }

    fn fill(&mut self, fill: &'a RecipeFill, allowed: Readings) -> Result<(), String> {
        let (numbers, colors) = match fill {
            RecipeFill::Solid(color) => return self.color(color, allowed, 0),
            RecipeFill::Linear { from, to, colors } => ([from[0], from[1], to[0], to[1]], colors),
            RecipeFill::Radial {
                center,
                radius,
                colors,
            } => {
                // A radius of nothing divides by it.
                if *radius <= 0.0 {
                    return Err("has a round fill without a radius".into());
                }
                ([center[0], center[1], *radius, 0.0], colors)
            }
        };
        // A NaN is in no range.
        if !numbers
            .iter()
            .all(|number| (-MAX_SHARE..=MAX_SHARE).contains(number))
        {
            return Err(format!(
                "has a fill reaching past {MAX_SHARE} times its box"
            ));
        }
        for color in colors {
            self.color(color, allowed, 0)?;
        }
        Ok(())
    }

    fn glow(&mut self, glow: &'a RecipeGlow, allowed: Readings) -> Result<(), String> {
        for number in glow.offset.iter().chain([&glow.blur, &glow.spread]) {
            self.number(number, allowed, 0)?;
        }
        self.color(&glow.color, allowed, 0)
    }

    fn color(
        &mut self,
        color: &'a RecipeColor,
        allowed: Readings,
        depth: usize,
    ) -> Result<(), String> {
        self.node(depth)?;
        match color {
            RecipeColor::Main | RecipeColor::Literal(_) => Ok(()),
            RecipeColor::Event => self.reads(Reading::Event, allowed),
            RecipeColor::Accent | RecipeColor::Ink | RecipeColor::Ground => {
                self.reads(Reading::Card, allowed)
            }
            RecipeColor::Colour { at, or } => {
                self.number(at, allowed, depth + 1)?;
                or.as_ref()
                    .map_or(Ok(()), |or| self.color(or, allowed, depth + 1))
            }
            RecipeColor::Fade(color, share) | RecipeColor::Shade(color, share) => {
                self.color(color, allowed, depth + 1)?;
                self.number(share, allowed, depth + 1)
            }
            RecipeColor::Mix(from, to, share) => {
                self.color(from, allowed, depth + 1)?;
                self.color(to, allowed, depth + 1)?;
                self.number(share, allowed, depth + 1)
            }
            RecipeColor::Pick { of, by } => {
                parts(of.len())?;
                for color in of {
                    self.color(color, allowed, depth + 1)?;
                }
                self.number(by, allowed, depth + 1)
            }
        }
    }

    fn number(
        &mut self,
        number: &'a RecipeExpr,
        allowed: Readings,
        depth: usize,
    ) -> Result<(), String> {
        self.node(depth)?;
        let op = match number {
            // Written so that a number that is none is refused too.
            RecipeExpr::Number(number) if number.abs() <= MAX_NUMBER => return Ok(()),
            RecipeExpr::Number(number) => {
                return Err(format!(
                    "holds the number {number}, past {MAX_NUMBER} either way"
                ))
            }
            RecipeExpr::Op(op) => op.as_ref(),
        };
        match op {
            RecipeOp::Progress => self.reads(Reading::Progress, allowed),
            RecipeOp::Letters => self.reads(Reading::Letters, allowed),
            RecipeOp::Index | RecipeOp::Count => self.reads(Reading::Count, allowed),
            RecipeOp::CaretLeft | RecipeOp::CaretTop | RecipeOp::CaretHeight => {
                self.reads(Reading::Caret, allowed)
            }
            RecipeOp::Duration
            | RecipeOp::Width
            | RecipeOp::Height
            | RecipeOp::Unit
            | RecipeOp::Pi
            | RecipeOp::Colours => Ok(()),
            RecipeOp::Value(name) => {
                let at = self
                    .known
                    .iter()
                    .position(|(known, _)| *known == name.name)
                    .ok_or_else(|| {
                        let name = shortened(&name.name);
                        format!("uses the value {name:?} before naming it")
                    })?;
                // The same each time: where a value stands is how the recipe is written.
                let _ = name.at.set(at);
                let read = self.known[at].1;
                Reading::ALL
                    .into_iter()
                    .filter(|reading| read.has(*reading))
                    .try_for_each(|reading| self.reads(reading, allowed))
            }
            RecipeOp::Scatter(of) => {
                self.reads(Reading::Scatter, allowed)?;
                self.number(of, allowed, depth + 1)
            }
            RecipeOp::Add(of) | RecipeOp::Mul(of) | RecipeOp::Min(of) | RecipeOp::Max(of) => {
                self.numbers(of, allowed, depth)
            }
            RecipeOp::Pick { of, by } => {
                self.numbers(of, allowed, depth)?;
                self.number(by, allowed, depth + 1)
            }
            RecipeOp::Sub(left, right)
            | RecipeOp::Div(left, right)
            | RecipeOp::Mod(left, right) => {
                self.number(left, allowed, depth + 1)?;
                self.number(right, allowed, depth + 1)
            }
            RecipeOp::Floor(of)
            | RecipeOp::Ceil(of)
            | RecipeOp::Round(of)
            | RecipeOp::Abs(of)
            | RecipeOp::Sin(of)
            | RecipeOp::Cos(of) => self.number(of, allowed, depth + 1),
            RecipeOp::Phase { of, from, to, .. } => {
                for number in [of, from, to] {
                    self.number(number, allowed, depth + 1)?;
                }
                Ok(())
            }
            RecipeOp::Envelope { of, rise, fall } => {
                for number in [of, rise, fall] {
                    self.number(number, allowed, depth + 1)?;
                }
                Ok(())
            }
            RecipeOp::Choose { when, then, or } => {
                if when.is_empty() {
                    return Err("chooses without a condition".into());
                }
                self.conditions(when, allowed, depth + 1)?;
                self.number(then, allowed, depth + 1)?;
                self.number(or, allowed, depth + 1)
            }
        }
    }

    fn numbers(
        &mut self,
        of: &'a [RecipeExpr],
        allowed: Readings,
        depth: usize,
    ) -> Result<(), String> {
        parts(of.len())?;
        for number in of {
            self.number(number, allowed, depth + 1)?;
        }
        Ok(())
    }
}

/// How far past its box, in shares of it, a gradient may start or end.
const MAX_SHARE: f32 = 8.0;

fn shortened(name: &str) -> String {
    name.chars().take(MAX_NAME).collect()
}

fn within(what: &str, count: usize, most: usize) -> Result<(), String> {
    if count > most {
        return Err(format!("has more than {most} {what}"));
    }
    Ok(())
}

fn parts(count: usize) -> Result<(), String> {
    if count == 0 {
        return Err("has an operation over nothing".into());
    }
    within("parts in one operation", count, MAX_PARTS)
}

/// Reads a list, refusing it at the first entry too many rather than holding all of it first.
fn at_most<'de, D, T, const MOST: usize>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct List<T, const MOST: usize>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>, const MOST: usize> serde::de::Visitor<'de> for List<T, MOST> {
        type Value = Vec<T>;
        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(formatter, "a list of at most {MOST}")
        }
        fn visit_seq<S: serde::de::SeqAccess<'de>>(
            self,
            mut sequence: S,
        ) -> Result<Self::Value, S::Error> {
            let mut entries = Vec::new();
            while let Some(entry) = sequence.next_element()? {
                if entries.len() == MOST {
                    return Err(serde::de::Error::invalid_length(MOST + 1, &self));
                }
                entries.push(entry);
            }
            Ok(entries)
        }
    }
    deserializer.deserialize_seq(List::<T, MOST>(std::marker::PhantomData))
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

const fn all_four() -> [bool; 4] {
    [true; 4]
}

fn is_all_four(keep: &[bool; 4]) -> bool {
    *keep == all_four()
}

fn names(expr: &RecipeExpr, named: &RecipeOp) -> bool {
    matches!(expr, RecipeExpr::Op(op) if **op == *named)
}

const fn end() -> f32 {
    1.0
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde hands the field by reference.
fn is_end(to: &f32) -> bool {
    *to == end()
}

fn is_width(expr: &RecipeExpr) -> bool {
    names(expr, &RecipeOp::Width)
}

fn is_height(expr: &RecipeExpr) -> bool {
    names(expr, &RecipeOp::Height)
}

fn progress() -> RecipeExpr {
    RecipeOp::Progress.into()
}

fn is_progress(expr: &RecipeExpr) -> bool {
    names(expr, &RecipeOp::Progress)
}

fn whole() -> RecipeExpr {
    RecipeExpr::Number(1.0)
}

fn is_whole(expr: &RecipeExpr) -> bool {
    *expr == whole()
}

#[cfg(test)]
#[path = "recipe_tests.rs"]
mod tests;
