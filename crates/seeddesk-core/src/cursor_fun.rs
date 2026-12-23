//! The pointer's playful effects as the broker plays them: falling asleep
//! when it is left alone, getting dizzy after a hard shake, and a comet's
//! tail behind fast motion.
//!
//! The generation declares whether and how each plays ([`CursorSleep`],
//! [`CursorDizzy`], [`CursorComet`]);
//! everything that follows the pointer itself happens here, on the broker's
//! clock, from where the pointer really is when a frame is drawn, so it keeps
//! pace with every display without a round trip. The idle clock is the
//! broker's too: the first motion, press or turn of the wheel it receives
//! wakes a sleeping pointer at once.
//!
//! What these effects draw around the pointer — the "Zzz" a sleeping pointer
//! breathes, the stars circling a dizzy one, the tail and its sparks — are [`Particle`]s on the front layer, drawn by the broker's
//! particle program exactly as a theme's particles are, and so left out of
//! captures with them. Everything here is a pure function of the moments and
//! positions it was given, so a test on the manual clock sees exactly what a
//! display shows.
//!
//! Other effects that live beside the pointer read its state here at frame
//! time: [`PointerSleep::sleepiness`], [`PointerSleep::tilt_share`] and
//! [`PointerSleep::woke_at`], [`PointerDizzy::dizziness`] and
//! [`PointerDizzy::started_at`], [`CometTail::sparks`], and [`tilted`] for where a point of the
//! pointer's drawing stands once it has tilted over.

use crate::desktop_protocol::{
    CursorComet, CursorDizzy, CursorSleep, Particle, ParticleLayer, ParticleSprite,
    SCENE_UNITS_PER_PIXEL,
};
use std::collections::VecDeque;
use std::f64::consts::{PI, TAU};
use std::time::{Duration, Instant};

const UNIT: f64 = SCENE_UNITS_PER_PIXEL as f64;

fn seconds(from: Instant, to: Instant) -> f64 {
    to.saturating_duration_since(from).as_secs_f64()
}

fn smoothstep(along: f64) -> f64 {
    let along = along.clamp(0.0, 1.0);
    along * along * (3.0 - 2.0 * along)
}

fn mix(from: f64, to: f64, along: f64) -> f64 {
    from + (to - from) * along
}

fn straight(rgba: [u8; 4]) -> [f64; 4] {
    rgba.map(|channel| f64::from(channel) / 255.0)
}

/// A number for draw `draw` of thing `index`, evenly spread over 0..1.
fn random(index: u64, draw: u64) -> f64 {
    let mut x =
        index.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ draw.wrapping_mul(0xD1B5_4A32_D192_ED03);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 31;
    (x >> 11) as f64 / (1_u64 << 53) as f64
}

/// One particle on the front layer, `size` logical pixels across, at
/// `centre` in logical desktop pixels.
fn particle(
    sprite: ParticleSprite,
    centre: [f64; 2],
    size: f64,
    angle: f64,
    rgba: [f64; 4],
    glow: f64,
) -> Particle {
    Particle {
        sprite,
        custom_sprite: None,
        layer: ParticleLayer::Front,
        centre: [centre[0] * UNIT, centre[1] * UNIT],
        length: size * UNIT,
        size: size * UNIT,
        axis: [angle.cos(), angle.sin()],
        flip: 1.0,
        rgba,
        glow,
        variant: 0.0,
    }
}

/// A dark copy of `body` a little larger, drawn behind it, so a light mark
/// reads over a light window as well as over a dark one.
fn shadowed(body: Particle, out: &mut Vec<Particle>) {
    let grow = UNIT * 1.6;
    out.push(body);
    out.push(Particle {
        length: body.length + grow,
        size: body.size + grow,
        rgba: [0.0, 0.0, 0.0, body.rgba[3] * 0.45],
        glow: 0.0,
        ..body
    });
}

/// How long a pointer that tilted while it slept takes to stand straight
/// again once it wakes.
const STRAIGHTEN_SECONDS: f64 = 0.35;
/// How far into falling asleep the first "Z" rises.
const ZZZ_FROM: f64 = 0.6;
const ZZZ_INTERVAL: f64 = 0.9;
const ZZZ_LIFE: f64 = 2.7;

#[derive(Clone, Debug, Default)]
pub struct PointerSleep {
    /// When the pointer was last moved or pressed; the first moment the
    /// broker played it, before anything touched it.
    touched: Option<Instant>,
    /// When it last woke, and how sleepy it was then.
    woke: Option<(Instant, f64)>,
}

impl PointerSleep {
    pub fn start(&mut self, at: Instant) {
        self.touched.get_or_insert(at);
    }

    /// The pointer was moved or pressed at `at`: whatever sleep it was in
    /// ends at once. Whether it was asleep at all, so the display holding it
    /// draws it awake.
    pub fn touch(&mut self, at: Instant, sleep: Option<&CursorSleep>) -> bool {
        let sleepy = self.sleepiness(at, sleep);
        let tilted = self.tilt_share(at, sleep);
        if sleepy > 0.0 {
            self.woke = Some((at, sleepy));
        }
        self.touched = Some(at);
        sleepy > 0.0 || tilted > 0.0
    }

    /// How far asleep the pointer is at `at`, from 0 awake to 1 fast asleep.
    #[must_use]
    pub fn sleepiness(&self, at: Instant, sleep: Option<&CursorSleep>) -> f64 {
        let (Some(sleep), Some(touched)) = (sleep, self.touched) else {
            return 0.0;
        };
        let idle = seconds(touched, at) - f64::from(sleep.after_ms) / 1000.0;
        if idle <= 0.0 {
            return 0.0;
        }
        smoothstep(idle / (f64::from(sleep.fall_ms.max(1)) / 1000.0))
    }

    #[must_use]
    pub fn woke_at(&self) -> Option<Instant> {
        self.woke.map(|(at, _)| at)
    }

    #[must_use]
    pub fn falls_asleep_at(&self, sleep: Option<&CursorSleep>) -> Option<Instant> {
        Some(self.touched? + Duration::from_millis(u64::from(sleep?.after_ms)))
    }

    /// How far a pointer that does not swing is tilted over, as a share of
    /// the declared tilt: as far as it has fallen asleep, or, once it woke,
    /// what it had then, straightening.
    #[must_use]
    pub fn tilt_share(&self, at: Instant, sleep: Option<&CursorSleep>) -> f64 {
        if sleep.is_none() {
            return 0.0;
        }
        let waking = self.woke.map_or(0.0, |(woke, from)| {
            from * (1.0 - smoothstep(seconds(woke, at) / STRAIGHTEN_SECONDS))
        });
        self.sleepiness(at, sleep).max(waking)
    }

    /// Whether a frame drawn at `at` differs from the one before: the
    /// pointer falling asleep, straightening, or breathing its "Zzz".
    #[must_use]
    pub fn moving(&self, at: Instant, sleep: Option<&CursorSleep>) -> bool {
        let sleepy = self.sleepiness(at, sleep);
        (sleepy > 0.0 && (sleepy < 1.0 || sleep.is_some_and(|sleep| sleep.zzz)))
            || self
                .woke
                .is_some_and(|(woke, _)| seconds(woke, at) < STRAIGHTEN_SECONDS)
    }

    /// The "Zzz" rising from a sleeping pointer whose hotspot is at
    /// `hotspot`, in logical desktop pixels, as a frame shown at `at` draws
    /// them.
    pub fn particles(
        &self,
        at: Instant,
        sleep: Option<&CursorSleep>,
        hotspot: [f64; 2],
        out: &mut Vec<Particle>,
    ) {
        let (Some(sleep), Some(touched)) = (sleep, self.touched) else {
            return;
        };
        if !sleep.zzz || self.sleepiness(at, Some(sleep)) <= 0.0 {
            return;
        }
        let first =
            f64::from(sleep.after_ms) / 1000.0 + f64::from(sleep.fall_ms) / 1000.0 * ZZZ_FROM;
        let since = seconds(touched, at) - first;
        if since < 0.0 {
            return;
        }
        let colour = straight(sleep.zzz_rgba);
        let newest = (since / ZZZ_INTERVAL).floor() as u64;
        let oldest = ((since - ZZZ_LIFE) / ZZZ_INTERVAL).ceil().max(0.0) as u64;
        for index in (oldest..=newest).rev() {
            let age = since - index as f64 * ZZZ_INTERVAL;
            if !(0.0..ZZZ_LIFE).contains(&age) {
                continue;
            }
            let share = age / ZZZ_LIFE;
            let large = if index % 3 == 2 { 1.25 } else { 1.0 };
            let size = mix(6.0, 12.0, smoothstep(share)) * large;
            let rise = 34.0 * share;
            let drift = 12.0 * share + 2.5 * (TAU * (share * 1.3 + random(index, 1))).sin();
            let fade = smoothstep(share / 0.15) * (1.0 - smoothstep((share - 0.6) / 0.4));
            let centre = [hotspot[0] + 9.0 + drift, hotspot[1] - 5.0 - rise];
            let angle = (-12.0 + 10.0 * (random(index, 2) - 0.5)) * PI / 180.0;
            shadowed(
                particle(
                    ParticleSprite::Zed,
                    centre,
                    size,
                    angle,
                    [colour[0], colour[1], colour[2], colour[3] * fade],
                    0.0,
                ),
                out,
            );
        }
    }
}

/// How long the stars take to appear, and the share of the whole dizzy
/// spell over which they fade away at its end.
const DIZZY_ARRIVE: f64 = 0.15;
const DIZZY_FADE: f64 = 0.35;
/// How many times a second the stars go round.
const STAR_TURNS: f64 = 1.1;
/// How wide and how high the stars' round is, in logical pixels.
const STAR_ROUND: [f64; 2] = [13.0, 5.0];

/// The dizzy spell the generation declared, and when it started.
#[derive(Clone, Debug, Default)]
pub struct PointerDizzy {
    started: Option<(u64, Instant)>,
}

impl PointerDizzy {
    /// Identifies spells by ID only; retains started across None so re-declaring an ID resumes
    /// instead of restarting.
    pub fn adopt(&mut self, dizzy: Option<&CursorDizzy>, at: Instant) -> bool {
        match dizzy {
            Some(dizzy) if self.started.is_none_or(|(id, _)| id != dizzy.id) => {
                self.started = Some((dizzy.id, at));
                true
            }
            _ => false,
        }
    }

    /// How dizzy the pointer is at `at`, from 0 not at all to 1 at the height
    /// of the spell.
    #[must_use]
    pub fn dizziness(&self, at: Instant, dizzy: Option<&CursorDizzy>) -> f64 {
        let (Some(dizzy), Some((id, started))) = (dizzy, self.started) else {
            return 0.0;
        };
        if id != dizzy.id {
            return 0.0;
        }
        let length = f64::from(dizzy.duration_ms.max(1)) / 1000.0;
        let elapsed = seconds(started, at);
        if elapsed >= length {
            return 0.0;
        }
        let share = elapsed / length;
        smoothstep(elapsed / DIZZY_ARRIVE)
            * (1.0 - smoothstep((share - (1.0 - DIZZY_FADE)) / DIZZY_FADE))
    }

    #[must_use]
    pub fn started_at(&self) -> Option<Instant> {
        self.started.map(|(_, at)| at)
    }

    #[must_use]
    pub fn moving(&self, at: Instant, dizzy: Option<&CursorDizzy>) -> bool {
        self.dizziness(at, dizzy) > 0.0
    }

    pub fn particles(
        &self,
        at: Instant,
        dizzy: Option<&CursorDizzy>,
        hotspot: [f64; 2],
        out: &mut Vec<Particle>,
    ) {
        let strength = self.dizziness(at, dizzy);
        let (Some(dizzy), Some((_, started))) = (dizzy, self.started) else {
            return;
        };
        if strength <= 0.0 {
            return;
        }
        let elapsed = seconds(started, at);
        let colour = straight(dizzy.star_rgba);
        let count = u32::from(dizzy.stars.max(1));
        // Above the tip, as stars circle a cartoon head.
        let middle = [hotspot[0], hotspot[1] - 4.0];
        for star in 0..count {
            let turn = TAU * (f64::from(star) / f64::from(count) + STAR_TURNS * elapsed);
            let (sin, cos) = turn.sin_cos();
            // The far side of the round is smaller and dimmer.
            let near = 0.5 + 0.5 * sin;
            let size = mix(5.5, 8.5, near);
            let centre = [
                middle[0] + STAR_ROUND[0] * cos,
                middle[1] + STAR_ROUND[1] * sin,
            ];
            let spin = TAU * 0.6 * elapsed + f64::from(star);
            shadowed(
                particle(
                    ParticleSprite::Star,
                    centre,
                    size,
                    spin,
                    [
                        colour[0],
                        colour[1],
                        colour[2],
                        colour[3] * strength * mix(0.7, 1.0, near),
                    ],
                    0.35,
                ),
                out,
            );
        }
    }
}

/// Slower than this, in logical pixels per second, the pointer leaves no tail.
const COMET_COOL_SPEED: f64 = 500.0;
/// At this speed and faster the tail burns at its hottest.
const COMET_HOT_SPEED: f64 = 3000.0;
/// The shortest time between two of the tail's points, so a mouse reporting
/// a thousand times a second costs the tail no more than a fast display.
const COMET_SAMPLE: Duration = Duration::from_millis(4);
/// A pointer that jumped further than this was put there rather than moved.
const COMET_JUMP: f64 = 600.0;
pub const MAX_COMET_SPARKS: usize = 96;
const SPARK_LIFE: [f64; 2] = [0.25, 0.55];
/// Matches desktop caret-spark physics so all SeedDesk sparks fall alike.
const SPARK_GRAVITY: f64 = 900.0;
const SPARK_DRAG: f64 = 1.2;
const MAX_TAIL_DOTS: usize = 240;

#[derive(Clone, Copy, Debug)]
struct TailPoint {
    at: Instant,
    point: [f64; 2],
    /// How hot the tail burns here, 0..1.
    heat: f64,
    /// Whether the pointer jumped here, so nothing joins it to the point
    /// before.
    jumped: bool,
}

#[derive(Clone, Copy, Debug)]
struct Spark {
    born: Instant,
    from: [f64; 2],
    velocity: [f64; 2],
    life: f64,
    heat: f64,
    seed: u64,
}

impl Spark {
    fn place(&self, age: f64) -> [f64; 2] {
        let carried = (1.0 - (-SPARK_DRAG * age).exp()) / SPARK_DRAG;
        [
            self.from[0] + self.velocity[0] * carried,
            self.from[1] + self.velocity[1] * carried + 0.5 * SPARK_GRAVITY * age * age,
        ]
    }

    fn heading(&self, age: f64) -> f64 {
        let slowed = (-SPARK_DRAG * age).exp();
        (self.velocity[1] * slowed + SPARK_GRAVITY * age).atan2(self.velocity[0] * slowed)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CometSpark {
    /// Where it is, in logical desktop pixels.
    pub at: [f64; 2],
    /// How much of its glow it has left, 0..1.
    pub glow: f64,
}

/// The colour fire burning `heat` hot (0 the coolest a tail burns, 1 the
/// hottest) shows `along` its life (0 born, 1 gone), passing through the
/// comet's three stops.
fn fire(comet: &CursorComet, heat: f64, along: f64) -> [f64; 4] {
    let stop = |index: usize| -> [f64; 4] {
        let (cool, hot) = (
            straight(comet.cool_fire[index]),
            straight(comet.hot_fire[index]),
        );
        std::array::from_fn(|channel| mix(cool[channel], hot[channel], heat.clamp(0.0, 1.0)))
    };
    let along = along.clamp(0.0, 1.0) * 2.0;
    let (from, to, share) = if along < 1.0 {
        (stop(0), stop(1), along)
    } else {
        (stop(1), stop(2), along - 1.0)
    };
    std::array::from_fn(|channel| mix(from[channel], to[channel], share))
}

#[derive(Clone, Debug, Default)]
pub struct CometTail {
    points: VecDeque<TailPoint>,
    sparks: VecDeque<Spark>,
    /// Sparks owed but not yet thrown: a share of one.
    owed: f64,
    next_seed: u64,
}

impl CometTail {
    pub fn clear(&mut self) {
        self.points.clear();
        self.sparks.clear();
        self.owed = 0.0;
    }

    /// The pointer stands at `point` at `at`. Whether that left a tail the
    /// display holding the pointer must draw.
    pub fn note(&mut self, at: Instant, point: [f64; 2], comet: Option<&CursorComet>) -> bool {
        let Some(comet) = comet else {
            self.clear();
            return false;
        };
        self.forget_before(at, comet);
        let Some(last) = self.points.back().copied() else {
            self.points.push_back(TailPoint {
                at,
                point,
                heat: 0.0,
                jumped: true,
            });
            return false;
        };
        let elapsed = at.saturating_duration_since(last.at);
        if elapsed < COMET_SAMPLE {
            return self.moving(at, Some(comet));
        }
        let step = [point[0] - last.point[0], point[1] - last.point[1]];
        let distance = step[0].hypot(step[1]);
        if distance > COMET_JUMP {
            self.points.push_back(TailPoint {
                at,
                point,
                heat: 0.0,
                jumped: true,
            });
            return self.moving(at, Some(comet));
        }
        let speed = distance / elapsed.as_secs_f64();
        let heat_now =
            ((speed - COMET_COOL_SPEED) / (COMET_HOT_SPEED - COMET_COOL_SPEED)).clamp(0.0, 1.0);
        // Heating is quick and cooling gentle, so a flick's tail does not
        // flicker with the unevenness of the mouse's reports.
        let heat = if heat_now > last.heat {
            mix(last.heat, heat_now, 0.6)
        } else {
            mix(last.heat, heat_now, 0.3)
        };
        self.points.push_back(TailPoint {
            at,
            point,
            heat,
            jumped: false,
        });
        self.throw_sparks(at, last.point, point, distance, heat, comet);
        self.moving(at, Some(comet))
    }

    fn throw_sparks(
        &mut self,
        at: Instant,
        from: [f64; 2],
        to: [f64; 2],
        distance: f64,
        heat: f64,
        comet: &CursorComet,
    ) {
        if heat <= 0.0 || distance <= 0.0 {
            return;
        }
        self.owed += distance / 100.0 * f64::from(comet.sparks) * heat;
        let back = [(from[0] - to[0]) / distance, (from[1] - to[1]) / distance];
        while self.owed >= 1.0 {
            self.owed -= 1.0;
            let seed = self.next_seed;
            self.next_seed = self.next_seed.wrapping_add(1);
            let draw = |n| random(seed, n);
            let along = draw(0);
            let back_speed = mix(40.0, 220.0, draw(1)) * (0.5 + heat);
            let across = mix(-240.0, 240.0, draw(2));
            let velocity = [
                back[0] * back_speed - back[1] * across,
                back[1] * back_speed + back[0] * across - 90.0,
            ];
            if self.sparks.len() >= MAX_COMET_SPARKS {
                self.sparks.pop_front();
            }
            self.sparks.push_back(Spark {
                born: at,
                from: [
                    mix(to[0], from[0], along * 0.5),
                    mix(to[1], from[1], along * 0.5),
                ],
                velocity,
                life: mix(SPARK_LIFE[0], SPARK_LIFE[1], draw(3)) * (0.6 + 0.4 * heat),
                heat,
                seed,
            });
        }
    }

    fn forget_before(&mut self, at: Instant, comet: &CursorComet) {
        let tail = Duration::from_millis(u64::from(comet.tail_ms));
        // Keep the newest point so the next motion has a baseline.
        while self.points.len() > 1
            && self
                .points
                .front()
                .is_some_and(|point| at.saturating_duration_since(point.at) > tail)
        {
            self.points.pop_front();
        }
        while self
            .sparks
            .front()
            .is_some_and(|spark| seconds(spark.born, at) >= SPARK_LIFE[1])
        {
            self.sparks.pop_front();
        }
    }

    /// Whether the tail or a spark still shows at `at`.
    #[must_use]
    pub fn moving(&self, at: Instant, comet: Option<&CursorComet>) -> bool {
        let Some(comet) = comet else {
            return false;
        };
        let tail = f64::from(comet.tail_ms) / 1000.0;
        self.sparks
            .iter()
            .any(|spark| seconds(spark.born, at) < spark.life)
            || self
                .points
                .iter()
                .any(|point| point.heat > 0.0 && seconds(point.at, at) < tail)
    }

    #[must_use]
    pub fn sparks(&self, at: Instant) -> Vec<CometSpark> {
        self.sparks
            .iter()
            .filter_map(|spark| {
                let age = seconds(spark.born, at);
                (age < spark.life).then(|| CometSpark {
                    at: spark.place(age),
                    glow: 1.0 - age / spark.life,
                })
            })
            .collect()
    }

    /// The tail behind a pointer whose hotspot is at `hotspot`, and its
    /// sparks, as a frame shown at `at` draws them: the hot head at the
    /// tip, thinning and cooling along the way the pointer came.
    pub fn particles(
        &self,
        at: Instant,
        comet: Option<&CursorComet>,
        hotspot: [f64; 2],
        out: &mut Vec<Particle>,
    ) {
        let Some(comet) = comet else {
            return;
        };
        let tail = f64::from(comet.tail_ms.max(1)) / 1000.0;
        for spark in &self.sparks {
            let age = seconds(spark.born, at);
            if age >= spark.life {
                continue;
            }
            let share = age / spark.life;
            let mut body = particle(
                ParticleSprite::Spark,
                spark.place(age),
                mix(mix(2.0, 3.0, spark.heat), 1.0, share),
                spark.heading(age),
                fire(comet, spark.heat, share),
                mix(0.4, 0.85, spark.heat),
            );
            body.length = mix(4.0, 8.0, random(spark.seed, 7)) * UNIT;
            out.push(body);
        }
        let mut points: Vec<TailPoint> = self
            .points
            .iter()
            .copied()
            .filter(|point| seconds(point.at, at) < tail)
            .collect();
        let Some(newest) = points.last().copied() else {
            return;
        };
        if newest.heat <= 0.0 && points.iter().all(|point| point.heat <= 0.0) {
            return;
        }
        points.push(TailPoint {
            at,
            point: hotspot,
            heat: newest.heat,
            jumped: (hotspot[0] - newest.point[0]).hypot(hotspot[1] - newest.point[1]) > COMET_JUMP,
        });
        let length: f64 = points
            .windows(2)
            .filter(|pair| !pair[1].jumped)
            .map(|pair| {
                (pair[1].point[0] - pair[0].point[0]).hypot(pair[1].point[1] - pair[0].point[1])
            })
            .sum();
        let spacing = (length / MAX_TAIL_DOTS as f64).max(1.0);
        let mut cores = Vec::new();
        for pair in points.windows(2).rev() {
            let (older, newer) = (pair[0], pair[1]);
            if newer.jumped {
                continue;
            }
            let reach = (newer.point[0] - older.point[0]).hypot(newer.point[1] - older.point[1]);
            let dots = (reach / spacing).ceil().max(1.0) as usize;
            for dot in 0..dots {
                let along = dot as f64 / dots as f64;
                let when = mix(seconds(older.at, at), seconds(newer.at, at), 1.0 - along);
                let life = 1.0 - when / tail;
                let heat = mix(newer.heat, older.heat, along);
                if life <= 0.0 || heat <= 0.0 {
                    continue;
                }
                let centre = [
                    mix(newer.point[0], older.point[0], along),
                    mix(newer.point[1], older.point[1], along),
                ];
                let width = mix(1.5, 7.0, heat) * life.powf(0.7);
                let mut glowing = fire(comet, heat, 1.0 - life);
                glowing[3] *= (heat * 2.0).min(1.0);
                out.push(particle(
                    ParticleSprite::Dot,
                    centre,
                    width,
                    0.0,
                    glowing,
                    0.5,
                ));
                if heat * life > 0.35 {
                    let mut core = straight(comet.hot_fire[0]);
                    core[3] *= (heat * life - 0.35) / 0.65;
                    cores.push(particle(
                        ParticleSprite::Dot,
                        centre,
                        width * 0.45,
                        0.0,
                        core,
                        0.0,
                    ));
                }
            }
        }
        // The white-hot core in front of the glow, youngest in front.
        out.splice(0..0, cores);
    }
}

/// `point`, in scene units from the hotspot as the pointer's drawing
/// declares it, where it is drawn once the drawing is turned `turn` radians
/// clockwise about the hotspot: where a sleeping pointer's tilt carries it.
#[must_use]
pub fn tilted(point: [i32; 2], turn: f64) -> [f64; 2] {
    let (sin, cos) = turn.sin_cos();
    let [x, y] = point.map(f64::from);
    [x * cos - y * sin, x * sin + y * cos]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sleep() -> CursorSleep {
        CursorSleep {
            after_ms: 60_000,
            fall_ms: 4_000,
            tilt_mrad: 785,
            sag_gravity: 1_500,
            zzz: true,
            zzz_rgba: [150, 180, 255, 255],
        }
    }

    fn after(start: Instant, millis: u64) -> Instant {
        start + Duration::from_millis(millis)
    }

    #[test]
    fn a_pointer_left_alone_falls_asleep_and_a_touch_wakes_it_at_once() {
        let start = crate::clock::behaviour();
        let sleep = sleep();
        let mut pointer = PointerSleep::default();
        assert_eq!(
            pointer.sleepiness(start, Some(&sleep)),
            0.0,
            "never started"
        );
        pointer.start(start);
        assert_eq!(
            pointer.falls_asleep_at(Some(&sleep)),
            Some(after(start, 60_000))
        );
        assert_eq!(pointer.sleepiness(after(start, 59_999), Some(&sleep)), 0.0);
        assert!(!pointer.moving(after(start, 59_999), Some(&sleep)));
        let falling = pointer.sleepiness(after(start, 62_000), Some(&sleep));
        assert!(falling > 0.2 && falling < 0.8, "{falling}");
        assert!(pointer.moving(after(start, 62_000), Some(&sleep)));
        assert_eq!(pointer.sleepiness(after(start, 64_000), Some(&sleep)), 1.0);
        assert_eq!(pointer.sleepiness(after(start, 900_000), Some(&sleep)), 1.0);
        assert_eq!(pointer.sleepiness(after(start, 900_000), None), 0.0);

        let woke = after(start, 900_000);
        assert!(pointer.touch(woke, Some(&sleep)), "it was asleep");
        assert_eq!(pointer.woke_at(), Some(woke));
        assert_eq!(pointer.sleepiness(woke, Some(&sleep)), 0.0);
        // A pointer that did not swing straightens over a moment rather than
        // jumping upright.
        assert_eq!(pointer.tilt_share(woke, Some(&sleep)), 1.0);
        let straightening = pointer.tilt_share(after(woke, 150), Some(&sleep));
        assert!(
            straightening > 0.0 && straightening < 1.0,
            "{straightening}"
        );
        assert_eq!(pointer.tilt_share(after(woke, 400), Some(&sleep)), 0.0);
        assert!(!pointer.moving(after(woke, 400), Some(&sleep)));
        assert!(!pointer.touch(after(woke, 30_000), Some(&sleep)));
        assert_eq!(
            pointer.falls_asleep_at(Some(&sleep)),
            Some(after(woke, 90_000))
        );
    }

    #[test]
    fn zzz_rise_from_a_sleeping_pointer_and_vanish_when_it_wakes() {
        let start = crate::clock::behaviour();
        let sleep = sleep();
        let mut pointer = PointerSleep::default();
        pointer.start(start);
        let hotspot = [400.0, 300.0];
        let drawn = |pointer: &PointerSleep, at: Instant, sleep: &CursorSleep| {
            let mut particles = Vec::new();
            pointer.particles(at, Some(sleep), hotspot, &mut particles);
            particles
        };
        assert!(
            drawn(&pointer, after(start, 61_000), &sleep).is_empty(),
            "not yet"
        );
        let first = drawn(&pointer, after(start, 62_500), &sleep);
        assert!(!first.is_empty(), "the first Z has risen");
        assert!(first
            .iter()
            .all(|particle| particle.sprite == ParticleSprite::Zed
                && particle.layer == ParticleLayer::Front));
        let later = drawn(&pointer, after(start, 63_500), &sleep);
        assert!(later.last().unwrap().centre[1] < first.last().unwrap().centre[1]);
        assert!(later.last().unwrap().size > first.last().unwrap().size);
        assert!(later
            .iter()
            .all(|particle| particle.centre[1] < hotspot[1] * UNIT));
        // A long sleep keeps only the few that are still floating.
        let deep = drawn(&pointer, after(start, 3_600_000), &sleep);
        assert!(
            !deep.is_empty() && deep.len() <= 2 * (ZZZ_LIFE / ZZZ_INTERVAL).ceil() as usize + 2
        );
        assert!(drawn(
            &pointer,
            after(start, 3_600_000),
            &CursorSleep {
                zzz: false,
                ..sleep
            }
        )
        .is_empty());
        pointer.touch(after(start, 3_600_000), Some(&sleep));
        assert!(drawn(&pointer, after(start, 3_600_000), &sleep).is_empty());
    }

    fn dizzy(id: u64) -> CursorDizzy {
        CursorDizzy {
            id,
            duration_ms: 2_500,
            stars: 3,
            star_rgba: [255, 214, 64, 255],
        }
    }

    #[test]
    fn a_dizzy_spell_runs_once_from_when_it_is_first_seen() {
        let start = crate::clock::behaviour();
        let mut pointer = PointerDizzy::default();
        assert_eq!(
            pointer.dizziness(start, Some(&dizzy(1))),
            0.0,
            "not adopted"
        );
        pointer.adopt(Some(&dizzy(1)), start);
        assert_eq!(pointer.started_at(), Some(start));
        assert_eq!(pointer.dizziness(start, Some(&dizzy(1))), 0.0);
        assert_eq!(pointer.dizziness(after(start, 1_000), Some(&dizzy(1))), 1.0);
        let fading = pointer.dizziness(after(start, 2_200), Some(&dizzy(1)));
        assert!(fading > 0.0 && fading < 1.0, "{fading}");
        assert!(pointer.moving(after(start, 2_200), Some(&dizzy(1))));
        assert_eq!(pointer.dizziness(after(start, 2_500), Some(&dizzy(1))), 0.0);
        assert!(!pointer.moving(after(start, 2_500), Some(&dizzy(1))));
        pointer.adopt(Some(&dizzy(1)), after(start, 5_000));
        assert_eq!(pointer.started_at(), Some(start));
        pointer.adopt(Some(&dizzy(2)), after(start, 5_000));
        assert_eq!(
            pointer.dizziness(after(start, 6_000), Some(&dizzy(2))),
            1.0,
            "a new spell plays"
        );
        // A state naming no spell leaves none playing, and naming the same
        // one again goes on with it rather than starting it over.
        pointer.adopt(None, after(start, 6_000));
        assert_eq!(pointer.dizziness(after(start, 6_000), None), 0.0);
        assert!(!pointer.adopt(Some(&dizzy(2)), after(start, 7_400)));
        assert_eq!(pointer.dizziness(after(start, 7_500), Some(&dizzy(2))), 0.0);
    }

    #[test]
    fn stars_circle_the_tip_of_a_dizzy_pointer() {
        let start = crate::clock::behaviour();
        let mut pointer = PointerDizzy::default();
        pointer.adopt(Some(&dizzy(7)), start);
        let hotspot = [400.0, 300.0];
        let drawn = |at: Instant| {
            let mut particles = Vec::new();
            pointer.particles(at, Some(&dizzy(7)), hotspot, &mut particles);
            particles
        };
        let now = drawn(after(start, 1_000));
        // Three stars, each with its dark rim.
        assert_eq!(now.len(), 6);
        assert!(now
            .iter()
            .all(|particle| particle.sprite == ParticleSprite::Star
                && particle.layer == ParticleLayer::Front));
        for star in &now {
            let [x, y] = [star.centre[0] / UNIT, star.centre[1] / UNIT];
            assert!((x - hotspot[0]).abs() <= STAR_ROUND[0] + 0.01, "{x}");
            assert!(y < hotspot[1] + 2.0 && y > hotspot[1] - 10.0, "{y}");
        }
        let later = drawn(after(start, 1_100));
        assert_ne!(now[0].centre, later[0].centre, "they go round");
        assert!(drawn(after(start, 2_600)).is_empty());
    }

    fn comet(sparks: u32) -> CursorComet {
        CursorComet {
            tail_ms: 220,
            sparks,
            cool_fire: [[255, 214, 140, 255], [255, 132, 40, 230], [196, 48, 12, 0]],
            hot_fire: [[255, 255, 236, 255], [255, 214, 96, 245], [255, 120, 30, 0]],
        }
    }

    /// The pointer carried along a line at `speed` logical pixels a second,
    /// noted every 8 ms for `millis`, from `from`: where it ends up.
    fn carry(
        tail: &mut CometTail,
        comet: &CursorComet,
        start: Instant,
        from: [f64; 2],
        speed: f64,
        millis: u64,
    ) -> [f64; 2] {
        let mut at = from;
        for step in 0..=millis / 8 {
            at = [from[0] + speed * (step * 8) as f64 / 1000.0, from[1]];
            tail.note(after(start, step * 8), at, Some(comet));
        }
        at
    }

    fn reach(particles: &[Particle], hotspot: [f64; 2]) -> f64 {
        particles
            .iter()
            .filter(|particle| particle.sprite == ParticleSprite::Dot)
            .map(|particle| {
                (particle.centre[0] / UNIT - hotspot[0])
                    .hypot(particle.centre[1] / UNIT - hotspot[1])
            })
            .fold(0.0, f64::max)
    }

    #[test]
    fn slow_motion_leaves_no_tail() {
        let start = crate::clock::behaviour();
        let comet = comet(10);
        let mut tail = CometTail::default();
        let end = carry(&mut tail, &comet, start, [100.0, 300.0], 300.0, 400);
        let mut drawn = Vec::new();
        tail.particles(after(start, 400), Some(&comet), end, &mut drawn);
        assert!(drawn.is_empty());
        assert!(!tail.moving(after(start, 400), Some(&comet)));
        assert!(tail.sparks(after(start, 400)).is_empty());
    }

    #[test]
    fn fast_motion_leaves_a_tail_longer_the_faster_and_throws_sparks() {
        let start = crate::clock::behaviour();
        let comet = comet(10);
        let mut fast = CometTail::default();
        let end = carry(&mut fast, &comet, start, [100.0, 300.0], 3_000.0, 200);
        let at = after(start, 200);
        assert!(fast.moving(at, Some(&comet)));
        let mut drawn = Vec::new();
        fast.particles(at, Some(&comet), end, &mut drawn);
        assert!(drawn
            .iter()
            .all(|particle| particle.layer == ParticleLayer::Front));
        assert!(
            drawn
                .iter()
                .filter(|particle| particle.sprite == ParticleSprite::Dot)
                .all(|particle| particle.centre[0] / UNIT <= end[0] + 4.0),
            "the tail streams behind the tip, never ahead of it"
        );
        let sparks = fast.sparks(at);
        assert!(!sparks.is_empty(), "sparks fly from a fast pointer");
        assert!(sparks.len() <= MAX_COMET_SPARKS);
        assert!(drawn
            .iter()
            .any(|particle| particle.sprite == ParticleSprite::Spark));

        let mut quick = CometTail::default();
        let quick_end = carry(&mut quick, &comet, start, [100.0, 300.0], 1_200.0, 200);
        let mut quick_drawn = Vec::new();
        quick.particles(at, Some(&comet), quick_end, &mut quick_drawn);
        assert!(
            reach(&drawn, end) > reach(&quick_drawn, quick_end) * 1.5,
            "{} against {}",
            reach(&drawn, end),
            reach(&quick_drawn, quick_end)
        );

        let gone = after(start, 200 + 220 + 600);
        assert!(!fast.moving(gone, Some(&comet)));
        let mut later = Vec::new();
        fast.particles(gone, Some(&comet), end, &mut later);
        assert!(later.is_empty());
        assert!(fast.sparks(gone).is_empty());

        let mut sparkless = CometTail::default();
        carry(
            &mut sparkless,
            &self::comet(0),
            start,
            [100.0, 300.0],
            3_000.0,
            200,
        );
        assert!(sparkless.sparks(at).is_empty());
    }

    #[test]
    fn a_jump_draws_no_tail_across_the_gap() {
        let start = crate::clock::behaviour();
        let comet = comet(0);
        let mut tail = CometTail::default();
        tail.note(start, [100.0, 300.0], Some(&comet));
        tail.note(after(start, 8), [1_500.0, 300.0], Some(&comet));
        let mut drawn = Vec::new();
        tail.particles(after(start, 8), Some(&comet), [1_500.0, 300.0], &mut drawn);
        assert!(drawn.is_empty());
        assert!(!tail.note(after(start, 16), [1_510.0, 300.0], None));
    }

    #[test]
    fn a_point_of_the_drawing_turns_about_the_hotspot() {
        let quarter = tilted([10, 0], std::f64::consts::FRAC_PI_2);
        assert!(quarter[0].abs() < 1e-9 && (quarter[1] - 10.0).abs() < 1e-9);
        assert_eq!(tilted([0, 0], 1.0), [0.0, 0.0]);
    }
}
