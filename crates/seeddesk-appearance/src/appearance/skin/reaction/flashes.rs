//! Refuses a recipe that flashes faster than WCAG 2.3.1 lets anything flash.
//!
//! Arithmetic over progress can strobe within a single pulse, where no limit on pulses sees it. So
//! a recipe is played through beforehand onto points strewn over all it can reach, before a dark
//! and a light ground, and every point's changes are counted. That happens twice: as the theme is
//! read, on two boxes unlike each other, so that its author is told; and before a play begins, on
//! the very box, word and lot it is drawn with, so that nothing written to behave while it is
//! looked at flashes anywhere else.

use super::super::super::icon_set::ink::polygon_covers;
use super::super::super::luminance;
use super::super::super::theme::reactions::{
    Personality, PersonalityRecipe, Reaction, ReactionRecipe,
};
use super::super::super::theme::Color;
use super::super::geometry::{distance, Bounds};
use super::super::{Area, Corners, Fill, Glow, Icon, Image, Painter, Point, Shaped, Text};
use super::recipe::{self, Reach, MAX_BLUR, MAX_SPREAD};
use super::{on_card, pulse, uncovered, Card, Inks, Line, Shown};
use std::any::Any;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

/// A flash is a change by a tenth of the greatest relative luminance and back, the darker of the
/// two being below [`DARKER_BELOW`] ...
const CHANGE: f32 = 0.1;
const DARKER_BELOW: f32 = 0.8;
/// ... or one to or from a saturated red: this share of the light, changing this much redder.
const SATURATED: f32 = 0.8;
const REDDER: f32 = 20.0 / 320.0;
/// Three flashes in a second, each there and back.
const MOST_CHANGES: usize = 6;
const WINDOW_MS: f32 = 1_000.0;
/// Logical pixels that may flash faster: a quarter of the 21,824 WCAG lets, as a display may stand
/// close and more than one thing play on it.
const MOST_PIXELS: f32 = 341.0 * 256.0 / 16.0;

/// Points across and down the box itself, what may be filled round it, and what outlines reach.
const POINTS: [[usize; 2]; 3] = [[10, 6], [14, 8], [8, 6]];
/// The moments looked at: never as far apart as the frames of a 60 Hz display, though unevenly by
/// this share, and so many of even the shortest reaction.
const STEP_MS: f32 = 10.0;
const UNEVEN: f32 = 0.6;
const LEAST_MOMENTS: f32 = 24.0;
/// What playing a recipe through may cost, in roughly the time one number takes to work out.
const MAX_WORK: usize = 640_000;

/// What of a play is judged by itself. A card may hide all that lies under it, or be seen through,
/// so neither what plays under it nor what plays over it may flash even where the other would make
/// up for it, nor the two together, as they are seen beside the card.
const UNDER: usize = 0;
const OVER: usize = 1;
const TOGETHER: usize = 2;
type Views = [bool; 3];

const WHITE: Color = Color::rgb(255, 255, 255);

/// All that looking at a theme's recipe as it is read depends on, whichever theme wrote it: the
/// boxes, words, lots and inks it is looked at with are always the same.
///
/// Two are equal only where everything written in them is, and a number that is none equals
/// nothing. No hash stands in for any of it, so what flashes cannot pass for what does not.
#[derive(Clone, Debug, PartialEq)]
struct Written {
    duration_ms: u32,
    /// One for a personality, which has no pulses.
    pulses: u32,
    colours: Vec<Color>,
    recipe: Recipe,
}

/// Shared with the theme that wrote it, which nobody can change while it is held here.
#[derive(Clone, Debug, PartialEq)]
enum Recipe {
    Reaction(Arc<ReactionRecipe>),
    Personality(Arc<PersonalityRecipe>),
}

impl Written {
    // Both name every field, so that a new one is decided on here.
    fn reaction(written: &Reaction) -> Self {
        let Reaction {
            duration_ms,
            pulses,
            colours,
            recipe,
        } = written;
        Self {
            duration_ms: *duration_ms,
            pulses: *pulses,
            colours: colours.clone(),
            recipe: Recipe::Reaction(recipe.clone()),
        }
    }

    fn personality(written: &Personality) -> Self {
        let Personality {
            // Heard rather than seen.
            sound: _,
            duration_ms,
            colours,
            recipe,
        } = written;
        Self {
            duration_ms: *duration_ms,
            pulses: 1,
            colours: colours.clone(),
            recipe: Recipe::Personality(recipe.clone()),
        }
    }
}

/// Room for every recipe of about ten themes.
const MOST_CALM: usize = 128;

/// What was looked at and does not flash, the longest known first. A theme is read several times
/// over, by itself, as published and as the desktop reloads. A refusal is not kept: whatever is
/// not known here is looked at in full.
struct Calm(Mutex<VecDeque<Written>>);

static CALM: Calm = Calm::new();

impl Calm {
    const fn new() -> Self {
        Self(Mutex::new(VecDeque::new()))
    }

    /// Only whole entries are ever added or taken away, so one who panicked left nothing half done.
    fn known(&self) -> MutexGuard<'_, VecDeque<Written>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn or_look(
        &self,
        written: Written,
        look: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        if self.known().contains(&written) {
            return Ok(());
        }
        look()?;
        let mut known = self.known();
        // Another thread may have looked at the same meanwhile.
        if !known.contains(&written) {
            if known.len() >= MOST_CALM {
                known.pop_front();
            }
            known.push_back(written);
        }
        Ok(())
    }
}

/// Looks at a reaction as its theme is read, unless the very same was found calm before.
pub(in crate::appearance) fn reaction(written: &Reaction) -> Result<(), String> {
    CALM.or_look(Written::reaction(written), || look_at_reaction(written))
}

/// The same for a personality.
pub(in crate::appearance) fn personality(written: &Personality) -> Result<(), String> {
    CALM.or_look(Written::personality(written), || {
        look_at_personality(written)
    })
}

/// On a row of a list, and on a region of a display finer than its logical pixels where nothing is
/// said.
fn look_at_reaction(written: &Reaction) -> Result<(), String> {
    let recipe = &written.recipe;
    for (area, unit, word) in [
        (Area::new(0, 0, 240, 60), 1, "REACTION"),
        (Area::new(0, 0, 1600, 900), 2, ""),
    ] {
        let shown = Shown {
            area,
            corners: Corners::SQUARE,
            fallback: WHITE,
            word,
            seed: unit as u64,
        };
        play(recipe, written, &shown, unit)?;
    }
    Ok(())
}

/// On a card with two lines of words and on one with none.
fn look_at_personality(written: &Personality) -> Result<(), String> {
    let recipe = &written.recipe;
    let line = |y: i32, width: i32| Line {
        area: Area::new(16, y, 320, 18),
        width,
    };
    let words = [line(16, 180), line(40, 300)];
    for (area, unit, lines) in [
        (Area::new(0, 0, 360, 96), 1, &words[..]),
        (Area::new(0, 0, 688, 240), 2, &[]),
    ] {
        let card = Card {
            area,
            corners: Corners::SQUARE,
            ground: Color::BLACK,
            lines,
            arrival_micros: 0,
        };
        let inks = Inks {
            accent: WHITE,
            ink: WHITE,
        };
        let both = [has_under(recipe), has_over(recipe)];
        let views = [both[0], both[1], both[0] && both[1]];
        play_card(recipe, written, &card, inks, (unit as u64, 0), unit, views)?;
    }
    Ok(())
}

/// Whether `recipe` may be drawn on just this box. Worked out once for a play of it.
pub(super) fn calm(
    recipe: &Arc<ReactionRecipe>,
    written: &Reaction,
    shown: &Shown<'_>,
    unit: i32,
) -> bool {
    let mut play_of = Play::of(written.duration_ms, &written.colours, unit);
    play_of.card(shown.area, &shown.corners, &[shown.fallback]);
    (written.pulses, shown.word, shown.seed).hash(&mut play_of.0);
    judged(recipe.clone(), play_of, || {
        play(recipe, written, shown, unit).is_ok()
    })
}

fn has_under(recipe: &PersonalityRecipe) -> bool {
    !recipe.under.is_empty()
}

fn has_over(recipe: &PersonalityRecipe) -> bool {
    !recipe.over.is_empty() || recipe.reveal.is_some()
}

/// Whether what `recipe` plays under just this card may be drawn, by itself and with what it plays
/// over it.
pub(super) fn calm_under(
    recipe: &Arc<PersonalityRecipe>,
    written: &Personality,
    card: &Card<'_>,
    inks: Inks,
    seed: u64,
    unit: i32,
) -> bool {
    let views = [true, false, has_over(recipe)];
    has_under(recipe) && calm_card(recipe, written, card, inks, seed, unit, views)
}

/// Whether what `recipe` plays over just this card may be drawn. Nothing over a card is drawn by
/// lot, and whatever plays under it answers for the two together.
pub(super) fn calm_over(
    recipe: &Arc<PersonalityRecipe>,
    written: &Personality,
    card: &Card<'_>,
    inks: Inks,
    unit: i32,
) -> bool {
    let views = [false, true, false];
    has_over(recipe) && calm_card(recipe, written, card, inks, 0, unit, views)
}

fn calm_card(
    recipe: &Arc<PersonalityRecipe>,
    written: &Personality,
    card: &Card<'_>,
    inks: Inks,
    seed: u64,
    unit: i32,
    views: Views,
) -> bool {
    let mut play_of = Play::of(written.duration_ms, &written.colours, unit);
    play_of.card(
        card.area,
        &card.corners,
        &[inks.accent, inks.ink, card.ground],
    );
    (seed, views).hash(&mut play_of.0);
    for line in card.lines {
        (on_card(line.area, card), line.width).hash(&mut play_of.0);
    }
    let strewn = play_of.0.finish();
    judged(recipe.clone(), play_of, || {
        play_card(recipe, written, card, inks, (seed, strewn), unit, views).is_ok()
    })
}

/// All a play of a recipe is drawn from but the moment.
struct Play(DefaultHasher);

impl Play {
    fn of(duration_ms: u32, colours: &[Color], unit: i32) -> Self {
        let mut hasher = DefaultHasher::new();
        (duration_ms, unit, colours.len()).hash(&mut hasher);
        let mut play = Self(hasher);
        play.colours(colours);
        play
    }

    fn colours(&mut self, colours: &[Color]) {
        for color in colours {
            color.to_rgba().hash(&mut self.0);
        }
    }

    fn card(&mut self, area: Area, corners: &Corners, colours: &[Color]) {
        (area.width, area.height).hash(&mut self.0);
        for corner in corners.0 {
            std::mem::discriminant(&corner).hash(&mut self.0);
            corner.size().to_bits().hash(&mut self.0);
        }
        self.colours(colours);
    }
}

/// More plays than any surface has going at once.
const MOST_JUDGED: usize = 32;

struct Judged {
    /// Held so that no other recipe takes its place in memory.
    recipe: Arc<dyn Any>,
    play: u64,
    calm: bool,
}

thread_local! {
    static JUDGED: RefCell<Vec<Judged>> = const { RefCell::new(Vec::new()) };
}

fn judged(recipe: Arc<dyn Any>, play: Play, judge: impl FnOnce() -> bool) -> bool {
    let play = play.0.finish();
    JUDGED.with(|all| {
        let known = all.borrow().iter().find_map(|one| {
            (one.play == play && Arc::ptr_eq(&one.recipe, &recipe)).then_some(one.calm)
        });
        known.unwrap_or_else(|| {
            let calm = judge();
            let mut all = all.borrow_mut();
            if all.len() == MOST_JUDGED {
                all.remove(0);
            }
            all.push(Judged { recipe, play, calm });
            calm
        })
    })
}

fn play(
    recipe: &ReactionRecipe,
    written: &Reaction,
    shown: &Shown<'_>,
    unit: i32,
) -> Result<(), String> {
    let mut meter = Meter::over(shown.area, unit, shown.seed, [false, true, false]);
    for at in moments(written.duration_ms, shown.seed) {
        meter.begin();
        if let Some((_, t)) = pulse(written, (at * 1_000.0) as u64) {
            let evaluated = recipe::reaction(&mut meter, recipe, written, shown, t);
            meter.work += evaluated as usize;
        }
        meter.look(at)?;
    }
    meter.end(written.duration_ms)
}

fn play_card(
    recipe: &PersonalityRecipe,
    written: &Personality,
    card: &Card<'_>,
    inks: Inks,
    // What the recipe scatters by, and what the points and moments looked at are strewn by.
    (seed, strewn): (u64, u64),
    unit: i32,
    views: Views,
) -> Result<(), String> {
    let lines: Vec<Line> = card
        .lines
        .iter()
        .map(|line| Line {
            area: on_card(line.area, card),
            ..*line
        })
        .collect();
    let card = Card {
        area: Area {
            x: 0,
            y: 0,
            ..card.area
        },
        lines: &lines,
        ..*card
    };
    let mut meter = Meter::over(card.area, unit, strewn, views);
    for at in moments(written.duration_ms, strewn) {
        let t = at / written.duration_ms as f32;
        meter.begin();
        if views[UNDER] || views[TOGETHER] {
            meter.laying = UNDER;
            let evaluated = recipe::under(&mut meter, recipe, written, &card, inks, t, seed);
            meter.work += evaluated as usize;
        }
        if views[OVER] || views[TOGETHER] {
            meter.laying = OVER;
            let caret = recipe
                .reveal
                .as_ref()
                .and_then(|reveal| uncovered(&mut meter, &card, recipe::shown(reveal, t)));
            let evaluated = recipe::over(&mut meter, recipe, written, &card, inks, t, caret);
            meter.work += evaluated as usize;
        }
        meter.look(at)?;
    }
    meter.end(written.duration_ms)
}

/// Moments of something `duration_ms` long, in order but unevenly apart, so that nothing keeping
/// time with them goes unseen.
fn moments(duration_ms: u32, seed: u64) -> impl Iterator<Item = f32> {
    let duration = duration_ms as f32;
    let count = (duration / STEP_MS).ceil().max(LEAST_MOMENTS);
    (0..count as u32).map(move |index| {
        let uneven = UNEVEN * strewn(!seed, index);
        (index as f32 + uneven) / count * duration
    })
}

/// A share from 0 to 1 unlike any a recipe scatters by, so that none can step aside of it.
fn strewn(seed: u64, index: u32) -> f32 {
    let mut value = seed
        .wrapping_add(u64::from(index) + 1)
        .wrapping_mul(0x9e37_79b9_7f4a_7c15);
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    ((value ^ (value >> 31)) >> 40) as f32 / (1 << 24) as f32
}

/// How much light each of a channel's 256 steps gives off.
fn linear(channel: f32) -> f32 {
    static LIGHT: OnceLock<[f32; 256]> = OnceLock::new();
    let light = LIGHT.get_or_init(|| std::array::from_fn(|step| luminance([step as u8; 3]) as f32));
    light[usize::from((channel * 255.0).round() as u8)]
}

/// How one measure of light has turned about.
#[derive(Clone, Copy)]
struct Turning {
    /// The furthest it has gone since it last turned, and whether that was upward.
    furthest: f32,
    upward: bool,
    turns: [f32; MOST_CHANGES],
    turned: usize,
}

impl Turning {
    fn resting(level: f32, upward: bool) -> Self {
        Self {
            furthest: level,
            upward,
            turns: [f32::NEG_INFINITY; MOST_CHANGES],
            turned: 0,
        }
    }

    /// Whether it has by now turned more often within a second than it may, `counts` saying whether
    /// the way it has come back by now makes a turn.
    fn look(&mut self, now: f32, counts: bool, at: f32) -> bool {
        if (now > self.furthest) == self.upward {
            self.furthest = now;
            return false;
        }
        if !counts {
            return false;
        }
        self.upward = !self.upward;
        self.furthest = now;
        let oldest = std::mem::replace(&mut self.turns[self.turned % MOST_CHANGES], at);
        self.turned += 1;
        at - oldest < WINDOW_MS
    }
}

/// One ground as a point shows it.
#[derive(Clone, Copy)]
struct Shade {
    resting: f32,
    rgb: [f32; 3],
    /// As it was when last looked at.
    seen: [f32; 3],
    light: Turning,
    red: Turning,
    /// Whether the reddest or least red it has been since it last turned was saturated.
    saturated: bool,
}

impl Shade {
    fn resting(level: f32) -> Self {
        Self {
            resting: level,
            rgb: [level; 3],
            seen: [level; 3],
            // The first change is away from the ground, whichever it is.
            light: Turning::resting(level, level > 0.0),
            red: Turning::resting(0.0, false),
            saturated: false,
        }
    }

    fn lay(&mut self, rgb: [f32; 3], share: f32) {
        for (under, over) in self.rgb.iter_mut().zip(rgb) {
            *under += (over - *under) * share;
        }
    }

    fn look(&mut self, at: f32) -> bool {
        let [red, green, blue] = self.rgb.map(linear);
        let light = 0.2126 * red + 0.7152 * green + 0.0722 * blue;
        let (change, darker) = (
            (light - self.light.furthest).abs(),
            light.min(self.light.furthest),
        );
        let lighter = self
            .light
            .look(light, change >= CHANGE && darker < DARKER_BELOW, at);
        let redness = (red - green - blue).max(0.0);
        let saturated = red > 0.0 && red >= SATURATED * (red + green + blue);
        let counts = (redness - self.red.furthest).abs() > REDDER && (saturated || self.saturated);
        let before = self.red.furthest;
        let redder = self.red.look(redness, counts, at);
        if self.red.furthest != before {
            self.saturated = saturated;
        }
        lighter || redder
    }
}

/// Before a dark and a light ground.
type Shades = [Shade; 2];

fn resting() -> Shades {
    [Shade::resting(0.0), Shade::resting(1.0)]
}

struct Spot {
    at: Point,
    /// How many logical pixels it stands for.
    pixels: f32,
    /// All that was ever laid on it.
    shades: Shades,
    /// The one side of the card it was all laid on, while there is but one ...
    side: Option<usize>,
    /// ... and then what each side laid on it by itself.
    apart: Option<Box<[Shades; 2]>>,
    /// Whether anything lies on it in this moment, and whether it did in the last.
    covered: bool,
    uncovering: bool,
    flashes: Views,
}

impl Spot {
    fn new(at: Point) -> Self {
        Self {
            at,
            pixels: 0.0,
            shades: resting(),
            side: None,
            apart: None,
            covered: false,
            uncovering: false,
            flashes: [false; 3],
        }
    }

    fn lay(&mut self, side: usize, color: [f32; 4], share: f32) {
        let [red, green, blue, alpha] = color;
        let (rgb, share) = ([red, green, blue], alpha * share);
        if share <= 0.0 {
            return;
        }
        self.covered = true;
        let first = *self.side.get_or_insert(side);
        if first != side && self.apart.is_none() {
            // Until now the two together were the first alone, and the other was nothing.
            let mut apart = Box::new([resting(); 2]);
            apart[first] = self.shades;
            self.apart = Some(apart);
        }
        let alone = self.apart.as_mut().map(|apart| &mut apart[side]);
        for shade in self.shades.iter_mut().chain(alone.into_iter().flatten()) {
            shade.lay(rgb, share);
        }
    }

    fn uncover(&mut self) {
        self.uncovering = std::mem::replace(&mut self.covered, false);
        if self.uncovering {
            let apart = self
                .apart
                .iter_mut()
                .flat_map(|apart| apart.as_flattened_mut());
            for shade in self.shades.iter_mut().chain(apart) {
                shade.rgb = [shade.resting; 3];
            }
        }
    }

    /// Marks the `views` it flashes in by now, and answers with how many shades it looked at.
    fn look(&mut self, at: f32, views: Views) -> usize {
        let mut looked = 0;
        let mut flash = |shades: &mut Shades| {
            let mut flashes = false;
            for shade in shades {
                if shade.rgb != shade.seen {
                    shade.seen = shade.rgb;
                    looked += 1;
                    flashes |= shade.look(at);
                }
            }
            flashes
        };
        let together = flash(&mut self.shades);
        self.flashes[TOGETHER] |= together;
        match &mut self.apart {
            Some(apart) => {
                for side in [UNDER, OVER] {
                    self.flashes[side] |= views[side] && flash(&mut apart[side]);
                }
            }
            None => {
                if let Some(side) = self.side {
                    self.flashes[side] |= together;
                }
            }
        }
        looked
    }
}

/// A painter that only weighs how bright it would leave what it draws on, in logical pixels from
/// the corner of a box.
struct Meter {
    spots: Vec<Spot>,
    unit: f32,
    views: Views,
    /// The side of the card what is drawn now lies on.
    laying: usize,
    work: usize,
}

impl Meter {
    fn over(place: Area, unit: i32, seed: u64, views: Views) -> Self {
        let scale = unit.max(1) as f32;
        let logical = |area: Area| {
            let bounds = Bounds::of(area);
            Bounds {
                left: bounds.left / scale,
                top: bounds.top / scale,
                right: bounds.right / scale,
                bottom: bounds.bottom / scale,
            }
        };
        let reach = Reach::of(place, unit);
        // As far as a glow moves, grows and fades past what casts it.
        let glowing = MAX_BLUR + 2.0 * MAX_SPREAD;
        let regions = [
            logical(place),
            logical(reach.filled).grown(glowing),
            logical(reach.outlined).grown(glowing),
        ];
        let mut spots: Vec<Spot> =
            Vec::with_capacity(POINTS.iter().map(|[across, down]| across * down).sum());
        for (tier, ([across, down], region)) in POINTS.into_iter().zip(regions).enumerate() {
            let within = tier.checked_sub(1).map(|tier| regions[tier]);
            let first = spots.len();
            for index in 0..across * down {
                let lot = |axis: usize| strewn(seed, (index * 2 + axis + (tier << 16)) as u32);
                let at = Point::new(
                    region.left
                        + region.width() * ((index % across) as f32 + lot(0)) / across as f32,
                    region.top + region.height() * ((index / across) as f32 + lot(1)) / down as f32,
                );
                if !within.is_some_and(|within| holds(within, at)) {
                    spots.push(Spot::new(at));
                }
            }
            let pixels = |region: Bounds| region.width() * region.height();
            let each = (pixels(region) - within.map_or(0.0, pixels)).max(0.0)
                / (spots.len() - first).max(1) as f32;
            for spot in &mut spots[first..] {
                spot.pixels = each;
            }
        }
        Self {
            spots,
            unit: scale,
            views,
            laying: OVER,
            work: 0,
        }
    }

    fn begin(&mut self) {
        for spot in &mut self.spots {
            spot.uncover();
        }
    }

    fn look(&mut self, at: f32) -> Result<(), String> {
        let mut looked = 0;
        let mut flashing = [0.0; 3];
        for spot in &mut self.spots {
            // Where nothing lay and nothing lies, nothing has changed.
            if spot.covered || spot.uncovering {
                looked += spot.look(at, self.views);
            }
            for (pixels, flashes) in flashing.iter_mut().zip(spot.flashes) {
                *pixels += if flashes { spot.pixels } else { 0.0 };
            }
        }
        self.work += self.spots.len() / 4 + looked * 2;
        let judged = flashing.into_iter().zip(self.views);
        if judged
            .into_iter()
            .any(|(pixels, judged)| judged && pixels > MOST_PIXELS)
        {
            return Err("has a recipe that flashes more than three times a second".into());
        }
        if self.work > MAX_WORK {
            return Err(
                "has a recipe that works out or draws too much: draw less, or for less long".into(),
            );
        }
        Ok(())
    }

    /// Looks once more at the ground everything is taken off again.
    fn end(&mut self, duration_ms: u32) -> Result<(), String> {
        self.begin();
        self.look(duration_ms as f32)
    }

    fn logical(&self, area: Area) -> Bounds {
        let bounds = Bounds::of(area);
        Bounds {
            left: bounds.left / self.unit,
            top: bounds.top / self.unit,
            right: bounds.right / self.unit,
            bottom: bounds.bottom / self.unit,
        }
    }

    /// Lays what `paint` answers with on every spot within `bounds`, `cost` being what asking it
    /// takes.
    fn lay(
        &mut self,
        bounds: Bounds,
        cost: usize,
        mut paint: impl FnMut(Point, &mut dyn FnMut([f32; 4], f32)),
    ) {
        let mut asked = 0;
        for spot in &mut self.spots {
            if holds(bounds, spot.at) {
                asked += 1;
                paint(spot.at, &mut |color, share| {
                    spot.lay(self.laying, color, share);
                });
            }
        }
        self.work += self.spots.len() / 4 + asked * cost;
    }
}

fn holds(bounds: Bounds, point: Point) -> bool {
    (bounds.left..bounds.right).contains(&point.x) && (bounds.top..bounds.bottom).contains(&point.y)
}

fn channels(color: Color) -> [f32; 4] {
    color.to_rgba().map(|channel| f32::from(channel) / 255.0)
}

impl Painter for Meter {
    fn unit(&self) -> i32 {
        self.unit as i32
    }

    fn fill(&mut self, area: Area, color: Color) {
        let color = channels(color);
        self.lay(self.logical(area), 2, |_, lay| lay(color, 1.0));
    }

    fn shaped(&mut self, shaped: &Shaped) {
        let own = self.logical(shaped.area);
        // A glow lies behind the whole box as well as round it, and shows through its fill.
        let glow = shaped.glow.map(|glow| (glow, channels(glow.color)));
        let edge = shaped.edge.map(|edge| (edge.width, channels(edge.color)));
        let reach = glow.map_or(own, |(glow, _)| own.union(glow.reach(own, 1.0)));
        self.lay(reach, 8, |at, lay| {
            if let Some((glow, color)) = &glow {
                lay(*color, Glow::strength(glow, own, &shaped.corners, at, 1.0));
            }
            let outline = distance(own, &shaped.corners, at);
            if outline <= 0.0 {
                match edge {
                    Some((width, color)) if outline > -width => lay(color, 1.0),
                    _ => lay(Fill::at(&shaped.fill, own, at), 1.0),
                }
            }
        });
    }

    fn stroke(&mut self, from: Point, to: Point, width: f32, color: Color) {
        let [from, to] =
            [from, to].map(|point| Point::new(point.x / self.unit, point.y / self.unit));
        let half = (width / self.unit).max(1.0) / 2.0;
        let (along, down) = (to.x - from.x, to.y - from.y);
        let length = (along * along + down * down).max(f32::MIN_POSITIVE);
        let color = channels(color);
        let bounds = round(&[from, to]).grown(half);
        self.lay(bounds, 4, |at, lay| {
            let (x, y) = (at.x - from.x, at.y - from.y);
            let share = ((x * along + y * down) / length).clamp(0.0, 1.0);
            if (x - along * share).hypot(y - down * share) <= half {
                lay(color, 1.0);
            }
        });
    }

    fn polygon(&mut self, points: &[Point], color: Color) {
        let points: Vec<Point> = points
            .iter()
            .map(|point| Point::new(point.x / self.unit, point.y / self.unit))
            .collect();
        if points.is_empty() {
            return;
        }
        let corners: Vec<(f32, f32)> = points.iter().map(|point| (point.x, point.y)).collect();
        let color = channels(color);
        self.lay(round(&points), 2 + corners.len(), |at, lay| {
            if polygon_covers(&corners, at.x, at.y) {
                lay(color, 1.0);
            }
        });
    }

    /// Letters count as filling the line they stand on.
    fn text(&mut self, area: Area, text: &Text<'_>) {
        let own = self.logical(area);
        let wide = (text.text.chars().count() as f32 * text.style.size * 0.7).min(own.width());
        let high = text.style.size.min(own.height());
        let (x, y) = (
            (own.left + own.right - wide) / 2.0,
            (own.top + own.bottom - high) / 2.0,
        );
        let color = channels(text.color);
        let line = Bounds {
            left: x,
            top: y,
            right: x + wide,
            bottom: y + high,
        };
        self.lay(line, 2, |_, lay| lay(color, 1.0));
    }

    fn image(&mut self, _: Area, _: &Image<'_>) {}

    fn icon(&mut self, _: Area, _: Icon, _: Color) {}
}

/// The box round `points`.
fn round(points: &[Point]) -> Bounds {
    let least = |of: fn(&Point) -> f32| points.iter().map(of).fold(f32::INFINITY, f32::min);
    let most = |of: fn(&Point) -> f32| points.iter().map(of).fold(f32::NEG_INFINITY, f32::max);
    Bounds {
        left: least(|point| point.x),
        top: least(|point| point.y),
        right: most(|point| point.x),
        bottom: most(|point| point.y),
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::super::theme::Theme;
    use super::*;
    use serde::de::DeserializeOwned;
    use serde_json::{json, Value};

    fn read<T: DeserializeOwned>(written: &Value) -> T {
        T::deserialize(written).expect("it reads")
    }

    /// Lit and dark `times` over.
    fn strobe(times: u32) -> Value {
        json!({ "fade": ["main", { "max": [
            { "sin": { "mul": ["progress", { "mul": [2, "pi"] }, times] } }, 0] }] })
    }

    fn filled(times: u32) -> Value {
        json!([{ "draw": [{ "fill": { "color": strobe(times) } }] }])
    }

    /// Where every number, word and switch in `written` stands.
    fn leaves(written: &Value, at: &str, all: &mut Vec<String>) {
        match written {
            Value::Object(entries) => {
                for (key, value) in entries {
                    leaves(value, &format!("{at}/{key}"), all);
                }
            }
            Value::Array(entries) => {
                for (index, value) in entries.iter().enumerate() {
                    leaves(value, &format!("{at}/{index}"), all);
                }
            }
            _ => all.push(at.to_owned()),
        }
    }

    /// Something else that may stand where `leaf` does.
    fn others(leaf: &Value) -> Vec<Value> {
        match leaf {
            Value::Bool(is) => vec![json!(!is)],
            Value::Number(number) => match number.as_u64() {
                Some(number) => vec![json!(number + 1)],
                None => vec![json!(number.as_f64().expect("a number") + 0.5)],
            },
            _ => [
                "#12345678",
                "width",
                "height",
                "main",
                "event",
                "ink",
                "linear",
                "ease_in",
                "own",
                "square",
            ]
            .into_iter()
            .filter(|other| leaf != other)
            .map(Value::from)
            .collect(),
        }
    }

    /// Changes every leaf of `written` in turn but those `unseen`, and holds each to another key.
    fn every_leaf_counts<T: DeserializeOwned>(
        written: &Value,
        unseen: &[&str],
        key: fn(&T) -> Written,
    ) {
        let known = key(&read(written));
        assert_eq!(key(&read(written)), known);
        let mut all = Vec::new();
        leaves(written, "", &mut all);
        for at in all {
            let leaf = written.pointer(&at).expect("it stands there");
            let changed = others(leaf).into_iter().find_map(|other| {
                let mut changed = written.clone();
                *changed.pointer_mut(&at).expect("it stands there") = other;
                T::deserialize(&changed).ok()
            });
            let seen = !unseen.iter().any(|unseen| at.starts_with(unseen));
            let Some(changed) = changed else {
                assert!(!seen, "nothing else fits {at}");
                continue;
            };
            assert_eq!(key(&changed) == known, !seen, "{at}");
        }
    }

    #[test]
    fn whatever_is_drawn_from_tells_two_recipes_apart() {
        let (mut reactions, mut personalities) = (0, 0);
        for shipped in super::super::super::super::theme::carried() {
            let theme = Theme::parse(shipped.file).expect("a shipped theme parses");
            let written = serde_json::to_value(&theme.reactions).expect("it writes down");
            for part in ["mutator", "desktop"] {
                for reaction in written[part]
                    .as_object()
                    .into_iter()
                    .flat_map(|all| all.values())
                {
                    every_leaf_counts(reaction, &[], Written::reaction);
                    reactions += 1;
                }
            }
            let personality = &written["notification"];
            if !personality.is_null() {
                every_leaf_counts(personality, &["/sound"], Written::personality);
                personalities += 1;
            }
        }
        assert!(reactions > 0 && personalities > 0);
        // What a theme may leave out counts where it is written, and which of the two it is.
        let steps = filled(1);
        let plain = json!({ "duration_ms": 900, "recipe": { "steps": steps } });
        let key = |written: &Value| Written::reaction(&read(written));
        for (name, value) in [("pulses", json!(2)), ("colours", json!(["#ffffff"]))] {
            let mut more = plain.clone();
            more[name] = value;
            assert_ne!(key(&more), key(&plain), "{name}");
        }
        let plain = json!({ "duration_ms": 900, "recipe": { "over": steps } });
        let key = |written: &Value| Written::personality(&read(written));
        for (name, value) in [
            ("values", json!([{ "name": "a", "is": 1 }])),
            (
                "inside",
                json!([{ "draw": [{ "fill": { "color": "ink" } }] }]),
            ),
            ("under", steps.clone()),
            ("reveal", json!({})),
        ] {
            let mut more = plain.clone();
            more["recipe"][name] = value;
            assert_ne!(key(&more), key(&plain), "{name}");
        }
    }

    #[test]
    fn what_is_known_to_be_calm_never_excuses_what_flashes() {
        let calm = json!({ "duration_ms": 2_000, "colours": ["#ffffff"],
            "recipe": { "steps": filled(5) } });
        for (name, value) in [
            ("duration_ms", json!(1_000)),
            ("pulses", json!(2)),
            ("recipe", json!({ "steps": filled(9) })),
        ] {
            reaction(&read(&calm)).expect("five flashes in two seconds");
            let mut flashing = calm.clone();
            flashing[name] = value;
            // Nor does having been refused once.
            for _ in 0..2 {
                reaction(&read(&flashing)).expect_err(name);
            }
            look_at_reaction(&read(&flashing)).expect_err(name);
        }
        let mut unseen = calm.clone();
        unseen["duration_ms"] = json!(1_000);
        unseen["colours"] = json!(["#ffffff00"]);
        reaction(&read(&unseen)).expect("nobody sees it");
        unseen["colours"] = json!(["#ffffff"]);
        reaction(&read(&unseen)).expect_err("everybody sees it");

        // Strobing only once the words are uncovered one by one.
        let waiting = json!([{
            "when": [{ "at_most": [0, "caret_left"] }],
            "draw": [{ "fill": { "color": strobe(9) } }],
        }]);
        let calm = json!({ "duration_ms": 2_000, "colours": ["#ffffff"],
            "recipe": { "under": filled(5), "over": waiting } });
        for (at, value) in [
            ("/duration_ms", json!(1_000)),
            ("/recipe/under", filled(9)),
            ("/recipe/over", filled(9)),
            (
                "/recipe",
                json!({ "under": filled(5), "over": waiting, "reveal": {} }),
            ),
        ] {
            personality(&read(&calm)).expect("five flashes in two seconds");
            let mut flashing = calm.clone();
            *flashing.pointer_mut(at).expect("it stands there") = value;
            for _ in 0..2 {
                personality(&read(&flashing)).expect_err(at);
            }
            look_at_personality(&read(&flashing)).expect_err(at);
        }
    }

    fn lasting(duration_ms: u32) -> Written {
        let written = json!({ "duration_ms": duration_ms, "recipe": { "steps": filled(1) } });
        Written::reaction(&read(&written))
    }

    #[test]
    fn only_so_many_are_known_and_the_longest_known_goes_first() {
        let calm = Calm::new();
        for duration in 0..3 * MOST_CALM as u32 {
            calm.or_look(lasting(duration), || Ok(())).expect("calm");
            assert!(calm.known().len() <= MOST_CALM);
        }
        assert_eq!(calm.known().len(), MOST_CALM);
        let never = || -> Result<(), String> { panic!("it is known") };
        for duration in 2 * MOST_CALM as u32..3 * MOST_CALM as u32 {
            calm.or_look(lasting(duration), never).expect("calm");
        }
        assert_eq!(calm.known().len(), MOST_CALM);
        // What was forgotten is looked at again, and what is refused is never known.
        for _ in 0..2 {
            let refused = calm.or_look(lasting(0), || Err("flashes".into()));
            assert_eq!(refused, Err("flashes".into()));
        }
        assert_eq!(calm.known().len(), MOST_CALM);
    }

    #[test]
    fn somebody_panicking_leaves_what_is_known_in_use() {
        let calm = Calm::new();
        calm.or_look(lasting(1), || Ok(())).expect("calm");
        std::thread::scope(|scope| {
            let panicked = scope.spawn(|| {
                let _known = calm.known();
                panic!("while holding what is known");
            });
            assert!(panicked.join().is_err());
        });
        assert!(calm.0.is_poisoned());
        calm.or_look(lasting(1), || panic!("it is known"))
            .expect("calm");
        calm.or_look(lasting(2), || Ok(())).expect("calm");
        calm.or_look(lasting(3), || Err("flashes".into()))
            .expect_err("still refused");
        assert_eq!(calm.known().len(), 2);
    }
}
