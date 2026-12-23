//! Pure, clockless renderer for `theme::reactions` via `Painter` (gated by `plays()`): each
//! reaction and notification personality is drawn by the theme's own [`recipe`].

pub(in crate::appearance) mod flashes;
mod recipe;
#[cfg(test)]
mod recipe_tests;

use super::super::theme::reactions::{Personality, Reaction};
use super::super::theme::Color;
use super::{Area, Corners, Glow, Icon, Image, Painter, Part, Point, Shaped, Text};

#[must_use]
pub fn plays() -> bool {
    !super::super::reduced_motion()
        && !super::super::high_contrast()
        && super::super::screen_effects()
}

#[must_use]
pub fn playing(reaction: &Reaction, elapsed_micros: u64) -> bool {
    elapsed_micros < reaction.duration_micros()
}

/// Whether `personality`, `elapsed_micros` after its card began to arrive
/// on an arrival `arrival_micros` long, is still playing: from the card's
/// arrival until it has played for its duration once the card stands.
#[must_use]
pub fn personality_playing(
    personality: &Personality,
    elapsed_micros: u64,
    arrival_micros: u64,
) -> bool {
    elapsed_micros < arrival_micros.saturating_add(personality.duration_micros())
}

/// Normalized [0, 1) post-landing progress from `elapsed_micros` since arrival start; returns
/// `None` while still arriving (broker moves the card as one picture that external decoration
/// cannot track) or once finished.
fn landed(personality: &Personality, card: &Card<'_>, elapsed_micros: u64) -> Option<f32> {
    let after = elapsed_micros.checked_sub(card.arrival_micros)?;
    let duration = personality.duration_micros().max(1);
    (after < duration).then(|| after as f32 / duration as f32)
}

/// Which pulse of `reaction` is playing `elapsed_micros` after it began,
/// and how far through it, from 0 to 1; nothing once it has played.
#[must_use]
pub fn pulse(reaction: &Reaction, elapsed_micros: u64) -> Option<(u32, f32)> {
    if !playing(reaction, elapsed_micros) {
        return None;
    }
    let pulses = reaction.pulses.max(1);
    let each = (reaction.duration_micros() / u64::from(pulses)).max(1);
    let index = u32::try_from(elapsed_micros / each)
        .unwrap_or(u32::MAX)
        .min(pulses - 1);
    let into = elapsed_micros.saturating_sub(u64::from(index) * each);
    Some((index, (into as f32 / each as f32).clamp(0.0, 1.0)))
}

/// A painter drawing where a box stands what is measured from the box's own corner, so that what is
/// drawn is the same wherever that is.
struct Placed<'a, P> {
    painter: &'a mut P,
    x: i32,
    y: i32,
}

impl<'a, P: Painter> Placed<'a, P> {
    /// Answers with the box itself as well, as it measures from its corner.
    fn at(painter: &'a mut P, area: Area) -> (Self, Area) {
        let (x, y) = (area.x, area.y);
        let own = Area { x: 0, y: 0, ..area };
        (Self { painter, x, y }, own)
    }

    fn moved(&self, area: Area) -> Area {
        moved(area, self.x, self.y)
    }

    fn point(&self, point: Point) -> Point {
        Point::new(point.x + self.x as f32, point.y + self.y as f32)
    }
}

fn moved(area: Area, x: i32, y: i32) -> Area {
    Area {
        x: area.x.saturating_add(x),
        y: area.y.saturating_add(y),
        ..area
    }
}

impl<P: Painter> Painter for Placed<'_, P> {
    fn part(&mut self, part: Part) {
        self.painter.part(part);
    }
    fn unit(&self) -> i32 {
        self.painter.unit()
    }
    fn density(&self) -> f32 {
        self.painter.density()
    }
    fn fill(&mut self, area: Area, color: Color) {
        self.painter.fill(self.moved(area), color);
    }
    fn shaped(&mut self, shaped: &Shaped) {
        self.painter.shaped(&Shaped {
            area: self.moved(shaped.area),
            ..*shaped
        });
    }
    fn glow(&mut self, area: Area, corners: Corners, glow: Glow) {
        self.painter.glow(self.moved(area), corners, glow);
    }
    fn stroke(&mut self, from: Point, to: Point, width: f32, color: Color) {
        self.painter
            .stroke(self.point(from), self.point(to), width, color);
    }
    fn polygon(&mut self, points: &[Point], color: Color) {
        let points: Vec<Point> = points.iter().map(|point| self.point(*point)).collect();
        self.painter.polygon(&points, color);
    }
    fn text(&mut self, area: Area, text: &Text<'_>) {
        self.painter.text(self.moved(area), text);
    }
    fn image(&mut self, area: Area, image: &Image<'_>) {
        self.painter.image(self.moved(area), image);
    }
    fn icon(&mut self, area: Area, icon: Icon, color: Color) {
        self.painter.icon(self.moved(area), icon, color);
    }
}

#[must_use]
pub fn colour(colours: &[Color], index: usize, fallback: Color) -> Color {
    colours.get(index).copied().unwrap_or(fallback)
}

/// Draws `reaction` over `area`, `elapsed_micros` after it began, in its
/// colours or `fallback`; `corners` are the corners of what it decorates,
/// `word` what it may say and `seed` what it scatters by. Nothing is
/// drawn once it has played.
#[allow(clippy::too_many_arguments)] // One reaction, the box it decorates and how it is said.
pub fn draw(
    painter: &mut impl Painter,
    reaction: &Reaction,
    area: Area,
    corners: Corners,
    elapsed_micros: u64,
    fallback: Color,
    word: &str,
    seed: u64,
) {
    let Some((_, t)) = pulse(reaction, elapsed_micros) else {
        return;
    };
    if area.is_empty() {
        return;
    }
    let (painter, area) = &mut Placed::at(painter, area);
    let area = *area;
    let shown = Shown {
        area,
        corners,
        fallback,
        word,
        seed,
    };
    if plays() && flashes::calm(&reaction.recipe, reaction, &shown, painter.unit()) {
        recipe::reaction(painter, &reaction.recipe, reaction, &shown, t);
    }
}

/// What a reaction is drawn over and said with, whichever moment of it.
#[derive(Clone, Copy, Debug)]
struct Shown<'a> {
    area: Area,
    corners: Corners,
    fallback: Color,
    word: &'a str,
    seed: u64,
}

#[must_use]
pub fn faded(colour: Color, share: f32) -> Color {
    let share = if share.is_finite() {
        share.clamp(0.0, 1.0)
    } else {
        0.0
    };
    colour.with_alpha((f32::from(colour.alpha()) * share).round() as u8)
}

#[must_use]
pub fn mixed(from: Color, to: Color, toward: f32) -> Color {
    let toward = toward.clamp(0.0, 1.0);
    let [a, b] = [from.to_rgba(), to.to_rgba()];
    let channel = |index: usize| {
        (f32::from(a[index]) + (f32::from(b[index]) - f32::from(a[index])) * toward).round() as u8
    };
    Color::rgba(channel(0), channel(1), channel(2), channel(3))
}

fn envelope(t: f32, rise: f32, fall: f32) -> f32 {
    let up = if rise > 0.0 { t / rise } else { 1.0 };
    let down = if fall > 0.0 { (1.0 - t) / fall } else { 1.0 };
    up.min(down).clamp(0.0, 1.0)
}

fn ease_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

fn ease_in_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Overshooting a little and settling: a bounce onto its place.
fn ease_back(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0) - 1.0;
    let overshoot = 1.70158;
    1.0 + t * t * ((overshoot + 1.0) * t + overshoot)
}

/// To the nearest whole unit, a half always the same way, so that a box is as large on one side of
/// its place as on the other.
fn whole(number: f32) -> i32 {
    let near = number.round();
    (if number - near == 0.5 {
        near + 1.0
    } else {
        near
    }) as i32
}

fn boxed(left: f32, top: f32, width: f32, height: f32) -> Area {
    let (x, y) = (whole(left), whole(top));
    Area::new(
        x,
        y,
        whole(left + width).saturating_sub(x).max(1),
        whole(top + height).saturating_sub(y).max(1),
    )
}

fn within(inner: Area, outer: Area) -> Option<Area> {
    let left = inner.x.max(outer.x);
    let top = inner.y.max(outer.y);
    let right = inner.right().min(outer.right());
    let bottom = inner.bottom().min(outer.bottom());
    (right > left && bottom > top).then(|| Area::new(left, top, right - left, bottom - top))
}

fn scatter(seed: u64, index: u32) -> f32 {
    let mut value = seed ^ (u64::from(index).wrapping_mul(0x9e37_79b9_7f4a_7c15));
    value ^= value >> 33;
    value = value.wrapping_mul(0xff51_afd7_ed55_8ccd);
    value ^= value >> 33;
    (value % 10_000) as f32 / 10_000.0
}

/// One line of words on a notification card: the box it is set in and how
/// wide its words actually are, both in the painter's units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Line {
    pub area: Area,
    pub width: i32,
}

/// The card a personality decorates: its box and corners, the colour its
/// ground is, its lines of words in reading order, and how long its
/// arrival transition takes.
#[derive(Clone, Debug, PartialEq)]
pub struct Card<'a> {
    pub area: Area,
    pub corners: Corners,
    pub ground: Color,
    pub lines: &'a [Line],
    pub arrival_micros: u64,
}

/// The colours a personality is drawn in when the theme names none: the
/// surface's accent and the ink its words are set in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Inks {
    pub accent: Color,
    pub ink: Color,
}

/// Hides the words of `card` past the first `shown` of them, as wide as they are together. Answers
/// with the line the next word stands on, measured from the card's corner, and how far along it, or
/// the end of the last line once all of them show.
fn uncovered(painter: &mut impl Painter, card: &Card<'_>, shown: f32) -> Option<(Area, f32)> {
    painter.part(Part::Ground);
    let total = card
        .lines
        .iter()
        .fold(0_i32, |all, line| all.saturating_add(line.width.max(0)));
    let mut left = shown * total as f32;
    let mut caret = None;
    for line in card.lines {
        let width = line.width.max(0) as f32;
        let here = left.clamp(0.0, width);
        left -= width;
        if here >= width {
            continue;
        }
        caret = caret.or(Some((line.area, here)));
        // Only the words still to come are hidden, not the room after them.
        let rest = boxed(
            line.area.x as f32 + here,
            line.area.y as f32,
            width - here,
            line.area.height as f32,
        );
        if let Some(hidden) = within(rest, line.area) {
            painter.fill(hidden, card.ground);
        }
    }
    caret
        .or_else(|| {
            card.lines
                .last()
                .map(|line| (line.area, line.width.max(0) as f32))
        })
        .map(|(line, along)| (on_card(line, card), along))
}

/// `area` as measured from the corner of `card`.
fn on_card(area: Area, card: &Card<'_>) -> Area {
    moved(
        area,
        card.area.x.saturating_neg(),
        card.area.y.saturating_neg(),
    )
}

/// Hides every word of `card` while it is on its way, for what uncovers them once it has landed.
fn held_back(painter: &mut impl Painter, card: &Card<'_>) {
    painter.part(Part::Ground);
    for line in card.lines {
        painter.fill(line.area, card.ground);
    }
}

/// Draws decorations baked into the card itself so they move with the broker's arrival transition,
/// holding back the card's words while `arriving` where the recipe reveals them.
///
/// They stand still, so they stay under reduced motion and with screen effects off; words are only
/// ever held back while reactions play, and high contrast keeps a theme's recipe off the card.
pub fn personality_inside(
    painter: &mut impl Painter,
    personality: &Personality,
    card: &Card<'_>,
    inks: Inks,
    arriving: bool,
) {
    if card.area.is_empty() || super::super::high_contrast() {
        return;
    }
    let recipe = &personality.recipe;
    if arriving && recipe.reveal.is_some() && plays() {
        held_back(painter, card);
    }
    let (mut painter, _) = Placed::at(painter, card.area);
    recipe::inside(&mut painter, recipe, personality, card, inks);
}

/// Draws what plays under a card of `personality` once it has landed,
/// `elapsed_micros` after it began to arrive.
pub fn personality_under(
    painter: &mut impl Painter,
    personality: &Personality,
    card: &Card<'_>,
    inks: Inks,
    elapsed_micros: u64,
    seed: u64,
) {
    let Some(t) = landed(personality, card, elapsed_micros).filter(|_| !card.area.is_empty())
    else {
        return;
    };
    let (painter, _) = &mut Placed::at(painter, card.area);
    let recipe = &personality.recipe;
    if plays() && flashes::calm_under(recipe, personality, card, inks, seed, painter.unit()) {
        recipe::under(painter, recipe, personality, card, inks, t, seed);
    }
}

/// Draws post-landing decorations over the card (`elapsed_micros` since arrival start), revealing
/// its words as the recipe says.
pub fn personality_over(
    painter: &mut impl Painter,
    personality: &Personality,
    card: &Card<'_>,
    inks: Inks,
    elapsed_micros: u64,
) {
    let Some(t) = landed(personality, card, elapsed_micros).filter(|_| !card.area.is_empty())
    else {
        return;
    };
    let recipe = &personality.recipe;
    if plays() && flashes::calm_over(recipe, personality, card, inks, painter.unit()) {
        let caret = recipe
            .reveal
            .as_ref()
            .and_then(|reveal| uncovered(painter, card, recipe::shown(reveal, t)));
        let (mut painter, _) = Placed::at(painter, card.area);
        recipe::over(&mut painter, recipe, personality, card, inks, t, caret);
    }
}
