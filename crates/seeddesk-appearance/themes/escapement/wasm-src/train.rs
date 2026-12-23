//! Rigidly meshed pinion row driving a loose-coupled flywheel with inertia,
//! backlash, viscous drag, spring detent, and pawl catches.
//!
//! All state defaults to zero bytes so the world lives in `.bss`. Elapsed time
//! is quantized to whole milliseconds (`run_us / 1_000`) so impacts and phases
//! match across refresh rates.

use seeddesk_theme_sdk::{SynthVoice, SynthWaveform};

pub const TEETH: [u8; 6] = [14, 10, 16, 12, 14, 10];
pub const MAX_PINIONS: usize = TEETH.len();
pub const FLYWHEEL_TEETH: u8 = 18;
/// Inertia reflected to the pitch line, relative to the row.
pub const INERTIA: f64 = 0.84;
/// Total free travel, in pitches, from one flank to the other.
pub const BACKLASH: f64 = 0.58;
/// Speed lost per second to viscous friction, in inverse seconds.
pub const DRAG: f64 = 1.42;
/// Impulse at the pitch line of the driving wheel, in pitches/s.
pub const DRIVE: f64 = 26.0;
pub const GAIN: f32 = 0.155;
pub const RESONANCE_HZ: f32 = 548.0;
/// Longest duration one impulse may run before seating, in microseconds.
pub const MAX_US: u64 = 2_000_000;
/// Least common multiple of `[10, 12, 14, 16, 18]` so wrapping seated
/// positions keeps every wheel at its exact phase.
const PHASE_WRAP: f64 = 5_040.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Contact {
    Flank,
    Pawl,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Strike {
    pub contact: Contact,
    pub level: u8,
}

impl Strike {
    /// Layered body resonance and metallic transient matching the mechanical
    /// impact force (`level` in `0..=7`).
    #[must_use]
    pub fn voices(self) -> [SynthVoice; 2] {
        let force = f32::from(self.level.min(7) + 1) / 8.0;
        let (base_hz, body_ms, body_decay, base_bright) = match self.contact {
            Contact::Flank => (RESONANCE_HZ, 98.0, 78.0, 0.25),
            Contact::Pawl => (RESONANCE_HZ * 1.63, 68.0, 54.0, 0.35),
        };
        let body = SynthVoice {
            waveform: SynthWaveform::DampedHarmonic,
            frequency_hz: base_hz,
            duration_ms: body_ms,
            gain: GAIN * force,
            attack_ms: 1.0,
            decay_ms: body_decay,
            brightness: (base_bright + 0.55 * force).min(1.0),
            pan: 0.0,
        };
        let click = SynthVoice {
            waveform: SynthWaveform::FilteredNoiseBurst,
            frequency_hz: base_hz * 3.5,
            duration_ms: 13.0,
            gain: GAIN * force * (0.16 + 0.41 * force),
            attack_ms: 1.0,
            decay_ms: 10.0,
            brightness: (base_bright + 0.05 + 0.50 * force).min(1.0),
            pan: 0.0,
        };
        [body, click]
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rotor {
    pub position: f64,
    pub speed: f64,
}

impl Rotor {
    pub const ZERO: Self = Self {
        position: 0.0,
        speed: 0.0,
    };
}

/// One bar's gear train. All fields of [`Self::IDLE`] are zero.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Train {
    pub row: Rotor,
    pub wheel: Rotor,
    run_us: u64,
    quiet_ms: u32,
    moving: bool,
    winding: bool,
    active: u8,
}

impl Train {
    pub const IDLE: Self = Self {
        row: Rotor::ZERO,
        wheel: Rotor::ZERO,
        run_us: 0,
        quiet_ms: 0,
        moving: false,
        winding: false,
        active: 0,
    };

    /// Applies a control impulse (`-1.0` hide, `1.0` show, `0.5` switch).
    pub fn drive(&mut self, button: usize, value: f32) {
        if !value.is_finite() || button >= MAX_PINIONS {
            return;
        }
        let reverse = if value < 0.0 {
            true
        } else if value >= 0.75 {
            false
        } else {
            button < self.active()
        };
        self.push(button, reverse);
    }

    /// Adds pitch-line momentum to the driving pinion.
    pub fn push(&mut self, button: usize, reverse: bool) {
        let Some(&teeth) = TEETH.get(button) else {
            return;
        };
        let kick = DRIVE * sqrt_f64(12.0 / f64::from(teeth));
        self.row.speed = (self.row.speed + if reverse { -kick } else { kick }).clamp(-30.0, 30.0);
        self.winding = false;
        self.moving = true;
        self.active = button as u8;
        self.run_us %= 1_000;
    }

    pub fn set_active(&mut self, button: usize) {
        if button < MAX_PINIONS {
            self.active = button as u8;
        }
    }

    #[must_use]
    pub const fn active(&self) -> usize {
        self.active as usize
    }

    #[must_use]
    pub const fn moving(&self) -> bool {
        self.moving
    }

    /// Pitch displacement of wheel `index`. Odd wheels turn backwards and
    /// begin half a tooth out of phase so teeth mesh cleanly.
    #[must_use]
    pub fn pinion(&self, index: usize) -> f64 {
        phase(index, self.row.position)
    }

    #[must_use]
    pub fn flywheel(&self, wheels: usize) -> f64 {
        phase(wheels, self.wheel.position)
    }

    /// Steps the train by `elapsed_us`, returning at most one contact strike.
    pub fn advance(&mut self, elapsed_us: u64, allow_sound: bool) -> Option<Strike> {
        if !self.moving {
            return None;
        }
        let end = self.run_us.saturating_add(elapsed_us).min(MAX_US);
        let mut heard = None;
        for _ in self.run_us / 1_000..end / 1_000 {
            self.quiet_ms = self.quiet_ms.saturating_sub(1);
            if let Some((contact, impulse)) = self.step() {
                if !self.winding && self.quiet_ms == 0 && impulse > 0.35 {
                    let level = (impulse * 0.67).min(7.0) as u8;
                    heard = Some(Strike { contact, level });
                    self.quiet_ms = 84;
                }
            }
            if self.wheel.speed == 0.0 && self.row.speed == 0.0 {
                self.moving = false;
                self.run_us = 0;
                self.quiet_ms = 0;
                return heard.filter(|_| allow_sound);
            }
        }
        if end >= MAX_US {
            self.seat();
            self.moving = false;
            self.run_us = 0;
            self.quiet_ms = 0;
        } else {
            self.run_us = end;
        }
        heard.filter(|_| allow_sound)
    }

    fn step(&mut self) -> Option<(Contact, f64)> {
        let before = self.wheel.position;
        let friction = if self.winding { 0.016 } else { 0.003 };
        for rotor in [&mut self.row, &mut self.wheel] {
            let speed = rotor.speed;
            rotor.speed = speed.signum() * (speed.abs() * (1.0 - DRAG * 0.001) - friction).max(0.0);
        }
        // Spring-loaded detent pulls toward the nearest notch.
        let offset = before - round_f64(before);
        self.wheel.speed -= 0.42 * offset;
        self.wheel.position += self.wheel.speed * 0.001;
        self.row.position += self.row.speed * 0.001;
        let gap = self.row.position - self.wheel.position;
        let limit = BACKLASH * 0.5;
        let mut collision = None;
        if gap.abs() > limit {
            let relative = self.row.speed - self.wheel.speed;
            let share = INERTIA / (1.0 + INERTIA);
            let overlap = gap - gap.signum() * limit;
            self.row.position -= overlap * share;
            self.wheel.position += overlap * (1.0 - share);
            if relative * gap > 0.0 {
                let impulse = 1.08 * relative * share;
                self.row.speed -= impulse;
                self.wheel.speed += impulse / INERTIA;
                collision = Some((Contact::Flank, impulse.abs()));
            }
        }
        // The pawl falls into a notch, absorbing a share of the wheel's
        // momentum. Below the escape speed it catches instead of passing.
        let now = self.wheel.position;
        if before != round_f64(before) && floor_f64(before) != floor_f64(now) {
            let speed = self.wheel.speed;
            self.wheel.speed = if speed.abs() < 5.0 { 0.0 } else { speed * 0.89 };
            let impulse = INERTIA * (speed - self.wheel.speed).abs();
            if self.wheel.speed == 0.0 {
                self.wheel.position = round_f64(now);
            }
            return Some((Contact::Pawl, impulse));
        }
        if (now - round_f64(now)).abs() < 0.012
            && self.wheel.speed.abs() < 0.32
            && self.row.speed.abs() < 0.32
        {
            self.seat();
        }
        collision
    }

    fn seat(&mut self) {
        self.wheel.position = round_f64(self.wheel.position);
        let limit = BACKLASH * 0.5;
        self.row.position = self
            .row
            .position
            .clamp(self.wheel.position - limit, self.wheel.position + limit);
        if self.wheel.position.abs() > PHASE_WRAP * 16.0 {
            let shift = round_f64(self.wheel.position / PHASE_WRAP) * PHASE_WRAP;
            self.wheel.position -= shift;
            self.row.position -= shift;
        }
        self.row.speed = 0.0;
        self.wheel.speed = 0.0;
    }
}

fn phase(index: usize, pitch: f64) -> f64 {
    if index % 2 == 0 {
        pitch
    } else {
        0.5 - pitch
    }
}

#[must_use]
pub fn rem_euclid_f64(value: f64, rhs: f64) -> f64 {
    if !value.is_finite() || !rhs.is_finite() || rhs <= 0.0 {
        return 0.0;
    }
    let rem = value % rhs;
    if rem < 0.0 {
        rem + rhs
    } else {
        rem
    }
}

fn floor_f64(value: f64) -> f64 {
    const ALL_WHOLE: f64 = 4_503_599_627_370_496.0;
    if !value.is_finite() {
        return 0.0;
    }
    if value.abs() >= ALL_WHOLE {
        return value;
    }
    let trunc = value as i64 as f64;
    if trunc > value {
        trunc - 1.0
    } else {
        trunc
    }
}

fn round_f64(value: f64) -> f64 {
    const ALL_WHOLE: f64 = 4_503_599_627_370_496.0;
    if !value.is_finite() {
        return 0.0;
    }
    if value.abs() >= ALL_WHOLE {
        return value;
    }
    (value + 0.5_f64.copysign(value)) as i64 as f64
}

fn sqrt_f64(value: f64) -> f64 {
    if !value.is_finite() || value <= 0.0 {
        return 0.0;
    }
    let mut near = f64::from_bits((value.to_bits() >> 1) + 0x1ff7_a3be_a91d_9b1b);
    near = 0.5 * (near + value / near);
    near = 0.5 * (near + value / near);
    near = 0.5 * (near + value / near);
    0.5 * (near + value / near)
}
