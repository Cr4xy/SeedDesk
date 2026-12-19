//! How the Keimling behaves: where it is, what it is doing and how it looks
//! at a moment.
//!
//! It follows the pointer with simple physics — it speeds up, runs, slows to
//! arrive beside the pointer and faces the way it runs — and lives a small
//! life of its own around it: it is glad to arrive, looks curiously at the
//! pointer, breathes and blinks while it waits, hops up onto the pointer's
//! shoulder when the pointer has rested a while, and gets sleepy and curls
//! up when nothing happens for long. Leaving the pointer depends on how the
//! pointer moves: a pointer carried slowly is ridden for as long as it stays
//! slow; one that moves a little faster is hopped down from cleanly; one
//! flicked away suddenly leaves it hanging in the air, and it tumbles down
//! head first, sees stars, gets up, shakes itself, looks cross and runs
//! after it.
//!
//! When the pointer falls asleep it goes to bed beside it: sitting on the
//! pointer it slides down off it, is glad for a moment, and lies down next
//! to the hanging pointer; anywhere else it walks over and lies down there.
//! It sleeps until the pointer moves again, then wakes with a start and
//! runs after it.
//!
//! Time advances in fixed steps on the clock the frames are drawn for, so
//! the same pointer path at the same moments always plays the same way,
//! whatever the frames' rate; the blinks and idle fancies come from a fixed
//! seed, never from the wall clock.

use super::art::{Arms, Eyes, Leaves, Legs, Look, Mark, Mouth};
use crate::model::{Point, Rect};
use std::f64::consts::PI;
use std::time::{Duration, Instant};

/// One step of the simulation, in seconds.
const STEP: f64 = 1.0 / 480.0;
/// The most time one frame catches up on.
const MOST_CATCH_UP: f64 = 0.1;
/// A pointer moved further than this between two frames was put there, and
/// the creature is put beside it rather than running all the way.
const TELEPORT_PIXELS: f64 = 600.0;
/// How quickly the measured hand speed follows the pointer, in seconds.
const HAND_SMOOTHING: f64 = 0.03;
/// The pointer speed, in logical pixels per second, at which a creature on
/// it is flicked off rather than stepping down.
pub const FLICK_SPEED: f64 = 600.0;
/// Below this speed a sitting creature rides along for as long as the pointer
/// keeps to it; above it, it steps down. Careful, slow work with the pointer
/// stays below it.
pub const RIDE_SPEED: f64 = 200.0;
/// Over how long, in seconds, the speed a sitting creature rides at is
/// measured: one quick jerk of the hand does not unseat it, a moment of
/// faster motion does.
const RIDE_WINDOW: f64 = 0.2;
const SLIDE_SECONDS: f64 = 0.6;
const GLAD_SECONDS: f64 = 0.9;
const LIE_DOWN_SECONDS: f64 = 0.6;
/// How far right of the hanging pointer the creature lies, from its feet,
/// in its own pixels: its head and leaves reach back towards the pointer.
const BEDSIDE_GAP: f64 = 23.0;
/// How long the pointer must rest before the creature hops onto it.
const SIT_AFTER: f64 = 4.0;
/// How long the pointer must rest before the creature dozes off on its own.
pub const DOZE_AFTER: f64 = 180.0;
/// How often a calm creature's drawing moves on: breathing, blinking and
/// rising sleep letters need no more, and a resting pointer with a
/// companion then costs a frame now and then rather than one every refresh.
pub const CALM_STEPS_PER_SECOND: f64 = 15.0;
const RUN_SPEED: f64 = 330.0;
const ACCELERATION: f64 = 2600.0;
const GRAVITY: f64 = 1500.0;

#[derive(Clone, Copy, Debug)]
pub struct Surroundings<'a> {
    /// Where the pointer's hotspot is, in logical desktop pixels.
    pub pointer: Point,
    /// Where on the pointer's drawing it may sit, in logical pixels from the
    /// hotspot as the drawing stands now; none when the pointer has no
    /// shoulder to sit on.
    pub seat: Option<[f64; 2]>,
    /// The creature's size, as a share of its designed size.
    pub size: f64,
    /// The display holding the pointer, which the creature stays on.
    pub display: Option<Rect>,
    /// How far the pointer has fallen asleep, from 0 (awake) to 1.
    pub pointer_sleep: f64,
    /// The right and bottom of the pointer's drawing once it hangs asleep,
    /// in logical pixels from the hotspot: the creature lies down just right
    /// of it. None when the pointer has no drawing to lie beside.
    pub bedside: Option<[f64; 2]>,
    pub dizzy: bool,
    /// Comet sparks it may pounce on, in logical desktop pixels.
    pub sparks: &'a [[f64; 2]],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Idle,
    Chase,
    Arrive,
    Curious,
    Sleepy,
    Asleep,
    Startle,
    Dizzy,
    Pounce,
    Catch,
    Hop,
    Land,
    Sit,
    HopOff,
    HopLand,
    Fall,
    Crash,
    Slide,
    Glad,
    LieDown,
    Snooze,
}

/// A small picture drawn with the creature, in logical desktop pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Decoration {
    /// A sleep letter, 0 smallest to 2 largest.
    Sleep(u8, [f64; 2]),
    Star([f64; 2]),
    Spark([f64; 2]),
    Dot([f64; 2]),
    /// A dust puff of a radius, faded to an alpha.
    Dust([f64; 2], f64, u8),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Appearance {
    pub look: Look,
    /// Seen from the side, crouching on the pointer.
    pub side: bool,
    pub mirror: bool,
    /// Its feet (or, from the side, its bottom), in logical desktop pixels.
    pub at: [f64; 2],
    pub decorations: Vec<Decoration>,
}

#[derive(Clone, Debug)]
pub struct CompanionMotion {
    clock: Option<Instant>,
    residual: f64,
    /// Seconds simulated since the creature appeared.
    time: f64,
    at: [f64; 2],
    velocity: [f64; 2],
    hand: [f64; 2],
    hand_velocity: [f64; 2],
    /// How long the pointer has not moved, in seconds.
    still: f64,
    mode: Mode,
    since: f64,
    chase_began: f64,
    facing_left: bool,
    next_blink: f64,
    next_fancy: f64,
    fancy: u8,
    fancy_until: f64,
    /// Whether the pointer is asleep, or has rested long enough to doze.
    drowsy: bool,
    seed: u64,
    /// Where a hop or a fall set off from and where it lands.
    from: [f64; 2],
    to: [f64; 2],
    /// The way the pointer was flicked, 1 rightwards or -1.
    flung: f64,
    ride_lean: f64,
    ride_speed: f64,
    /// The spark it is pouncing on.
    prey: Option<[f64; 2]>,
    landed: bool,
    size: f64,
}

impl Default for CompanionMotion {
    fn default() -> Self {
        Self {
            clock: None,
            residual: 0.0,
            time: 0.0,
            at: [0.0; 2],
            velocity: [0.0; 2],
            hand: [0.0; 2],
            hand_velocity: [0.0; 2],
            still: 0.0,
            mode: Mode::Idle,
            since: 0.0,
            chase_began: 0.0,
            facing_left: false,
            next_blink: 1.7,
            next_fancy: 7.0,
            fancy: 0,
            fancy_until: 0.0,
            drowsy: false,
            seed: 0x5eed_de5c,
            from: [0.0; 2],
            to: [0.0; 2],
            flung: 1.0,
            ride_lean: 0.0,
            ride_speed: 0.0,
            prey: None,
            landed: false,
            size: 1.0,
        }
    }
}

/// Epsilon prevents fixed-step float accumulation from falling just short of a step boundary.
fn calm_step(time: f64) -> f64 {
    (time * CALM_STEPS_PER_SECOND + 1e-6).floor()
}

fn smooth(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn length(v: [f64; 2]) -> f64 {
    v[0].hypot(v[1])
}

fn tenths(value: f64) -> i32 {
    (value * 10.0).round() as i32
}

fn thousandths(value: f64) -> i32 {
    // Hundredths are fine enough to see and coarse enough to keep.
    ((value * 100.0).round() * 10.0) as i32
}

/// A turn in degrees, kept to whole degrees.
fn degrees(value: f64) -> i32 {
    value.round() as i32 * 10
}

impl CompanionMotion {
    #[must_use]
    pub fn present(&self) -> bool {
        self.clock.is_some()
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    #[must_use]
    pub fn sitting(&self) -> bool {
        matches!(self.mode, Mode::Land | Mode::Sit)
    }

    /// Whether it has just landed on the pointer since this was last asked,
    /// which nods a swinging pointer under its weight.
    pub fn take_landing(&mut self) -> bool {
        std::mem::take(&mut self.landed)
    }

    /// Whether its drawing changes at every refresh now, rather than only at
    /// its calm steps.
    #[must_use]
    pub fn moving(&self) -> bool {
        self.present()
            && !matches!(
                self.mode,
                Mode::Idle | Mode::Sleepy | Mode::Asleep | Mode::Sit | Mode::Curious | Mode::Snooze
            )
    }

    #[must_use]
    pub fn next_calm_step(&self) -> Option<Instant> {
        let clock = self.clock?;
        let next = (calm_step(self.time) + 1.0) / CALM_STEPS_PER_SECOND;
        Some(clock + Duration::from_secs_f64((next - self.time).max(0.0)))
    }

    /// Brings the creature to the moment `at`, the pointer carried in a
    /// straight line from where it last was to where `around` says.
    pub fn advance(&mut self, around: &Surroundings<'_>, at: Instant) {
        let pointer = [around.pointer.x, around.pointer.y];
        self.size = around.size;
        let Some(clock) = self.clock else {
            self.clock = Some(at);
            self.hand = pointer;
            self.at = self.target(around, pointer);
            return;
        };
        let elapsed = at.saturating_duration_since(clock).as_secs_f64();
        self.clock = Some(at);
        if length([pointer[0] - self.hand[0], pointer[1] - self.hand[1]]) > TELEPORT_PIXELS {
            self.hand = pointer;
            self.hand_velocity = [0.0; 2];
            self.at = self.target(around, pointer);
            self.velocity = [0.0; 2];
            self.set(Mode::Idle);
            return;
        }
        let elapsed = elapsed.min(MOST_CATCH_UP) + self.residual;
        let steps = (elapsed / STEP).floor();
        self.residual = elapsed - steps * STEP;
        let start = self.hand;
        let steps = steps as u32;
        for index in 1..=steps {
            let share = f64::from(index) / f64::from(steps);
            let hand = [
                start[0] + (pointer[0] - start[0]) * share,
                start[1] + (pointer[1] - start[1]) * share,
            ];
            self.step(around, hand);
        }
    }

    fn set(&mut self, mode: Mode) {
        if self.mode != mode {
            if mode == Mode::Chase {
                self.chase_began = self.time;
            }
            self.mode = mode;
            self.since = self.time;
        }
    }

    fn random(&mut self) -> f64 {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 7;
        self.seed ^= self.seed << 17;
        (self.seed % 10_000) as f64 / 10_000.0
    }

    /// Stands down-left of the tip, right if already on that side, or just right of the hanging
    /// pointer when falling asleep; clamped to the pointer's display.
    fn target(&self, around: &Surroundings<'_>, hand: [f64; 2]) -> [f64; 2] {
        let size = around.size;
        let mut target = if let Some(bed) = bedtime(around) {
            [hand[0] + bed[0] + BEDSIDE_GAP * size, hand[1] + bed[1]]
        } else if self.at[0] < hand[0] + 6.0 * size {
            [hand[0] - 17.0 * size, hand[1] + 34.0 * size]
        } else {
            [hand[0] + 31.0 * size, hand[1] + 34.0 * size]
        };
        if let Some(display) = around.display {
            let (left, top) = (f64::from(display.x), f64::from(display.y));
            let (right, bottom) = (
                left + f64::from(display.width),
                top + f64::from(display.height),
            );
            target[0] = target[0].clamp(left + 16.0 * size, (right - 16.0 * size).max(left));
            target[1] = target[1].clamp(top + 32.0 * size, (bottom - 2.0).max(top));
        }
        target
    }

    /// Runs towards `target`, speeding up and slowing to arrive; answers how
    /// far it still is.
    fn run(&mut self, target: [f64; 2]) -> f64 {
        let delta = [target[0] - self.at[0], target[1] - self.at[1]];
        let distance = length(delta);
        let speed = (distance * 5.0).min(RUN_SPEED * self.size);
        let wanted = if distance > 0.01 {
            [delta[0] / distance * speed, delta[1] / distance * speed]
        } else {
            [0.0; 2]
        };
        let mut change = [wanted[0] - self.velocity[0], wanted[1] - self.velocity[1]];
        let most = ACCELERATION * self.size * STEP;
        let amount = length(change);
        if amount > most {
            change = [change[0] / amount * most, change[1] / amount * most];
        }
        self.velocity[0] += change[0];
        self.velocity[1] += change[1];
        self.at[0] += self.velocity[0] * STEP;
        self.at[1] += self.velocity[1] * STEP;
        if self.velocity[0].abs() > 15.0 {
            self.facing_left = self.velocity[0] < 0.0;
        }
        distance
    }

    fn step(&mut self, around: &Surroundings<'_>, hand: [f64; 2]) {
        let moved = [hand[0] - self.hand[0], hand[1] - self.hand[1]];
        let instant = [moved[0] / STEP, moved[1] / STEP];
        let keep = (-STEP / HAND_SMOOTHING).exp();
        self.hand_velocity = [
            self.hand_velocity[0] * keep + instant[0] * (1.0 - keep),
            self.hand_velocity[1] * keep + instant[1] * (1.0 - keep),
        ];
        let travelled = length(moved);
        if travelled > 0.0 {
            self.still = 0.0;
        } else {
            self.still += STEP;
        }
        self.hand = hand;
        self.time += STEP;
        if self.time >= self.next_blink + 0.12 {
            self.next_blink = self.time + 2.6 + self.random() * 2.0;
        }
        let size = self.size;
        let speed = length(self.hand_velocity);
        let target = self.target(around, hand);
        let seat = around
            .seat
            .map(|seat| [hand[0] + seat[0], hand[1] + seat[1]]);
        let drowsy = around.pointer_sleep >= 1.0 || self.still >= DOZE_AFTER;
        self.drowsy = drowsy;
        let k = self.time - self.since;
        match self.mode {
            Mode::Idle | Mode::Curious | Mode::Arrive => {
                self.velocity = [0.0; 2];
                let away = length([target[0] - self.at[0], target[1] - self.at[1]]);
                if around.dizzy {
                    self.set(Mode::Dizzy);
                } else if let Some(spark) = self.spark_near(around) {
                    self.pounce(spark);
                } else if bedtime(around).is_some() {
                    if away > 6.0 * size {
                        self.set(Mode::Chase);
                    } else {
                        self.set(Mode::LieDown);
                    }
                } else if away > 12.0 * size && (self.mode == Mode::Idle || away > 40.0 * size) {
                    self.set(Mode::Chase);
                } else if drowsy {
                    self.set(Mode::Sleepy);
                } else if self.mode == Mode::Arrive && k > 0.9 {
                    self.set(Mode::Curious);
                } else if self.mode == Mode::Curious && k > 1.7 {
                    self.set(Mode::Idle);
                } else if self.mode == Mode::Idle && self.still >= SIT_AFTER && k > 1.0 {
                    if let Some(seat) = seat {
                        self.from = self.at;
                        self.to = seat;
                        self.set(Mode::Hop);
                    }
                }
            }
            Mode::Chase => {
                let distance = self.run(target);
                if around.dizzy {
                    self.set(Mode::Dizzy);
                } else if let Some(spark) = self.spark_near(around) {
                    self.pounce(spark);
                } else if distance < 6.0 * size && length(self.velocity) < 40.0 * size {
                    self.velocity = [0.0; 2];
                    if bedtime(around).is_some() {
                        self.set(Mode::LieDown);
                    } else if self.time - self.chase_began > 0.8 {
                        self.set(Mode::Arrive);
                    } else {
                        self.set(Mode::Idle);
                    }
                }
            }
            Mode::Sleepy => {
                if travelled > 0.0 && !drowsy {
                    self.set(Mode::Startle);
                } else if k > 1.8 {
                    self.set(Mode::Asleep);
                }
            }
            Mode::Asleep => {
                if travelled > 0.0 && around.pointer_sleep < 1.0 {
                    self.set(Mode::Startle);
                }
            }
            Mode::Startle => {
                if k > 0.45 {
                    self.set(Mode::Chase);
                }
            }
            Mode::Dizzy => {
                // It totters where it stands while the pointer is dizzy, and
                // a little after.
                if !around.dizzy && k > 1.2 {
                    self.set(Mode::Chase);
                }
            }
            Mode::Pounce => {
                let u = (k / 0.42).min(1.0);
                let height = 26.0 * size;
                self.at = [
                    self.from[0] + (self.to[0] - self.from[0]) * u,
                    self.from[1] + (self.to[1] - self.from[1]) * u - (PI * u).sin() * height,
                ];
                if u >= 1.0 {
                    self.velocity = [0.0; 2];
                    self.set(Mode::Catch);
                }
            }
            Mode::Catch => {
                if k > 0.7 {
                    self.set(Mode::Chase);
                }
            }
            Mode::Hop => {
                let Some(seat) = seat else {
                    self.set(Mode::Chase);
                    return;
                };
                self.to = seat;
                let u = (k / 0.45).min(1.0);
                self.at = [
                    self.from[0] + (seat[0] - self.from[0]) * u,
                    self.from[1] + (seat[1] - self.from[1]) * u - (PI * u).sin() * 22.0 * size,
                ];
                if u >= 1.0 {
                    self.landed = true;
                    self.ride_speed = 0.0;
                    self.set(Mode::Land);
                }
            }
            Mode::Land | Mode::Sit => {
                let Some(seat) = seat else {
                    self.step_down();
                    return;
                };
                self.at = seat;
                if around.pointer_sleep > 0.0 {
                    self.from = seat;
                    self.to = if bedtime(around).is_some() {
                        target
                    } else {
                        [seat[0] - 22.0 * size, seat[1] + 26.0 * size]
                    };
                    self.fancy = 0;
                    self.set(Mode::Slide);
                    return;
                }
                if self.mode == Mode::Land && k > 0.3 {
                    self.set(Mode::Sit);
                    self.next_fancy = self.time + 5.0 + self.random() * 4.0;
                }
                if speed > FLICK_SPEED {
                    self.flung = if self.hand_velocity[0] < 0.0 {
                        -1.0
                    } else {
                        1.0
                    };
                    self.from = seat;
                    self.set(Mode::Fall);
                    return;
                }
                self.ride_speed += (speed - self.ride_speed) * (1.0 - (-STEP / RIDE_WINDOW).exp());
                let lean = (-self.hand_velocity[0] * 0.02).clamp(-8.0, 8.0);
                self.ride_lean += (lean - self.ride_lean) * (1.0 - (-STEP / 0.08).exp());
                if self.ride_speed > RIDE_SPEED {
                    self.step_down();
                    return;
                }
                // Now and then it looks up at the tip, or kicks its feet.
                if self.time > self.next_fancy {
                    self.fancy = if self.random() < 0.5 { 1 } else { 2 };
                    self.fancy_until = self.time + 1.2 + self.random() * 0.6;
                    self.next_fancy = self.time + 6.0 + self.random() * 5.0;
                } else if self.fancy != 0 && self.time > self.fancy_until {
                    self.fancy = 0;
                }
            }
            Mode::HopOff => {
                let u = (k / 0.5).min(1.0);
                self.at = [
                    self.from[0] + (self.to[0] - self.from[0]) * u,
                    self.from[1] + (self.to[1] - self.from[1]) * u - (PI * u).sin() * 14.0 * size,
                ];
                if u >= 1.0 {
                    self.set(Mode::HopLand);
                }
            }
            Mode::HopLand => {
                if k > 0.2 {
                    self.set(Mode::Chase);
                }
            }
            Mode::Fall => {
                let ground = self.from[1] + 38.0 * size;
                if k < 0.2 {
                    // A cartoon moment: the seat is gone and it has not
                    // noticed yet.
                    self.at = self.from;
                } else {
                    let falling = k - 0.2;
                    let y = self.from[1] + 0.5 * GRAVITY * size * falling * falling;
                    self.at[0] = self.from[0] - self.flung * 50.0 * size * falling;
                    if y >= ground {
                        self.at[1] = ground;
                        self.to = self.at;
                        self.set(Mode::Crash);
                    } else {
                        self.at[1] = y;
                    }
                }
            }
            Mode::Crash => {
                if k > 2.4 {
                    self.set(Mode::Chase);
                }
            }
            Mode::Slide => {
                let u = (k / SLIDE_SECONDS).min(1.0);
                self.at = [
                    self.from[0] + (self.to[0] - self.from[0]) * smooth(u),
                    self.from[1] + (self.to[1] - self.from[1]) * u * u,
                ];
                self.facing_left = false;
                if u >= 1.0 {
                    self.set(Mode::Glad);
                }
            }
            Mode::Glad => {
                if around.pointer_sleep <= 0.0 {
                    self.set(Mode::Chase);
                } else if k > GLAD_SECONDS {
                    self.set(if bedtime(around).is_some() {
                        Mode::Chase
                    } else {
                        Mode::LieDown
                    });
                }
            }
            Mode::LieDown | Mode::Snooze => {
                if self.mode == Mode::LieDown && bedtime(around).is_some() {
                    let settle = 1.0 - (-STEP / 0.12).exp();
                    self.at[0] += (target[0] - self.at[0]) * settle;
                    self.at[1] += (target[1] - self.at[1]) * settle;
                }
                if around.pointer_sleep <= 0.0 {
                    self.set(Mode::Startle);
                } else if self.mode == Mode::LieDown && k > LIE_DOWN_SECONDS {
                    self.set(Mode::Snooze);
                }
            }
        }
    }

    fn step_down(&mut self) {
        self.from = self.at;
        self.to = [self.at[0] - 22.0 * self.size, self.at[1] + 26.0 * self.size];
        self.facing_left = true;
        self.set(Mode::HopOff);
    }

    #[must_use]
    pub fn in_bed(&self) -> bool {
        matches!(self.mode, Mode::LieDown | Mode::Snooze)
    }

    fn spark_near(&self, around: &Surroundings<'_>) -> Option<[f64; 2]> {
        let reach = 95.0 * self.size;
        around.sparks.iter().copied().find(|spark| {
            length([
                spark[0] - self.at[0],
                spark[1] - (self.at[1] - 14.0 * self.size),
            ]) < reach
        })
    }

    fn pounce(&mut self, spark: [f64; 2]) {
        self.from = self.at;
        self.to = [spark[0], spark[1] + 14.0 * self.size];
        self.facing_left = spark[0] < self.at[0];
        self.prey = Some(spark);
        self.set(Mode::Pounce);
    }

    fn blinking(&self) -> bool {
        self.time >= self.next_blink - 0.12 && self.time < self.next_blink
    }

    #[must_use]
    pub fn appearance(&self) -> Option<Appearance> {
        self.present().then(|| self.draw())
    }

    fn draw(&self) -> Appearance {
        let calm = !self.moving();
        let time = if calm {
            calm_step(self.time) / CALM_STEPS_PER_SECOND
        } else {
            self.time
        };
        let k = time - self.since;
        let size = self.size;
        let breath = (2.0 * PI * time / 2.3).sin();
        let blink = self.blinking();
        let mut decorations = Vec::new();
        let mut mirror = false;
        let mut side = false;
        let mut at = self.at;
        let look = match self.mode {
            Mode::Idle => Look {
                scale_y: thousandths(1.0 + 0.02 * breath),
                scale_x: thousandths(1.0 - 0.01 * breath),
                eyes: if blink { Eyes::Closed } else { Eyes::Neutral },
                ..Look::neutral()
            },
            Mode::Chase => {
                mirror = self.facing_left;
                let speed = length(self.velocity);
                if speed > 45.0 * size {
                    let phase = (time * 6.0).fract();
                    Look {
                        legs: if phase < 0.5 { Legs::Run } else { Legs::Run2 },
                        shift: [0, tenths(-(2.0 * PI * phase).sin().abs() * 2.0 - 1.0)],
                        mark: if speed > 150.0 * size {
                            Mark::Dust
                        } else {
                            Mark::None
                        },
                        ..Look::chase()
                    }
                } else {
                    Look {
                        eyes: if blink { Eyes::Closed } else { Eyes::Neutral },
                        ..Look::neutral()
                    }
                }
            }
            Mode::Arrive | Mode::Catch => Look {
                shift: [0, tenths(-(PI * k / 0.3).sin().abs() * 4.0)],
                ..Look::happy()
            },
            Mode::Curious => {
                mirror = self.hand[0] < self.at[0];
                Look {
                    eyes: if blink { Eyes::Closed } else { Eyes::Big },
                    ..Look::curious()
                }
            }
            Mode::Sleepy => Look {
                mouth: if (0.4..1.4).contains(&k) {
                    Mouth::Yawn
                } else {
                    Mouth::Sleep
                },
                scale_y: thousandths(0.9 + 0.02 * breath),
                ..Look::sleepy()
            },
            Mode::Asleep => {
                let slow = (2.0 * PI * time / 3.2).sin();
                rising_letters(
                    &mut decorations,
                    [at[0] + 4.0 * size, at[1] - 20.0 * size],
                    time,
                    size,
                );
                Look {
                    scale_y: thousandths(0.70 + 0.03 * slow),
                    scale_x: thousandths(1.22 - 0.02 * slow),
                    ..Look::asleep()
                }
            }
            Mode::Startle => Look {
                eyes: Eyes::Big,
                mouth: Mouth::O,
                turn: 0,
                mark: Mark::None,
                shift: [0, tenths(-(PI * k.min(0.4) / 0.4).sin() * 5.0)],
                ..Look::curious()
            },
            Mode::Dizzy => {
                let wobble = (2.0 * PI * 1.3 * k).sin();
                circling_stars(&mut decorations, [at[0], at[1] - 30.0 * size], time, size);
                Look {
                    turn: degrees(-6.0 + 14.0 * wobble),
                    shift: [tenths(2.0 * wobble), 0],
                    ..Look::dizzy()
                }
            }
            Mode::Pounce => {
                mirror = self.facing_left;
                if let Some(prey) = self.prey {
                    decorations.push(Decoration::Spark(prey));
                }
                Look::pounce()
            }
            Mode::Hop => Look::hop(),
            Mode::Land => {
                side = true;
                Look::sit_land()
            }
            Mode::Sit => {
                side = true;
                let lean = degrees(self.ride_lean);
                let dozing = self.drowsy;
                let base = if dozing {
                    rising_letters(
                        &mut decorations,
                        [at[0] + 6.0 * size, at[1] - 24.0 * size],
                        time,
                        size,
                    );
                    Look::sit_doze()
                } else {
                    match self.fancy {
                        1 => Look::sit_look(),
                        2 => Look::sit_swing(),
                        _ => Look {
                            eyes: if blink { Eyes::Closed } else { Eyes::Neutral },
                            ..Look::sit()
                        },
                    }
                };
                Look {
                    turn: base.turn + lean,
                    scale_y: base.scale_y + thousandths(0.015 * breath),
                    ..base
                }
            }
            Mode::HopOff => {
                mirror = true;
                Look {
                    turn: -100,
                    ..Look::hop()
                }
            }
            Mode::HopLand => {
                let squash = (PI * (k / 0.2).min(1.0)).sin();
                Look {
                    scale_x: thousandths(1.0 + 0.14 * squash),
                    scale_y: thousandths(1.0 - 0.16 * squash),
                    eyes: Eyes::Happy,
                    mouth: Mouth::Open,
                    arms: if k < 0.1 { Arms::Up } else { Arms::Down },
                    ..Look::neutral()
                }
            }
            Mode::Fall => {
                mirror = self.flung < 0.0;
                let tumble = if k < 0.2 {
                    0.0
                } else {
                    // Fast enough that ten-degree steps read as one tumble.
                    (-230.0 * ((k - 0.2) / 0.27).min(1.0) / 10.0).round() * 10.0
                };
                Look {
                    eyes: Eyes::Big,
                    mouth: Mouth::O,
                    arms: Arms::Up,
                    legs: Legs::Air,
                    leaves: if k < 0.2 {
                        Leaves::Perky
                    } else {
                        Leaves::Stream
                    },
                    turn: degrees(tumble),
                    pivot: [0, -100],
                    ..Look::neutral()
                }
            }
            Mode::Crash => {
                mirror = self.flung < 0.0;
                self.crash_look(k, &mut decorations, time)
            }
            Mode::Slide => Look {
                turn: -120,
                leaves: Leaves::Stream,
                legs: Legs::Air,
                ..Look::happy()
            },
            Mode::Glad => Look {
                shift: [0, tenths(-(PI * k / 0.3).sin().abs() * 4.0)],
                ..Look::happy()
            },
            Mode::LieDown => {
                let u = smooth(k / LIE_DOWN_SECONDS);
                let lying = Look::lie();
                Look {
                    turn: degrees(f64::from(lying.turn) / 10.0 * u),
                    shift: [0, tenths(f64::from(lying.shift[1]) / 10.0 * u)],
                    eyes: if u < 0.6 { Eyes::Sleepy } else { Eyes::Closed },
                    mouth: if u < 0.6 { Mouth::Yawn } else { Mouth::Sleep },
                    ..lying
                }
            }
            Mode::Snooze => {
                let slow = (2.0 * PI * time / 3.2).sin();
                // Its head lies towards the pointer, so its letters rise
                // from there.
                rising_letters(
                    &mut decorations,
                    [at[0] - 22.0 * size, at[1] - 16.0 * size],
                    time,
                    size,
                );
                Look {
                    scale_x: thousandths(1.0 + 0.03 * slow),
                    ..Look::lie()
                }
            }
        };
        if side {
            at = self.at;
        }
        Appearance {
            look,
            side,
            mirror,
            at,
            decorations,
        }
    }

    fn crash_look(&self, k: f64, decorations: &mut Vec<Decoration>, time: f64) -> Look {
        let size = self.size;
        let base = Look {
            pivot: [0, -100],
            legs: Legs::Air,
            arms: Arms::Out,
            leaves: Leaves::Fold,
            ..Look::neutral()
        };
        let landed = self.to;
        if k < 0.5 {
            let spread = k / 0.5;
            let alpha = (200.0 * (1.0 - spread)) as u8;
            for side in [-1.0, 1.0] {
                for puff in 0..2 {
                    let puff = f64::from(puff);
                    decorations.push(Decoration::Dust(
                        [
                            landed[0] + side * (8.0 + 16.0 * spread + puff * 5.0) * size,
                            landed[1] - (2.0 + 5.0 * spread + puff * 2.0) * size,
                        ],
                        (2.6 * (1.0 - spread) + 0.8) * size,
                        alpha,
                    ));
                }
            }
        }
        if (0.12..1.3).contains(&k) {
            circling_stars(
                decorations,
                [landed[0] - 4.0 * size, landed[1] - 18.0 * size],
                time,
                size,
            );
        }
        if k < 0.12 {
            let squash = (PI * k / 0.12).sin();
            Look {
                turn: -1800,
                scale_y: thousandths(1.0 - 0.28 * squash),
                scale_x: thousandths(1.0 + 0.2 * squash),
                eyes: Eyes::Wince,
                mouth: Mouth::Wavy,
                ..base
            }
        } else if k < 0.45 {
            let u = smooth((k - 0.12) / 0.33);
            Look {
                turn: degrees(-180.0 + 85.0 * u),
                eyes: Eyes::Wince,
                mouth: Mouth::Wavy,
                ..base
            }
        } else if k < 1.15 {
            Look {
                turn: -950,
                eyes: Eyes::Spiral,
                mouth: Mouth::Wavy,
                arms: Arms::Tuck,
                ..base
            }
        } else if k < 1.4 {
            let u = smooth((k - 1.15) / 0.25);
            Look {
                turn: degrees(-95.0 * (1.0 - u)),
                eyes: Eyes::Sleepy,
                mouth: Mouth::Wavy,
                legs: Legs::Stand,
                arms: Arms::Down,
                leaves: Leaves::Wilt,
                ..base
            }
        } else if k < 2.0 {
            let wobble = (2.0 * PI * 6.0 * (k - 1.4)).sin() * (1.0 - (k - 1.4) / 0.6);
            Look {
                turn: degrees(12.0 * wobble),
                eyes: Eyes::Closed,
                mouth: Mouth::Wavy,
                legs: Legs::Stand,
                arms: Arms::Out,
                leaves: if wobble > 0.0 {
                    Leaves::Flop
                } else {
                    Leaves::Wilt
                },
                ..base
            }
        } else {
            Look {
                eyes: Eyes::Determined,
                mouth: Mouth::Sleep,
                legs: Legs::Stand,
                arms: Arms::Down,
                leaves: Leaves::Normal,
                ..base
            }
        }
    }
}

fn bedtime(around: &Surroundings<'_>) -> Option<[f64; 2]> {
    around.bedside.filter(|_| around.pointer_sleep > 0.0)
}

fn rising_letters(decorations: &mut Vec<Decoration>, from: [f64; 2], time: f64, size: f64) {
    for index in 0..3 {
        let u = (time * 0.45 + f64::from(index) / 3.0).fract();
        decorations.push(Decoration::Sleep(
            (u * 3.0).min(2.0) as u8,
            [
                from[0] + (4.0 + u * 14.0 + 2.0 * (u * 6.0).sin()) * size,
                from[1] - u * 34.0 * size,
            ],
        ));
    }
}

fn circling_stars(decorations: &mut Vec<Decoration>, centre: [f64; 2], time: f64, size: f64) {
    for index in 0..3 {
        let angle = time * 5.0 + f64::from(index) * 2.0 * PI / 3.0;
        decorations.push(Decoration::Star([
            centre[0] + 10.0 * size * angle.cos(),
            centre[1] + 3.0 * size * angle.sin(),
        ]));
    }
}

#[cfg(test)]
#[path = "behaviour_tests.rs"]
mod tests;
