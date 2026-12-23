//! Draws the [`ReactionRecipe`]s and [`PersonalityRecipe`]s a theme wrote.
//!
//! Whatever a recipe says, one frame of it stays within [`MAX_EVALUATED`] operations,
//! [`MAX_CALLS`] painter calls, [`MAX_LAYERS`] times the pixels within its reach, and that reach
//! itself ([`Reach`]); the rest of the frame is left out. So is whatever is made from a number that
//! is none.

use super::super::super::theme::reactions::recipe::{
    PersonalityRecipe, ReactionRecipe, RecipeArea, RecipeColor, RecipeCondition, RecipeCorner,
    RecipeCorners, RecipeDraw, RecipeEase, RecipeExpr, RecipeFill, RecipeGlow, RecipeOp,
    RecipeReveal, RecipeStep, RecipeValue, MAX_REPEAT,
};
use super::super::super::theme::reactions::{Personality, Reaction};
use super::super::super::theme::{Color, FaceRole, TextStyle};
use super::super::{
    Align, Area, Corner, Corners, Edge, Fill, Glow, Painter, Part, Point, Shaped, Text,
};
use super::{
    boxed, ease_back, ease_in_out, ease_out, envelope, faded, mixed, on_card, scatter, within,
    Card, Inks, Shown,
};

/// Numbers and colours worked out for one frame.
pub(super) const MAX_EVALUATED: u32 = 4096;
/// Painter calls of one frame. A shaped box counts for two, a glow for two more, and a polygon or a
/// word for eight.
pub(super) const MAX_CALLS: u32 = 96;
/// How many times over one frame may paint everything within its reach.
pub(super) const MAX_LAYERS: f32 = 8.0;
/// How far past the box it decorates a recipe draws, in logical pixels: as far as the box itself is
/// wide or high, between these.
pub(super) const MARGIN: [f32; 2] = [48.0, 128.0];
/// The most a glow may stand out from what it is round, beside the margin.
pub(super) const MAX_BLUR: f32 = 32.0;
pub(super) const MAX_SPREAD: f32 = 16.0;
const MAX_EDGE: f32 = 16.0;
const MAX_LINE: f32 = 32.0;
const MAX_CORNER: f32 = 4096.0;
const MAX_WORD: f32 = 96.0;
/// Further out than any display, and well within what an [`Area`] adds up in.
const MAX_PLACE: f32 = 1_000_000.0;

/// How far a frame may draw. What is filled or only glows stays close to the box; an outlined box
/// without a fill may also run as far as the circle round the box's longer side, as a ring
/// spreading from a wide row does.
#[derive(Clone, Copy, Debug)]
pub(super) struct Reach {
    pub(super) filled: Area,
    pub(super) outlined: Area,
}

impl Reach {
    pub(super) fn of(place: Area, unit: i32) -> Self {
        let [least, most] = MARGIN.map(|margin| (margin as i32).saturating_mul(unit.max(1)));
        let grown = |by_x: i32, by_y: i32| Area {
            x: place.x.saturating_sub(by_x),
            y: place.y.saturating_sub(by_y),
            width: place.width.saturating_add(by_x.saturating_mul(2)),
            height: place.height.saturating_add(by_y.saturating_mul(2)),
        };
        let long = place.width.max(place.height);
        let near = |side: i32| side.clamp(least, most);
        let round = |side: i32| {
            let square = long.saturating_sub(side) / 2;
            near(side).max(square.saturating_add(least))
        };
        Self {
            filled: grown(near(place.width), near(place.height)),
            outlined: grown(round(place.width), round(place.height)),
        }
    }
}

/// What one part of a recipe is drawn from. Anything it has none of leaves out what asks for it,
/// though validation has refused that already.
struct Stage<'a> {
    /// The box it decorates, as measured from its own corner.
    place: Area,
    corners: Corners,
    colours: &'a [Color],
    /// The surface's own colour for it: the event's, or a notification's accent.
    own: Color,
    card: Option<(&'a Card<'a>, Inks)>,
    progress: Option<f32>,
    duration_ms: f32,
    word: &'a str,
    seed: Option<u64>,
    caret: Option<(Area, f32)>,
    /// Whether nothing may be drawn on the card's words.
    keep_clear: bool,
}

/// Draws one moment of a reaction, `t` through a pulse of it, on a painter measuring from the box's
/// corner as all of these do. Answers with how many numbers and colours that took.
pub(super) fn reaction(
    painter: &mut impl Painter,
    recipe: &ReactionRecipe,
    reaction: &Reaction,
    shown: &Shown<'_>,
    t: f32,
) -> u32 {
    let pulse = reaction.duration_micros() / u64::from(reaction.pulses.max(1));
    let stage = Stage {
        place: Area {
            x: 0,
            y: 0,
            ..shown.area
        },
        corners: shown.corners,
        colours: &reaction.colours,
        own: shown.fallback,
        card: None,
        progress: Some(t),
        duration_ms: pulse as f32 / 1_000.0,
        word: shown.word,
        seed: Some(shown.seed),
        caret: None,
        keep_clear: false,
    };
    Run::new(painter, &stage).draw(&recipe.values, &recipe.steps)
}

fn stage<'a>(personality: &'a Personality, card: &'a Card<'a>, inks: Inks) -> Stage<'a> {
    Stage {
        place: Area {
            x: 0,
            y: 0,
            ..card.area
        },
        corners: card.corners,
        colours: &personality.colours,
        own: inks.accent,
        card: Some((card, inks)),
        progress: None,
        duration_ms: personality.duration_ms as f32,
        word: "",
        seed: None,
        caret: None,
        keep_clear: false,
    }
}

/// Draws what is part of the card, never on its words.
pub(super) fn inside(
    painter: &mut impl Painter,
    recipe: &PersonalityRecipe,
    personality: &Personality,
    card: &Card<'_>,
    inks: Inks,
) {
    let stage = Stage {
        keep_clear: true,
        ..stage(personality, card, inks)
    };
    Run::new(painter, &stage).draw(&recipe.values, &recipe.inside);
}

pub(super) fn under(
    painter: &mut impl Painter,
    recipe: &PersonalityRecipe,
    personality: &Personality,
    card: &Card<'_>,
    inks: Inks,
    t: f32,
    seed: u64,
) -> u32 {
    let stage = Stage {
        progress: Some(t),
        seed: Some(seed),
        ..stage(personality, card, inks)
    };
    Run::new(painter, &stage).draw(&recipe.values, &recipe.under)
}

/// Draws what plays over the card, the next word being uncovered at `caret`.
pub(super) fn over(
    painter: &mut impl Painter,
    recipe: &PersonalityRecipe,
    personality: &Personality,
    card: &Card<'_>,
    inks: Inks,
    t: f32,
    caret: Option<(Area, f32)>,
) -> u32 {
    let stage = Stage {
        progress: Some(t),
        caret,
        ..stage(personality, card, inks)
    };
    Run::new(painter, &stage).draw(&recipe.values, &recipe.over)
}

/// The share of a card's words uncovered `t` of the way.
pub(super) fn shown(reveal: &RecipeReveal, t: f32) -> f32 {
    let along = (t - reveal.from) / (reveal.to - reveal.from);
    if along.is_finite() {
        eased(reveal.ease, along.clamp(0.0, 1.0))
    } else {
        1.0
    }
}

struct Run<'a, P> {
    painter: &'a mut P,
    stage: &'a Stage<'a>,
    unit: i32,
    reach: Reach,
    /// The values named so far; one that came to no number has none.
    values: Vec<(&'a str, Option<f32>)>,
    /// Which repetition this is, and of how many.
    cell: Option<(u32, u32)>,
    evaluated: u32,
    calls: u32,
    layers: f32,
}

impl<'a, P: Painter> Run<'a, P> {
    fn new(painter: &'a mut P, stage: &'a Stage<'a>) -> Self {
        let unit = painter.unit();
        Self {
            painter,
            stage,
            unit,
            reach: Reach::of(stage.place, unit),
            values: Vec::new(),
            cell: None,
            evaluated: 0,
            calls: 0,
            layers: 0.0,
        }
    }

    fn draw(&mut self, values: &'a [RecipeValue], steps: &'a [RecipeStep]) -> u32 {
        if steps.is_empty() {
            return 0;
        }
        self.painter.part(Part::State);
        self.name(values);
        for step in steps {
            self.step(step);
        }
        self.evaluated
    }

    fn name(&mut self, values: &'a [RecipeValue]) {
        for value in values {
            let is = self.number(&value.is);
            self.values.push((&value.name, is));
        }
    }

    fn step(&mut self, step: &'a RecipeStep) {
        let Some(repeat) = &step.repeat else {
            self.once(step);
            return;
        };
        let count = self
            .number(repeat)
            .map_or(0, |count| (count.round().max(0.0) as u32).min(MAX_REPEAT));
        for index in 0..count {
            // A repetition costs something even where it draws nothing.
            if self.evaluate().is_none() {
                break;
            }
            self.cell = Some((index, count));
            self.once(step);
        }
        self.cell = None;
    }

    fn once(&mut self, step: &'a RecipeStep) {
        let outside = self.values.len();
        self.name(&step.values);
        if self.holds(&step.when) == Some(true) {
            for draw in &step.draw {
                // One thing that comes to nothing leaves the others standing.
                let _ = self.one(draw);
            }
        }
        self.values.truncate(outside);
    }

    fn one(&mut self, draw: &'a RecipeDraw) -> Option<()> {
        match draw {
            RecipeDraw::Fill { area, color } => {
                let area = self.area(area, self.reach.filled)?;
                let color = self.color(color)?;
                self.spend(1, area, self.reach.filled)?;
                self.painter.fill(area, color);
            }
            RecipeDraw::Box {
                area,
                corners,
                fill,
                edge,
                glow,
            } => {
                let reach = if fill.is_none() && edge.is_some() {
                    self.reach.outlined
                } else {
                    self.reach.filled
                };
                let area = self.area(area, reach)?;
                let corners = self.corners(corners)?;
                let fill = match fill {
                    Some(fill) => self.fill(fill)?,
                    None => Fill::Solid(Color::TRANSPARENT),
                };
                let edge = match edge {
                    Some(edge) => Some(Edge::new(
                        self.number(&edge.width)?.clamp(0.0, MAX_EDGE),
                        self.color(&edge.color)?,
                    )),
                    None => None,
                };
                let glow = match glow {
                    Some(glow) => Some(self.glow(glow)?),
                    None => None,
                };
                self.spend(2, area, reach)?;
                if let Some(glow) = &glow {
                    self.spend(2, lit(area, glow, self.unit), reach)?;
                }
                self.painter.shaped(&Shaped {
                    area,
                    corners,
                    fill,
                    edge,
                    glow,
                });
            }
            RecipeDraw::Glow {
                area,
                corners,
                glow,
            } => {
                let area = self.area(area, self.reach.filled)?;
                let corners = self.corners(corners)?;
                let glow = self.glow(glow)?;
                self.spend(4, lit(area, &glow, self.unit), self.reach.filled)?;
                self.painter.glow(area, corners, glow);
            }
            RecipeDraw::Line {
                from,
                to,
                width,
                color,
            } => {
                let [from, to] = [self.point(from)?, self.point(to)?];
                let width = self
                    .number(width)?
                    .clamp(0.0, MAX_LINE * self.unit.max(1) as f32);
                let color = self.color(color)?;
                self.spend(2, around(&[from, to], width)?, self.reach.filled)?;
                self.painter.stroke(from, to, width, color);
            }
            RecipeDraw::Polygon { points, color } => {
                let points = points
                    .iter()
                    .map(|point| self.point(point))
                    .collect::<Option<Vec<_>>>()?;
                let color = self.color(color)?;
                self.spend(8, around(&points, 0.0)?, self.reach.filled)?;
                self.painter.polygon(&points, color);
            }
            RecipeDraw::Word {
                area,
                size,
                line_height,
                color,
            } => {
                let area = self.area(area, self.reach.filled)?;
                let size = self.number(size)?.min(MAX_WORD);
                let line = self.number(line_height)?.round().clamp(0.0, 2.0 * MAX_WORD);
                let color = self.color(color)?;
                if self.stage.word.is_empty() || size <= 0.0 {
                    return None;
                }
                self.spend(8, area, self.reach.filled)?;
                self.painter.part(Part::Label);
                self.painter.text(
                    area,
                    &Text {
                        text: self.stage.word,
                        style: TextStyle::new(size, line as i32),
                        color,
                        align: Align::Center,
                        face: FaceRole::Heading,
                    },
                );
                self.painter.part(Part::State);
            }
        }
        Some(())
    }

    /// Pays for painting `area` with `calls`, unless the frame has spent all it may or words lie
    /// there that nothing may cover.
    fn spend(&mut self, calls: u32, area: Area, reach: Area) -> Option<()> {
        if let (true, Some((card, _))) = (self.stage.keep_clear, self.stage.card) {
            let words = |line: &super::Line| within(on_card(line.area, card), area).is_some();
            if card.lines.iter().any(words) {
                return None;
            }
        }
        let pixels = |area: Area| area.width.max(0) as f32 * area.height.max(0) as f32;
        let layers = self.layers + pixels(area) / pixels(reach).max(1.0);
        let calls = self.calls + calls;
        if calls > MAX_CALLS || layers > MAX_LAYERS {
            return None;
        }
        (self.calls, self.layers) = (calls, layers);
        Some(())
    }

    fn area(&mut self, area: &'a RecipeArea, reach: Area) -> Option<Area> {
        let left = self.place(&area.left)?;
        let top = self.place(&area.top)?;
        let width = self.place(&area.width)?;
        let height = self.place(&area.height)?;
        let inset = self.place(&area.inset)?.round() as i32;
        let mut placed = boxed(left, top, width, height);
        if inset != 0 {
            placed = placed.inset(inset);
        }
        if area.clip {
            placed = within(placed, self.stage.place)?;
        }
        if placed.x >= reach.x
            && placed.y >= reach.y
            && placed.right() <= reach.right()
            && placed.bottom() <= reach.bottom()
        {
            Some(placed)
        } else {
            within(placed, reach)
        }
    }

    fn place(&mut self, number: &'a RecipeExpr) -> Option<f32> {
        self.number(number)
            .filter(|number| number.abs() <= MAX_PLACE)
    }

    fn point(&mut self, [x, y]: &'a [RecipeExpr; 2]) -> Option<Point> {
        let (x, y) = (self.number(x)?, self.number(y)?);
        let reach = self.reach.filled;
        ((reach.x as f32..=reach.right() as f32).contains(&x)
            && (reach.y as f32..=reach.bottom() as f32).contains(&y))
        .then(|| Point::new(x, y))
    }

    fn corners(&mut self, corners: &'a RecipeCorners) -> Option<Corners> {
        let mut formed = |corner: &'a RecipeCorner, form: fn(f32) -> Corner| {
            let size = self.number(&corner.size)?.clamp(0.0, MAX_CORNER);
            Some(Corners::all(form(size)).only(corner.keep))
        };
        match corners {
            RecipeCorners::Square => Some(Corners::SQUARE),
            RecipeCorners::Own => Some(self.stage.corners),
            RecipeCorners::Round(corner) => formed(corner, Corner::Round),
            RecipeCorners::Cut(corner) => formed(corner, Corner::Cut),
            RecipeCorners::Scoop(corner) => formed(corner, Corner::Scoop),
        }
    }

    fn fill(&mut self, fill: &'a RecipeFill) -> Option<Fill> {
        let mut both =
            |[from, to]: &'a [RecipeColor; 2]| Some([self.color(from)?, self.color(to)?]);
        Some(match fill {
            RecipeFill::Solid(color) => Fill::Solid(self.color(color)?),
            RecipeFill::Linear { from, to, colors } => Fill::Linear {
                from: *from,
                to: *to,
                colors: both(colors)?,
            },
            RecipeFill::Radial {
                center,
                radius,
                colors,
            } => Fill::Radial {
                center: *center,
                radius: *radius,
                colors: both(colors)?,
            },
        })
    }

    fn glow(&mut self, glow: &'a RecipeGlow) -> Option<Glow> {
        let [x, y] = &glow.offset;
        let mut offset = |by| Some(self.number(by)?.clamp(-MAX_SPREAD, MAX_SPREAD));
        Some(Glow {
            offset: [offset(x)?, offset(y)?],
            blur: self.number(&glow.blur)?.clamp(0.0, MAX_BLUR),
            spread: self.number(&glow.spread)?.clamp(-MAX_SPREAD, MAX_SPREAD),
            color: self.color(&glow.color)?,
        })
    }

    /// Counts one number or colour, unless the frame has worked out all it may.
    fn evaluate(&mut self) -> Option<()> {
        if self.evaluated == MAX_EVALUATED {
            return None;
        }
        self.evaluated += 1;
        Some(())
    }

    fn color(&mut self, color: &'a RecipeColor) -> Option<Color> {
        self.evaluate()?;
        let colours = self.stage.colours;
        let main = super::colour(colours, 0, self.stage.own);
        Some(match color {
            RecipeColor::Main => main,
            RecipeColor::Event => self.stage.own,
            RecipeColor::Accent => self.stage.card?.1.accent,
            RecipeColor::Ink => self.stage.card?.1.ink,
            RecipeColor::Ground => self.stage.card?.0.ground,
            RecipeColor::Literal(color) => *color,
            RecipeColor::Colour { at, or } => {
                let at = self.number(at)?.round();
                match (colours.get(at as usize).filter(|_| at >= 0.0), or) {
                    (Some(color), _) => *color,
                    (None, Some(or)) => self.color(or)?,
                    (None, None) => main,
                }
            }
            RecipeColor::Fade(color, share) => faded(self.color(color)?, self.number(share)?),
            RecipeColor::Mix(from, to, share) => {
                mixed(self.color(from)?, self.color(to)?, self.number(share)?)
            }
            RecipeColor::Shade(color, toward) => {
                let color = self.color(color)?;
                let toward = self.number(toward)?;
                let end = if toward < 0.0 { 0 } else { u8::MAX };
                mixed(
                    color,
                    Color::rgba(end, end, end, color.alpha()),
                    toward.abs(),
                )
            }
            RecipeColor::Pick { of, by } => {
                let at = around_to(self.number(by)?, of.len())?;
                self.color(&of[at])?
            }
        })
    }

    /// Whether all of `conditions` hold; nothing where one compares a number that is none.
    fn holds(&mut self, conditions: &'a [RecipeCondition]) -> Option<bool> {
        for condition in conditions {
            let held = match condition {
                RecipeCondition::Less(left, right) => self.number(left)? < self.number(right)?,
                RecipeCondition::AtMost(left, right) => self.number(left)? <= self.number(right)?,
            };
            if !held {
                return Some(false);
            }
        }
        Some(true)
    }

    fn fold(&mut self, of: &'a [RecipeExpr], join: fn(f32, f32) -> f32) -> Option<f32> {
        let (first, rest) = of.split_first()?;
        let mut all = self.number(first)?;
        for number in rest {
            all = join(all, self.number(number)?);
        }
        Some(all)
    }

    fn number(&mut self, number: &'a RecipeExpr) -> Option<f32> {
        self.evaluate()?;
        match number {
            RecipeExpr::Number(number) => Some(*number),
            RecipeExpr::Op(op) => self.op(op),
        }
        .filter(|number| number.is_finite())
    }

    fn op(&mut self, op: &'a RecipeOp) -> Option<f32> {
        let place = self.stage.place;
        let caret = self.stage.caret;
        Some(match op {
            RecipeOp::Progress => self.stage.progress?,
            RecipeOp::Duration => self.stage.duration_ms,
            RecipeOp::Width => place.width as f32,
            RecipeOp::Height => place.height as f32,
            RecipeOp::Unit => self.unit as f32,
            RecipeOp::Pi => std::f32::consts::PI,
            RecipeOp::Colours => self.stage.colours.len() as f32,
            RecipeOp::Letters => self.stage.word.chars().count() as f32,
            RecipeOp::Index => self.cell?.0 as f32,
            RecipeOp::Count => self.cell?.1 as f32,
            RecipeOp::CaretLeft => caret.map(|(line, along)| line.x as f32 + along)?,
            RecipeOp::CaretTop => caret?.0.y as f32,
            RecipeOp::CaretHeight => caret?.0.height as f32,
            RecipeOp::Value(name) => {
                let value = match name.at() {
                    Some(at) => self.values.get(at),
                    None => self.values.iter().find(|(known, _)| name.is(known)),
                };
                value?.1?
            }
            RecipeOp::Scatter(of) => {
                let of = self.number(of)?.round().max(0.0) as u32;
                scatter(self.stage.seed?, of)
            }
            RecipeOp::Add(of) => self.fold(of, |all, one| all + one)?,
            RecipeOp::Sub(left, right) => self.number(left)? - self.number(right)?,
            RecipeOp::Mul(of) => self.fold(of, |all, one| all * one)?,
            RecipeOp::Div(left, right) => self.number(left)? / self.number(right)?,
            RecipeOp::Mod(left, right) => self.number(left)?.rem_euclid(self.number(right)?),
            RecipeOp::Min(of) => self.fold(of, f32::min)?,
            RecipeOp::Max(of) => self.fold(of, f32::max)?,
            RecipeOp::Floor(of) => self.number(of)?.floor(),
            RecipeOp::Ceil(of) => self.number(of)?.ceil(),
            RecipeOp::Round(of) => self.number(of)?.round(),
            RecipeOp::Abs(of) => self.number(of)?.abs(),
            RecipeOp::Sin(of) => self.number(of)?.sin(),
            RecipeOp::Cos(of) => self.number(of)?.cos(),
            RecipeOp::Phase { of, from, to, ease } => {
                let (of, from, to) = (self.number(of)?, self.number(from)?, self.number(to)?);
                let along = (of - from) / (to - from);
                if !along.is_finite() {
                    return None;
                }
                eased(*ease, along.clamp(0.0, 1.0))
            }
            RecipeOp::Envelope { of, rise, fall } => {
                envelope(self.number(of)?, self.number(rise)?, self.number(fall)?)
            }
            RecipeOp::Pick { of, by } => {
                let at = around_to(self.number(by)?, of.len())?;
                self.number(&of[at])?
            }
            RecipeOp::Choose { when, then, or } => {
                if self.holds(when)? {
                    self.number(then)?
                } else {
                    self.number(or)?
                }
            }
        })
    }
}

fn eased(ease: RecipeEase, along: f32) -> f32 {
    match ease {
        RecipeEase::Linear => along,
        RecipeEase::Smooth => ease_in_out(along),
        RecipeEase::EaseIn => along * along * along,
        RecipeEase::EaseOut => ease_out(along),
        RecipeEase::EaseOutBack => ease_back(along),
    }
}

/// The entry `by` names of `count`, starting over after the last.
fn around_to(by: f32, count: usize) -> Option<usize> {
    let count = i64::try_from(count).ok().filter(|count| *count > 0)?;
    usize::try_from((by.round() as i64).rem_euclid(count)).ok()
}

/// What a box lights with its glow, in the surface's units.
pub(super) fn lit(area: Area, glow: &Glow, unit: i32) -> Area {
    let out = (glow.spread + glow.blur).max(0.0);
    let unit = unit.max(1) as f32;
    let reach = |offset: f32| ((out + offset.abs()) * unit).ceil() as i32;
    let (x, y) = (reach(glow.offset[0]), reach(glow.offset[1]));
    Area::new(
        area.x.saturating_sub(x),
        area.y.saturating_sub(y),
        area.width.saturating_add(x.saturating_mul(2)),
        area.height.saturating_add(y.saturating_mul(2)),
    )
}

/// The box round `points`, `width` thick.
pub(super) fn around(points: &[Point], width: f32) -> Option<Area> {
    let first = points.first()?;
    let start = (first.x, first.y, first.x, first.y);
    let (left, top, right, bottom) = points.iter().fold(start, |all, point| {
        (
            all.0.min(point.x),
            all.1.min(point.y),
            all.2.max(point.x),
            all.3.max(point.y),
        )
    });
    let half = width / 2.0;
    Some(boxed(
        left - half,
        top - half,
        right - left + width,
        bottom - top + width,
    ))
}
