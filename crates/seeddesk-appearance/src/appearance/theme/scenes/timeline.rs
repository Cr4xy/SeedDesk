//! A session scene written down: what is drawn at each moment of it, as plain rectangles placed by
//! arithmetic over the scene's progress and the screen's own edges.
//!
//! A timeline is data. It has no loops but a counted repetition, reads no file, names no picture
//! and cannot spell words of its own: a [`SceneDraw::Readout`] is made of [`ReadoutToken`]s alone,
//! so nothing a theme writes can pass for a message on the lock screen. [`SceneTimeline::validate`]
//! refuses one written past the limits below, and the desktop drawing it stops at its own budget of
//! elements, covered pixels and arithmetic.

use serde::{Deserialize, Deserializer, Serialize};

/// Named values one timeline works out before it draws.
pub const MAX_VALUES: usize = 32;
/// Steps in one timeline.
pub const MAX_STEPS: usize = 48;
/// Things one step draws.
pub const MAX_STEP_DRAWS: usize = 8;
/// Conditions one step lists.
pub const MAX_CONDITIONS: usize = 4;
/// Times one step is repeated. A count worked out to more is cut off here.
pub const MAX_REPEAT: u32 = 1024;
/// Entries of one sum, product, minimum, maximum or pick.
pub const MAX_PARTS: usize = 8;
/// Numbers, names, operations and colours in one timeline together.
pub const MAX_NODES: usize = 2048;
/// How deep arithmetic or colours stand inside one another.
pub const MAX_DEPTH: usize = 16;
/// The largest number written, either side of nothing.
pub const MAX_NUMBER: f32 = 65_536.0;
/// Readouts in one timeline, the lines of one, and the tokens of one line.
pub const MAX_READOUTS: usize = 2;
pub const MAX_READOUT_LINES: usize = 8;
pub const MAX_READOUT_TOKENS: usize = 8;
/// Curtains in one timeline: each is the theme's whole curtain drawn again.
pub const MAX_CURTAINS: usize = 1;
/// Characters in the name of a value.
pub const MAX_NAME: usize = 32;

/// A whole scene, drawn afresh from its progress on every screen and at every frame.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SceneTimeline {
    /// Runs the scene from its end to its start.
    #[serde(default, skip_serializing_if = "is_default")]
    pub reversed: bool,
    /// Worked out in order, each from the ones before it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<SceneValue>,
    /// Drawn in order, each over the ones before it.
    pub steps: Vec<SceneStep>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SceneValue {
    pub name: String,
    pub is: SceneExpr,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SceneStep {
    /// Drawn while all of these hold. Looked at for each repetition on its own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub when: Vec<SceneCondition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat: Option<SceneRepeat>,
    pub draw: Vec<SceneDraw>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SceneCondition {
    /// The first is less than the second.
    Less(SceneExpr, SceneExpr),
    /// The first is less than the second or as large.
    AtMost(SceneExpr, SceneExpr),
}

/// Draws a step `count` times, with [`SceneOp::Index`] counting from nothing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SceneRepeat {
    pub count: SceneExpr,
    /// Spaces the repetitions evenly round a circle, each at its own [`SceneOp::X`] and
    /// [`SceneOp::Y`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub around: Option<SceneCircle>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SceneCircle {
    pub x: SceneExpr,
    pub y: SceneExpr,
    pub radius: SceneExpr,
    /// How far round the first repetition stands from the right, in radians.
    #[serde(default, skip_serializing_if = "is_default")]
    pub turn: SceneExpr,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum SceneDraw {
    Fill {
        #[serde(default, skip_serializing_if = "is_default")]
        area: SceneArea,
        color: SceneColor,
    },
    /// A soft light standing a few pixels out round `area`.
    Halo {
        #[serde(default, skip_serializing_if = "is_default")]
        area: SceneArea,
        color: SceneColor,
        strength: SceneExpr,
    },
    /// The theme's own curtain, with whatever it is marked with.
    Curtain {
        #[serde(default, skip_serializing_if = "is_default")]
        area: SceneArea,
    },
    /// Lines of the theme's fixed-width face. [`SceneOp::Index`] counts the lines and
    /// [`SceneOp::LineHeight`] is how high one stands.
    Readout {
        lines: Vec<Vec<ReadoutToken>>,
        left: SceneExpr,
        top: SceneExpr,
        /// The share of the line typed so far.
        shown: SceneExpr,
        /// A line reaching below this is left out.
        #[serde(default = "screen_bottom", skip_serializing_if = "is_screen_bottom")]
        above: SceneExpr,
        color: SceneColor,
    },
}

/// Where something stands. An edge left out is the screen's.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SceneArea {
    #[serde(skip_serializing_if = "is_screen_left")]
    pub left: SceneExpr,
    #[serde(skip_serializing_if = "is_screen_top")]
    pub top: SceneExpr,
    #[serde(skip_serializing_if = "is_screen_right")]
    pub right: SceneExpr,
    #[serde(skip_serializing_if = "is_screen_bottom")]
    pub bottom: SceneExpr,
}

impl Default for SceneArea {
    fn default() -> Self {
        Self {
            left: SceneOp::Left.into(),
            top: SceneOp::Top.into(),
            right: SceneOp::Right.into(),
            bottom: SceneOp::Bottom.into(),
        }
    }
}

/// All a readout can say. None of it names a person, a window, a file or a machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadoutToken {
    /// `> `
    Prompt,
    /// ` ........ `
    Leader,
    /// `_`
    Cursor,
    /// `SEEDDESK`
    Product,
    Identity,
    Screens,
    Windows,
    SystemsOnline,
    /// `OK`
    Ok,
    ScreenCount,
    /// How many windows stand open. Reads `OK` while the session is locked or ending, when only
    /// the person let in may be told.
    WindowCount,
}

/// A number, written as itself, or one worked out.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum SceneExpr {
    Number(f32),
    Op(Box<SceneOp>),
}

impl Default for SceneExpr {
    fn default() -> Self {
        Self::Number(0.0)
    }
}

impl From<f32> for SceneExpr {
    fn from(number: f32) -> Self {
        Self::Number(number)
    }
}

impl From<SceneOp> for SceneExpr {
    fn from(op: SceneOp) -> Self {
        Self::Op(Box::new(op))
    }
}

/// Written by hand rather than derived as untagged, so that a misspelt operation is named.
impl<'de> Deserialize<'de> for SceneExpr {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Expr;
        impl<'de> serde::de::Visitor<'de> for Expr {
            type Value = SceneExpr;
            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a number or an operation")
            }
            fn visit_f64<E>(self, number: f64) -> Result<SceneExpr, E> {
                Ok(SceneExpr::Number(number as f32))
            }
            fn visit_i64<E>(self, number: i64) -> Result<SceneExpr, E> {
                Ok(SceneExpr::Number(number as f32))
            }
            fn visit_u64<E>(self, number: u64) -> Result<SceneExpr, E> {
                Ok(SceneExpr::Number(number as f32))
            }
            fn visit_str<E: serde::de::Error>(self, name: &str) -> Result<SceneExpr, E> {
                SceneOp::deserialize(serde::de::value::StrDeserializer::new(name)).map(Into::into)
            }
            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                map: M,
            ) -> Result<SceneExpr, M::Error> {
                SceneOp::deserialize(serde::de::value::MapAccessDeserializer::new(map))
                    .map(Into::into)
            }
        }
        deserializer.deserialize_any(Expr)
    }
}

/// Positions and lengths are in logical pixels of the whole desktop, so a screen's edges are where
/// it stands among the others.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum SceneOp {
    /// How far through the scene this frame is, from 0 to 1.
    Progress,
    /// 1 where the scene ends by uncovering what stands under it — the lock screen or the session
    /// — and 0 where the session ends behind it.
    FadeBack,
    Left,
    Top,
    Right,
    Bottom,
    Width,
    Height,
    Pi,
    /// Which repetition or readout line this is, from 0, and how many there are.
    Index,
    Count,
    /// Where this repetition stands round its [`SceneCircle`].
    X,
    Y,
    LineHeight,
    /// One of the timeline's own [`values`](SceneTimeline::values).
    Value(String),
    Add(Vec<SceneExpr>),
    Sub(SceneExpr, SceneExpr),
    Mul(Vec<SceneExpr>),
    Div(SceneExpr, SceneExpr),
    Min(Vec<SceneExpr>),
    Max(Vec<SceneExpr>),
    Floor(SceneExpr),
    Ceil(SceneExpr),
    Round(SceneExpr),
    Abs(SceneExpr),
    Sin(SceneExpr),
    Cos(SceneExpr),
    /// How far `of` has come from `from` to `to`, held between 0 and 1 and eased.
    Phase {
        #[serde(default = "progress", skip_serializing_if = "is_progress")]
        of: SceneExpr,
        #[serde(default, skip_serializing_if = "is_default")]
        from: SceneExpr,
        #[serde(default = "whole", skip_serializing_if = "is_whole")]
        to: SceneExpr,
        #[serde(default, skip_serializing_if = "is_default")]
        ease: SceneEase,
    },
    /// The entry at `by`, starting over after the last.
    Pick {
        of: Vec<SceneExpr>,
        by: SceneExpr,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SceneEase {
    #[default]
    Linear,
    /// Slow at either end.
    Smooth,
    EaseIn,
    EaseOut,
    /// Past the end and back to it.
    EaseOutBack,
}

impl SceneEase {
    #[must_use]
    pub fn at(self, value: f32) -> f32 {
        let value = value.clamp(0.0, 1.0);
        match self {
            Self::Linear => value,
            Self::Smooth => value * value * (3.0 - 2.0 * value),
            Self::EaseIn => value * value * value,
            Self::EaseOut => {
                let left = 1.0 - value;
                1.0 - left * left * left
            }
            Self::EaseOutBack => {
                let value = value - 1.0;
                let overshoot = 1.6;
                1.0 + (overshoot + 1.0) * value * value * value + overshoot * value * value
            }
        }
    }
}

/// A colour of the theme, or one worked out of them. A scene has no colours of its own.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum SceneColor {
    Curtain,
    CurtainRule,
    Panel,
    PanelEdge,
    Text,
    /// The ring round the window holding the keyboard.
    Focus,
    /// The warm face a control lights to.
    Warm,
    RemoteControl,
    Active,
    Error,
    Warning,
    /// The darker of the theme's words and its curtain.
    Dark,
    /// From the first colour towards the second by a share.
    Mix(Box<SceneColor>, Box<SceneColor>, SceneExpr),
    /// The colour at a share of its strength.
    Fade(Box<SceneColor>, SceneExpr),
    /// The colour at `by`, starting over after the last.
    Pick {
        of: Vec<SceneColor>,
        by: SceneExpr,
    },
}

impl SceneTimeline {
    pub fn validate(&self) -> Result<(), String> {
        within("values", self.values.len(), MAX_VALUES)?;
        if self.steps.is_empty() {
            return Err("has no steps".into());
        }
        within("steps", self.steps.len(), MAX_STEPS)?;
        let mut check = Check::default();
        for value in &self.values {
            if value.name.is_empty()
                || value.name.len() > MAX_NAME
                || !value
                    .name
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
            {
                return Err(format!(
                    "names a value {:?}: use up to {MAX_NAME} lowercase letters, digits and underscores",
                    value.name.chars().take(MAX_NAME).collect::<String>()
                ));
            }
            if check.known.contains(&value.name.as_str()) {
                return Err(format!("names the value {:?} twice", value.name));
            }
            check.number(&value.is, Scope::default(), 0)?;
            check.known.push(&value.name);
        }
        for step in &self.steps {
            check.step(step)?;
        }
        Ok(())
    }
}

/// What an expression may name where it stands.
#[derive(Clone, Copy, Default)]
struct Scope {
    counted: bool,
    circled: bool,
    typed: bool,
}

#[derive(Default)]
struct Check<'a> {
    known: Vec<&'a str>,
    nodes: usize,
    readouts: usize,
    curtains: usize,
}

impl<'a> Check<'a> {
    fn node(&mut self, depth: usize) -> Result<(), String> {
        self.nodes += 1;
        within("numbers and colours", self.nodes, MAX_NODES)?;
        within("levels of arithmetic", depth + 1, MAX_DEPTH)
    }

    fn step(&mut self, step: &'a SceneStep) -> Result<(), String> {
        within("conditions on one step", step.when.len(), MAX_CONDITIONS)?;
        within("drawings in one step", step.draw.len(), MAX_STEP_DRAWS)?;
        let mut scope = Scope::default();
        if let Some(repeat) = &step.repeat {
            if let SceneExpr::Number(count) = repeat.count {
                if !(0.0..=MAX_REPEAT as f32).contains(&count) {
                    return Err(format!(
                        "repeats a step {count} times, not 0 to {MAX_REPEAT}"
                    ));
                }
            }
            self.number(&repeat.count, scope, 0)?;
            if let Some(around) = &repeat.around {
                for number in [&around.x, &around.y, &around.radius, &around.turn] {
                    self.number(number, scope, 0)?;
                }
                scope.circled = true;
            }
            scope.counted = true;
        }
        for condition in &step.when {
            let (SceneCondition::Less(left, right) | SceneCondition::AtMost(left, right)) =
                condition;
            self.number(left, scope, 0)?;
            self.number(right, scope, 0)?;
        }
        for draw in &step.draw {
            self.draw(draw, scope)?;
        }
        Ok(())
    }

    fn draw(&mut self, draw: &'a SceneDraw, scope: Scope) -> Result<(), String> {
        match draw {
            SceneDraw::Fill { area, color } => {
                self.area(area, scope)?;
                self.color(color, scope, 0)
            }
            SceneDraw::Halo {
                area,
                color,
                strength,
            } => {
                self.area(area, scope)?;
                self.color(color, scope, 0)?;
                self.number(strength, scope, 0)
            }
            SceneDraw::Curtain { area } => {
                self.curtains += 1;
                within("curtains", self.curtains, MAX_CURTAINS)?;
                once("curtain", scope)?;
                self.area(area, scope)
            }
            SceneDraw::Readout {
                lines,
                left,
                top,
                shown,
                above,
                color,
            } => {
                self.readouts += 1;
                within("readouts", self.readouts, MAX_READOUTS)?;
                once("readout", scope)?;
                within("readout lines", lines.len(), MAX_READOUT_LINES)?;
                for line in lines {
                    within("tokens on a line", line.len(), MAX_READOUT_TOKENS)?;
                }
                let scope = Scope {
                    counted: true,
                    typed: true,
                    circled: false,
                };
                for number in [left, top, shown, above] {
                    self.number(number, scope, 0)?;
                }
                self.color(color, scope, 0)
            }
        }
    }

    fn area(&mut self, area: &'a SceneArea, scope: Scope) -> Result<(), String> {
        for edge in [&area.left, &area.top, &area.right, &area.bottom] {
            self.number(edge, scope, 0)?;
        }
        Ok(())
    }

    fn color(&mut self, color: &'a SceneColor, scope: Scope, depth: usize) -> Result<(), String> {
        self.node(depth)?;
        match color {
            SceneColor::Mix(from, to, share) => {
                self.color(from, scope, depth + 1)?;
                self.color(to, scope, depth + 1)?;
                self.number(share, scope, depth + 1)
            }
            SceneColor::Fade(color, share) => {
                self.color(color, scope, depth + 1)?;
                self.number(share, scope, depth + 1)
            }
            SceneColor::Pick { of, by } => {
                parts(of.len())?;
                for color in of {
                    self.color(color, scope, depth + 1)?;
                }
                self.number(by, scope, depth + 1)
            }
            _ => Ok(()),
        }
    }

    fn number(&mut self, number: &'a SceneExpr, scope: Scope, depth: usize) -> Result<(), String> {
        self.node(depth)?;
        let op = match number {
            // Written so that a number that is none is refused too.
            SceneExpr::Number(number) if number.abs() <= MAX_NUMBER => return Ok(()),
            SceneExpr::Number(number) => {
                return Err(format!(
                    "holds the number {number}, past {MAX_NUMBER} either way"
                ))
            }
            SceneExpr::Op(op) => op.as_ref(),
        };
        let misplaced = match op {
            SceneOp::Index | SceneOp::Count if !scope.counted => "a repetition or a readout",
            SceneOp::X | SceneOp::Y if !scope.circled => "a repetition round a circle",
            SceneOp::LineHeight if !scope.typed => "a readout",
            _ => "",
        };
        if !misplaced.is_empty() {
            return Err(format!("uses {op:?} outside {misplaced}"));
        }
        match op {
            SceneOp::Value(name) if !self.known.contains(&name.as_str()) => Err(format!(
                "uses the value {:?} before naming it",
                name.chars().take(MAX_NAME).collect::<String>()
            )),
            SceneOp::Add(of) | SceneOp::Mul(of) | SceneOp::Min(of) | SceneOp::Max(of) => {
                self.numbers(of, scope, depth)
            }
            SceneOp::Pick { of, by } => {
                self.numbers(of, scope, depth)?;
                self.number(by, scope, depth + 1)
            }
            SceneOp::Sub(left, right) | SceneOp::Div(left, right) => {
                self.number(left, scope, depth + 1)?;
                self.number(right, scope, depth + 1)
            }
            SceneOp::Floor(of)
            | SceneOp::Ceil(of)
            | SceneOp::Round(of)
            | SceneOp::Abs(of)
            | SceneOp::Sin(of)
            | SceneOp::Cos(of) => self.number(of, scope, depth + 1),
            SceneOp::Phase { of, from, to, .. } => {
                for number in [of, from, to] {
                    self.number(number, scope, depth + 1)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn numbers(&mut self, of: &'a [SceneExpr], scope: Scope, depth: usize) -> Result<(), String> {
        parts(of.len())?;
        for number in of {
            self.number(number, scope, depth + 1)?;
        }
        Ok(())
    }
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

/// A curtain or a readout costs far more than a rectangle, so neither is repeated.
fn once(what: &str, scope: Scope) -> Result<(), String> {
    if scope.counted {
        return Err(format!("repeats a {what}"));
    }
    Ok(())
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

fn names(expr: &SceneExpr, named: &SceneOp) -> bool {
    matches!(expr, SceneExpr::Op(op) if **op == *named)
}

fn is_screen_left(expr: &SceneExpr) -> bool {
    names(expr, &SceneOp::Left)
}

fn is_screen_top(expr: &SceneExpr) -> bool {
    names(expr, &SceneOp::Top)
}

fn is_screen_right(expr: &SceneExpr) -> bool {
    names(expr, &SceneOp::Right)
}

fn screen_bottom() -> SceneExpr {
    SceneOp::Bottom.into()
}

fn is_screen_bottom(expr: &SceneExpr) -> bool {
    names(expr, &SceneOp::Bottom)
}

fn progress() -> SceneExpr {
    SceneOp::Progress.into()
}

fn is_progress(expr: &SceneExpr) -> bool {
    names(expr, &SceneOp::Progress)
}

fn whole() -> SceneExpr {
    SceneExpr::Number(1.0)
}

fn is_whole(expr: &SceneExpr) -> bool {
    *expr == whole()
}

#[cfg(test)]
#[path = "timeline_tests.rs"]
mod tests;
