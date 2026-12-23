//! One display's seven strings: how a pick catches, bends and lets go of
//! them, how they swing afterwards, and the voice each of them sounds with.
//!
//! Everything is measured in the instrument's own units, its corner at 0. A
//! string let go starts from the triangle it was pulled into. That triangle,
//! split into the modes of a string held at both ends, is what swings on the
//! screen, and where it was pulled decides how bright its voice is.

use seeddesk_theme_kit::math::{clamp, exp, floor, sin, sin_cos, sqrt, PI, TAU};
use seeddesk_theme_sdk::{SynthVoice, SynthWaveform};

pub const WIRES: usize = 7;
/// Where the first and the last string run, and from where how far down.
pub const FIRST: f32 = 554.0;
pub const LAST: f32 = 1134.0;
pub const TOP: f32 = 147.0;
pub const LENGTH: f32 = 472.0;
/// How far a string bends aside before it slips off the pick.
pub const BEND: f32 = 21.0;

const MODES: usize = 6;
/// How many strings of one display swing at once; one more stills the oldest.
const RINGS: usize = 4;
/// The part of a string a pick can catch. Next to the bridges it is too stiff.
const PLAYED: [f32; 2] = [0.1, 0.9];
/// A pick that lay still for longer lets go now, not on its way here.
const REST_MS: f64 = 180.0;

/// D3, A3, D4, E4, F sharp 4, A4 and D5.
const PITCHES: [f32; WIRES] = [146.83, 220.0, 293.66, 329.63, 369.99, 440.0, 587.33];
/// How fast the fundamental dies away, per second, and how much faster its
/// overtones do; and how far bronze wire bends them upwards.
const DAMPING: f32 = 5.0;
const LOSS: f32 = 0.034;
const STIFFNESS: f32 = 0.00065;
/// A swing is shown this much longer than it is heard.
const LINGER: f32 = 0.52;
/// A swing with less than this share of its energy has come to rest.
const STILL: f32 = 0.006;

/// How long a string is heard, and how long its last fade takes.
const HEARD_MS: f32 = 3_600.0 / DAMPING;
const FADE_MS: f32 = 240.0;
/// How far to either side the outer strings stand.
const SPREAD: f32 = 0.3;

/// A string let go `n` eighths of its length from the nearer bridge, at
/// `[n - 1]`. Where it is let go decides which of its modes it sets ringing
/// and how strongly: one let go near a bridge rings its second and third
/// modes almost as loud as its first, one let go in the middle hardly any but
/// its first. One voice's brightness carries the faint modes; the loud ones
/// a voice that bright cannot carry sound beside it.
static LETGO: [Letgo; 4] = [
    Letgo {
        brightness: 1.0,
        gain: 0.21,
        modes: [Some(Mode::new(2, 0.4, 0.42)), Some(Mode::new(3, 0.4, 0.35))],
    },
    Letgo {
        brightness: 0.85,
        gain: 0.3,
        modes: [Some(Mode::new(2, 0.0, 0.28)), None],
    },
    Letgo {
        brightness: 0.78,
        gain: 0.41,
        modes: [None, None],
    },
    Letgo {
        brightness: 0.65,
        gain: 0.39,
        modes: [None, None],
    },
];

/// How a string let go at one place sounds. Each gain keeps the loudest
/// moment of the whole pluck alike wherever it is let go, at about an eighth
/// of full scale in either ear.
struct Letgo {
    brightness: f32,
    gain: f32,
    modes: [Option<Mode>; MODES_HEARD],
}

/// The modes beside a string's own voice that one pluck may sound.
const MODES_HEARD: usize = 2;

/// One of a string's higher modes, sounded on its own: which, how bright,
/// and how loud beside the string's own voice.
#[derive(Clone, Copy)]
struct Mode {
    number: u8,
    brightness: f32,
    share: f32,
}

impl Mode {
    const fn new(number: u8, brightness: f32, share: f32) -> Self {
        Self {
            number,
            brightness,
            share,
        }
    }
}

pub const fn position(wire: usize) -> f32 {
    FIRST + (LAST - FIRST) / (WIRES - 1) as f32 * wire as f32
}

/// Where a pick touches the plane of the strings: across them, and from 0 to
/// 1 along them.
#[derive(Clone, Copy, PartialEq)]
pub struct Pick {
    pub x: f32,
    pub fraction: f32,
}

/// A string that slipped off a pick, and at which eighth of its length.
#[derive(Clone, Copy)]
pub struct Pluck {
    wire: usize,
    eighth: u8,
}

impl Pluck {
    const fn new(wire: usize, fraction: f32) -> Self {
        let eighth = (clamp(fraction, 0.0, 1.0) * 8.0 + 0.5) as u8;
        Self {
            wire,
            eighth: if eighth < 1 {
                1
            } else if eighth > 7 {
                7
            } else {
                eighth
            },
        }
    }

    /// The same from either end: bright near a bridge, round in the middle.
    fn letgo(self) -> &'static Letgo {
        &LETGO[usize::from(self.eighth.min(8 - self.eighth)) - 1]
    }

    fn pan(self) -> f32 {
        let middle = (WIRES / 2) as f32;
        SPREAD * (self.wire as f32 - middle) / middle
    }

    /// The string's own voice, at its pitch.
    pub fn voice(self) -> SynthVoice {
        let letgo = self.letgo();
        SynthVoice {
            waveform: SynthWaveform::DampedHarmonic,
            frequency_hz: PITCHES[self.wire],
            duration_ms: HEARD_MS,
            gain: letgo.gain,
            attack_ms: 2.0,
            decay_ms: FADE_MS,
            brightness: letgo.brightness,
            pan: self.pan(),
        }
    }

    /// The modes it rings too loud for its own voice to carry. Bronze bends
    /// each a little sharp of a whole multiple of the pitch, so they beat
    /// gently against the string's own overtones, and each dies away sooner
    /// than the one below, as on the screen.
    pub fn overtones(self) -> [Option<SynthVoice>; MODES_HEARD] {
        let letgo = self.letgo();
        letgo.modes.map(|mode| {
            let mode = mode?;
            let n = f32::from(mode.number);
            let beyond = n * n - 1.0;
            let sooner = 1.0 + LOSS * beyond;
            Some(SynthVoice {
                waveform: SynthWaveform::DampedHarmonic,
                frequency_hz: PITCHES[self.wire] * n * sqrt(1.0 + STIFFNESS * beyond),
                duration_ms: HEARD_MS / sooner,
                gain: letgo.gain * mode.share,
                attack_ms: 2.0,
                decay_ms: FADE_MS / sooner,
                brightness: mode.brightness,
                pan: self.pan(),
            })
        })
    }
}

/// How a string stands at one moment.
#[derive(Clone, Copy)]
pub enum Shape {
    Still,
    Caught {
        fraction: f32,
        pull: f32,
    },
    /// Each mode's swing, and the energy left, from 1 to 0.
    Ring {
        weights: [f32; MODES],
        energy: f32,
    },
}

impl Shape {
    /// How far aside the string stands at `t`, from 0 to 1 along it.
    pub fn offset(&self, t: f32) -> f32 {
        match self {
            Self::Still => 0.0,
            Self::Caught { fraction, pull } => {
                pull * (t / fraction).min((1.0 - t) / (1.0 - fraction))
            }
            Self::Ring { weights, .. } => {
                // Each mode's sine follows from the two before it.
                let (mut sine, cosine) = sin_cos(PI * t);
                let mut before = 0.0;
                let mut aside = 0.0;
                for weight in weights {
                    aside += weight * sine;
                    (before, sine) = (sine, 2.0 * cosine * sine - before);
                }
                aside
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Ring {
    pluck: Pluck,
    since: f64,
    pull: f32,
}

impl Ring {
    fn energy(&self, now: f64) -> f32 {
        let elapsed = ((now - self.since).max(0.0) * 0.001) as f32;
        exp(-DAMPING * LINGER * elapsed)
    }

    fn shape(&self, now: f64) -> Shape {
        let energy = self.energy(now);
        if energy < STILL {
            return Shape::Still;
        }
        let elapsed = ((now - self.since).max(0.0) * 0.001) as f32;
        let eighth = f32::from(self.pluck.eighth);
        let p = eighth / 8.0;
        // Slowed until the eye can follow: even the sixth mode swings fewer
        // than ten times a second.
        let hz = 1.15 + 0.45 * sqrt(PITCHES[self.pluck.wire] / 660.0);
        let mut weights = [0.0; MODES];
        for (mode, weight) in weights.iter_mut().enumerate() {
            let n = (mode + 1) as f32;
            let beyond = n * n - 1.0;
            let k = n * PI;
            let amplitude = 2.0 * sin(k * p) / (k * k * p * (1.0 - p));
            let swing = TAU * hz * n * sqrt(1.0 + STIFFNESS * beyond) * elapsed;
            let fading = exp(-DAMPING * LINGER * LOSS * beyond * elapsed);
            *weight = self.pull * amplitude * sin_cos(swing).1 * fading * energy;
        }
        Shape::Ring { weights, energy }
    }
}

/// The parts of every string that lie under a window, one bit for each 32nd
/// of its length.
pub type Covers = [u32; WIRES];

/// Adds what the box from `[left, top]` to `[right, bottom]` lies on.
pub fn cover(covers: &mut Covers, [left, top, right, bottom]: [f32; 4]) {
    if right <= FIRST - BEND || left >= LAST + BEND {
        return;
    }
    let part = |y: f32| clamp((y - TOP) / LENGTH * 32.0, 0.0, 32.0);
    let from = floor(part(top)) as u32;
    let to = 32 - floor(32.0 - part(bottom)) as u32;
    if from >= to {
        return;
    }
    let bits = (u32::MAX >> (32 - (to - from))) << from;
    for (wire, covered) in covers.iter_mut().enumerate() {
        let x = position(wire);
        if left < x + BEND && right > x - BEND {
            *covered |= bits;
        }
    }
}

fn hidden(covers: &Covers, wire: usize, fraction: f32) -> bool {
    let part = clamp(fraction * 32.0, 0.0, 31.0) as u32;
    covers[wire] >> part & 1 != 0
}

/// A string on the pick, and the side it is pulled to.
#[derive(Clone, Copy)]
struct Caught {
    wire: usize,
    side: f32,
}

#[derive(Clone, Copy)]
pub struct Bank {
    previous: Option<(f64, Pick)>,
    caught: Option<Caught>,
    /// The oldest first.
    rings: [Option<Ring>; RINGS],
}

fn played(fraction: f32) -> bool {
    fraction >= PLAYED[0] && fraction <= PLAYED[1]
}

impl Bank {
    pub const SILENT: Self = Self {
        previous: None,
        caught: None,
        rings: [None; RINGS],
    };

    /// Takes the pick off the strings. One it held springs back unheard.
    pub fn lift(&mut self) {
        self.previous = None;
        self.caught = None;
    }

    /// Forgets what came to rest by `now`; whether anything still swings.
    pub fn rings(&mut self, now: f64) -> bool {
        let mut ringing = false;
        for slot in &mut self.rings {
            if let Some(ring) = slot {
                // A clock set back must not keep a string swinging.
                ring.since = ring.since.min(now);
                if ring.energy(now) < STILL {
                    *slot = None;
                }
            }
            ringing |= slot.is_some();
        }
        ringing
    }

    pub fn shape(&self, wire: usize, now: f64) -> Shape {
        if let (Some(caught), Some((_, pick))) = (self.caught, self.previous) {
            if caught.wire == wire {
                return Shape::Caught {
                    fraction: clamp(pick.fraction, PLAYED[0], PLAYED[1]),
                    pull: pick.x - position(wire),
                };
            }
        }
        let mut rings = self.rings.iter().flatten();
        rings
            .find(|ring| ring.pluck.wire == wire)
            .map_or(Shape::Still, |ring| ring.shape(now))
    }

    fn still(&mut self, wire: usize) {
        for slot in &mut self.rings {
            if slot.is_some_and(|ring| ring.pluck.wire == wire) {
                *slot = None;
            }
        }
    }

    fn ring(&mut self, ring: Ring) {
        if self.rings.iter().all(Option::is_some) {
            self.rings[0] = None;
        }
        let mut kept = [None; RINGS];
        let sounding = self.rings.iter().flatten();
        for (slot, ring) in kept.iter_mut().zip(sounding.chain([&ring])) {
            *slot = Some(*ring);
        }
        self.rings = kept;
    }

    /// Moves the pick to `to` at the time `at` and hands every string that
    /// slips off it on the way to `heard`, in the order they do. The first
    /// place after a [`lift`](Self::lift) only sets the pick down.
    pub fn sweep(&mut self, at: f64, to: Pick, covers: &Covers, mut heard: impl FnMut(Pluck)) {
        let Some((then, from)) = self.previous else {
            self.previous = Some((at, to));
            return;
        };
        if at < then {
            self.previous = Some((at, to));
            self.caught = None;
            return;
        }
        // One lying still keeps its time, so its next move counts from here.
        if to == from {
            return;
        }
        self.previous = Some((at, to));
        let dx = to.x - from.x;
        if dx == 0.0 {
            if !played(to.fraction) {
                self.caught = None;
            }
            return;
        }
        let (left, right) = (from.x.min(to.x), from.x.max(to.x));
        if self.caught.is_none() && (right <= FIRST || left >= LAST) {
            return;
        }
        let way = dx.signum();
        let along = |x: f32| {
            let t = clamp((x - from.x) / dx, 0.0, 1.0);
            (t, from.fraction + (to.fraction - from.fraction) * t)
        };
        for step in 0..WIRES {
            let wire = if dx > 0.0 { step } else { WIRES - 1 - step };
            let x = position(wire);
            let mut crossed = false;
            if let Some(caught) = self.caught {
                if caught.wire != wire {
                    continue;
                }
                if caught.side != way {
                    // Backing out relaxes the bend without a sound.
                    if (to.x - x) * caught.side <= 0.0 || !played(to.fraction) {
                        self.caught = None;
                    }
                    continue;
                }
            } else if (from.x - x) * way <= 0.0 && (to.x - x) * way > 0.0 {
                let (_, fraction) = along(x);
                if !played(fraction) || hidden(covers, wire, fraction) {
                    continue;
                }
                crossed = true;
                self.caught = Some(Caught { wire, side: way });
                self.still(wire);
            } else {
                continue;
            }
            let slips = x + BEND * way;
            if (to.x - slips) * way < 0.0 {
                if !played(to.fraction) {
                    self.caught = None;
                }
                continue;
            }
            self.caught = None;
            let (t, fraction) = along(slips);
            let on_string = if crossed {
                (0.0..=1.0).contains(&fraction)
            } else {
                played(fraction)
            };
            if !on_string || hidden(covers, wire, fraction) {
                continue;
            }
            let pluck = Pluck::new(wire, clamp(fraction, PLAYED[0], PLAYED[1]));
            let span = at - then;
            self.ring(Ring {
                pluck,
                since: if span > REST_MS {
                    at
                } else {
                    then + span * f64::from(t)
                },
                pull: BEND * way,
            });
            heard(pluck);
        }
    }
}
