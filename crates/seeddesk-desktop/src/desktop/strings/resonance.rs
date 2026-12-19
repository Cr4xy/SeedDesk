//! Contact in soundboard coordinates. Each release projects the stretched
//! triangle onto the same fixed-end modes for the wire and the event synth.

use super::{Material, Strings};
use seeddesk_ui::appearance::theme::sounds::{Envelope, Note, Sound, Synth, Voice, Waveform};
use std::f32::consts::{PI, TAU};

pub(super) const FIRST: f32 = 554.;
pub(super) const LAST: f32 = 1134.;
pub(super) const TOP: f32 = 147.;
pub(super) const LENGTH: f32 = 472.;
pub(super) const BEND: f32 = 21.;
const MODES: usize = 6;
const VOICES: usize = 4;
const REST_MICROS: u64 = 180_000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Pick {
    pub x: f32,
    pub fraction: f32,
}

#[derive(Clone, Copy, Debug)]
struct Mode {
    amplitude: f32,
    hz: f32,
    damping: f32,
}

#[derive(Clone, Copy, Debug)]
pub(in crate::desktop) struct Pluck {
    wire: usize,
    eighth: usize,
    modes: [Mode; MODES],
}

impl Pluck {
    pub(super) fn new(spec: &Strings, wire: usize, fraction: f32) -> Self {
        // Quantize to seven positions for a finite vocabulary of cues.
        // Opposite ends differ in phase but have identical spectra.
        let eighth = (fraction * 8.).round().clamp(1., 7.) as usize;
        let p = eighth.min(8 - eighth) as f32 / 8.;
        let pitch = 440. * 2_f32.powf((f32::from(spec.tuning[wire]) - 69.) / 12.);
        let (stiffness, loss) = match spec.material {
            Material::Bronze => (0.00065, 0.034),
            Material::Gut => (0.00006, 0.17),
        };
        let modes = std::array::from_fn(|i| {
            let n = (i + 1) as f32;
            let k = n * PI;
            Mode {
                amplitude: (if eighth > 4 && i % 2 == 1 { -2. } else { 2. }) * (k * p).sin()
                    / (k * k * p * (1. - p)),
                hz: pitch * n * (1. + stiffness * (n * n - 1.)).sqrt(),
                damping: f32::from(spec.damping) * (1. + loss * (n * n - 1.)),
            }
        });
        Self {
            wire,
            eighth,
            modes,
        }
    }

    pub(super) fn name(&self) -> &'static str {
        const NAMES: [[&str; 4]; 8] = [
            ["string_1_a", "string_1_b", "string_1_c", "string_1_d"],
            ["string_2_a", "string_2_b", "string_2_c", "string_2_d"],
            ["string_3_a", "string_3_b", "string_3_c", "string_3_d"],
            ["string_4_a", "string_4_b", "string_4_c", "string_4_d"],
            ["string_5_a", "string_5_b", "string_5_c", "string_5_d"],
            ["string_6_a", "string_6_b", "string_6_c", "string_6_d"],
            ["string_7_a", "string_7_b", "string_7_c", "string_7_d"],
            ["string_8_a", "string_8_b", "string_8_c", "string_8_d"],
        ];
        NAMES[self.wire][self.eighth.min(8 - self.eighth) - 1]
    }

    pub(super) fn sound(&self, gain: u8) -> Sound {
        let milliseconds = (3600. / self.modes[0].damping).ceil() as u32;
        let notes = self
            .modes
            .iter()
            .filter(|mode| mode.amplitude.abs() > 0.0001)
            .map(|mode| {
                let decay_ms = 1000. / f64::from(mode.damping);
                // A bridge responds to force (slope), weighting the partials
                // by their wave number. Keep a little radiation from the body.
                let radiation = (mode.hz / self.modes[0].hz).powf(0.85);
                Note {
                    hertz: f64::from(mode.hz),
                    start_ms: 0.,
                    duration_ms: (4. * decay_ms).min(f64::from(milliseconds)),
                    gain: f64::from((mode.amplitude.abs() * radiation).min(1.)),
                    voice: Some(Voice {
                        envelope: Some(Envelope::Bell {
                            attack_ms: 2.,
                            decay_ms,
                            release_ms: 40.,
                            overtone: 0.,
                            overtone_decay_ms: 1.,
                        }),
                        ..Voice::default()
                    }),
                }
            })
            .collect();
        Sound::Synthesized(Synth {
            rate: 48_000,
            milliseconds,
            waveform: Waveform::Sine,
            notes,
            envelope: Envelope::RaisedCosine,
            gain: f64::from(gain) / 100.,
            reverse: false,
            synthesis: None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Shape {
    Still,
    Caught { fraction: f32, pull: f32 },
    Ring { weights: [f32; MODES], energy: f32 },
}

impl Shape {
    pub(super) fn offset(self, t: f32) -> f32 {
        match self {
            Self::Still => 0.,
            Self::Caught { fraction, pull } => {
                pull * (t / fraction).min((1. - t) / (1. - fraction))
            }
            Self::Ring { weights, .. } => {
                // Sine recurrence along the string, with nodes at both ends.
                let (mut s, c) = (PI * t).sin_cos();
                let mut previous = 0.;
                let mut x = 0.;
                for coefficient in weights {
                    x += coefficient * s;
                    (previous, s) = (s, 2. * c * s - previous);
                }
                x
            }
        }
    }
}

struct Ring {
    pluck: Pluck,
    since: u64,
    pull: f32,
}

impl Ring {
    fn shape(&self, now: u64) -> Shape {
        let elapsed = now.saturating_sub(self.since) as f32 / 1_000_000.;
        let modes = self.pluck.modes;
        let energy = (-modes[0].damping * elapsed * 0.52).exp();
        if energy < 0.006 {
            return Shape::Still;
        }
        // Slow the phase into a narrow perceptual range. Even the sixth
        // partial stays below 10 Hz. The shimmer follows the envelope.
        let fundamental = 1.15 + 0.45 * (modes[0].hz / 660.).sqrt();
        let weights = modes.map(|mode| {
            let hz = fundamental * mode.hz / modes[0].hz;
            self.pull
                * mode.amplitude
                * (TAU * hz * elapsed).cos()
                * (-mode.damping * elapsed * 0.52).exp()
        });
        Shape::Ring { weights, energy }
    }
}

#[derive(Default)]
pub(super) struct Bank {
    previous: Option<(u64, Pick)>,
    caught: Option<(usize, f32)>,
    rings: Vec<Ring>,
}

impl Bank {
    pub(super) fn release_pick(&mut self) {
        self.previous = None;
        self.caught = None;
    }

    pub(super) fn active(&self) -> bool {
        !self.rings.is_empty()
    }

    pub(super) fn shape(&self, wire: usize, x: f32, now: u64) -> Shape {
        if let (Some((i, _)), Some((_, pick))) = (self.caught, self.previous) {
            if i == wire {
                return Shape::Caught {
                    fraction: pick.fraction,
                    pull: pick.x - x,
                };
            }
        }
        self.rings
            .iter()
            .find(|r| r.pluck.wire == wire)
            .map_or(Shape::Still, |r| r.shape(now))
    }

    pub(super) fn sweep(&mut self, spec: &Strings, now: u64, pick: Option<Pick>) -> Vec<Pluck> {
        self.rings.retain(|r| r.shape(now) != Shape::Still);
        let mut notes = Vec::new();
        let Some(b) = pick else {
            self.release_pick();
            return notes;
        };
        let Some((then, a)) = self.previous else {
            self.previous = Some((now, b));
            return notes;
        };
        if now < then {
            self.previous = Some((now, b));
            self.caught = None;
            return notes;
        }
        // Keep the previous timestamp across stationary redraws so an incoming
        // motion sample is timed from the last movement, not an intermediate wake.
        if b == a {
            return notes;
        }
        let dx = b.x - a.x;
        self.previous = Some((now, b));
        let span = now.saturating_sub(then);
        let rested = span > REST_MICROS;
        let active_span = |fraction: f32| (0.1..=0.9).contains(&fraction);
        if dx == 0. {
            if self.caught.is_some() && !active_span(b.fraction) {
                self.caught = None;
            }
            return notes;
        }
        let count = spec.tuning.len();
        let direction = dx.signum();
        for step in 0..count {
            let i = if dx > 0. { step } else { count - step - 1 };
            let x = position(count, i);
            let mut crossed_here = false;
            if let Some((held, side)) = self.caught {
                if held != i {
                    continue;
                }
                // Backing out relaxes the bend without an impact.
                if side != direction {
                    if (b.x - x) * side <= 0. || !active_span(b.fraction) {
                        self.caught = None;
                    }
                    continue;
                }
            } else if (a.x - x) * direction <= 0. && (b.x - x) * direction > 0. {
                let t_catch = ((x - a.x) / dx).clamp(0., 1.);
                let catch_fraction = a.fraction + (b.fraction - a.fraction) * t_catch;
                if !active_span(catch_fraction) {
                    continue;
                }
                crossed_here = true;
                self.caught = Some((i, direction));
                self.rings.retain(|r| r.pluck.wire != i);
            } else {
                continue;
            }
            let release = x + BEND * direction;
            if (b.x - release) * direction >= 0. {
                self.caught = None;
                let t = ((release - a.x) / dx).clamp(0., 1.);
                let release_fraction = a.fraction + (b.fraction - a.fraction) * t;
                let on_string = if crossed_here {
                    (0.0..=1.0).contains(&release_fraction)
                } else {
                    active_span(release_fraction)
                };
                if !on_string {
                    continue;
                }
                let pluck = Pluck::new(spec, i, release_fraction.clamp(0.1, 0.9));
                if self.rings.len() == VOICES {
                    self.rings.remove(0);
                }
                self.rings.push(Ring {
                    pluck,
                    since: if rested {
                        now
                    } else {
                        then + (span as f32 * t) as u64
                    },
                    pull: BEND * direction,
                });
                notes.push(pluck);
            } else if !active_span(b.fraction) {
                self.caught = None;
            }
        }
        notes
    }
}

fn spacing(count: usize) -> f32 {
    (LAST - FIRST) / (count - 1) as f32
}

pub(super) fn position(count: usize, wire: usize) -> f32 {
    FIRST + spacing(count) * wire as f32
}
