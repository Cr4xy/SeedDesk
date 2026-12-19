//! Row of rigidly meshed pinions (shared coordinate, positions in tooth pitches) driving a flywheel
//! with inertia, backlash, and detent.
//! No clock, input device, or window identity reaches this model.

use super::super::sounds::{Envelope, Note, Sound, Synth, Voice, Waveform};
use super::Color;
use serde::{Deserialize, Serialize};

/// The first wheels, in button order, are engaged when fewer buttons fit.
/// Even tooth counts put opposite sides of each wheel in the same phase.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mechanism {
    pub teeth: Vec<u8>,
    pub flywheel_teeth: u8,
    /// Inertia reflected to the pitch line, relative to the row.
    pub inertia: f64,
    /// Total free travel, in pitches, from one flank to the other.
    pub backlash: f64,
    /// Speed lost per second to viscous friction, in inverse seconds.
    pub drag: f64,
    /// Impulse at the pitch line of the driving wheel, in pitches/s.
    pub drive: f64,
    /// Face, metal, enamel, index (all decorative).
    pub colours: [Color; 4],
    /// Zero keeps the mechanism entirely silent.
    pub gain: f64,
    pub resonance_hz: u16,
}

impl Mechanism {
    pub fn validate(&self) -> Result<(), String> {
        let valid = |n: &u8| (8..=18).contains(n) && n.is_multiple_of(2);
        if !(2..=6).contains(&self.teeth.len())
            || !self.teeth.iter().all(valid)
            || !valid(&self.flywheel_teeth)
            || !(0.3..=2.0).contains(&self.inertia)
            || !(0.08..=0.8).contains(&self.backlash)
            || !(1.0..=4.0).contains(&self.drag)
            || !(12.0..=28.0).contains(&self.drive)
            || !(0.0..=0.18).contains(&self.gain)
            || !(240..=1200).contains(&self.resonance_hz)
            || self.colours.iter().any(|c| c.alpha() != 255)
        {
            return Err("invalid mechanism gearing, drive, friction, colours or resonance".into());
        }
        Ok(())
    }

    /// A contact excites the case, the plate and the much shorter attack
    /// of the tooth. Higher impulses excite more of the upper modes too.
    /// The event renderer normalizes the mix, so its peak carries the force.
    #[must_use]
    pub fn sound(&self, strike: Strike) -> Sound {
        if self.gain == 0.0 || self.validate().is_err() {
            return Sound::Silent;
        }
        let force = f64::from(strike.level + 1) / 8.0;
        let (base, length, decay) = match strike.contact {
            Contact::Flank => (f64::from(self.resonance_hz), 98, 19.0),
            Contact::Pawl => (f64::from(self.resonance_hz) * 1.63, 68, 12.5),
        };
        let mode = |multiple, duration: f64, gain, damping, wave| Note {
            hertz: base * multiple,
            start_ms: 0.0,
            duration_ms: duration,
            gain,
            voice: Some(Voice {
                waveform: Some(wave),
                envelope: Some(Envelope::Bell {
                    attack_ms: 1.0,
                    decay_ms: damping,
                    release_ms: 4.0,
                    overtone: 0.0,
                    overtone_decay_ms: 1.0,
                }),
                ..Voice::default()
            }),
        };
        Sound::Synthesized(Synth {
            rate: 48_000,
            milliseconds: length,
            waveform: Waveform::Sine,
            notes: vec![
                mode(1.0, f64::from(length), 0.92, decay, Waveform::Sine),
                mode(2.37, 43.0, 0.25 + 0.4 * force, 7.0, Waveform::Sine),
                mode(3.81, 25.0, 0.38 * force, 4.5, Waveform::Sine),
                mode(3.5, 13.0, 0.16 + force * 0.41, 2.6, Waveform::Noise),
            ],
            envelope: Envelope::RaisedCosine,
            gain: self.gain * force,
            reverse: false,
            synthesis: None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Contact {
    Flank,
    Pawl,
}

/// The eight levels of each contact are also the identities recorded by
/// the sound host. They reveal neither the button nor what it operated on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Strike {
    contact: Contact,
    level: u8,
}

impl Strike {
    #[must_use]
    pub fn name(self) -> &'static str {
        (match self.contact {
            Contact::Flank => [
                "mesh_1", "mesh_2", "mesh_3", "mesh_4", "mesh_5", "mesh_6", "mesh_7", "mesh_8",
            ],
            Contact::Pawl => [
                "pawl_1", "pawl_2", "pawl_3", "pawl_4", "pawl_5", "pawl_6", "pawl_7", "pawl_8",
            ],
        })[usize::from(self.level)]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Rotor {
    position: f64,
    speed: f64,
}

/// Quantizing elapsed time (not frame period) keeps collisions frame-rate independent.
#[derive(Clone, Debug, PartialEq)]
pub struct Train {
    row: Rotor,
    wheel: Rotor,
    run_us: u64,
    quiet_ms: u32,
    winding: bool,
    active: usize,
}

const MAX_US: u64 = 2_000_000;

impl Default for Train {
    fn default() -> Self {
        Self {
            row: Rotor::default(),
            wheel: Rotor::default(),
            run_us: MAX_US,
            quiet_ms: 0,
            winding: false,
            active: 0,
        }
    }
}

impl Train {
    /// The clutch briefly winds the train as it engages. Use the same
    /// gears and loose coupling with more friction and a silent pawl.
    /// A real push takes over both rotors at their current momentum.
    #[must_use]
    pub fn engage(model: &Mechanism, button: usize) -> Self {
        let mut train = Self::default();
        train.push(model, button, false);
        train.row.speed *= 0.8;
        train.winding = true;
        train
    }

    /// An impulse changes existing momentum. A push against a spinning
    /// wheel has to brake it before taking up the opposite flank.
    pub fn push(&mut self, model: &Mechanism, button: usize, reverse: bool) {
        let Some(teeth) = model.teeth.get(button) else {
            return;
        };
        let kick = model.drive * (12.0 / f64::from(*teeth)).sqrt();
        self.row.speed = (self.row.speed + if reverse { -kick } else { kick }).clamp(-30.0, 30.0);
        self.winding = false;
        self.active = button;
        self.run_us %= 1_000;
    }

    #[must_use]
    pub fn active(&self) -> usize {
        self.active
    }

    #[must_use]
    pub fn moving(&self) -> bool {
        self.run_us < MAX_US
    }

    /// Pitch displacements. Odd wheels turn backwards and begin half a
    /// tooth out of phase so the teeth enter their neighbours' gaps.
    #[must_use]
    pub fn pinion(&self, index: usize) -> f64 {
        phase(index, self.row.position)
    }

    #[must_use]
    pub fn flywheel(&self, wheels: usize) -> f64 {
        phase(wheels, self.wheel.position)
    }

    /// At most one sound request on a refresh, even after a stalled frame.
    /// Old impacts are never replayed as a burst.
    pub fn advance(&mut self, model: &Mechanism, elapsed_us: u64) -> Option<Strike> {
        if !self.moving() {
            return None;
        }
        let end = self.run_us.saturating_add(elapsed_us).min(MAX_US);
        let mut heard = None;
        for _ in self.run_us / 1_000..end / 1_000 {
            self.quiet_ms = self.quiet_ms.saturating_sub(1);
            if let Some((contact, impulse)) = self.step(model) {
                if !self.winding && self.quiet_ms == 0 && impulse > 0.35 {
                    let level = (impulse * 0.67).min(7.0) as u8;
                    heard = Some(Strike { contact, level });
                    self.quiet_ms = 84;
                }
            }
            if self.wheel.speed == 0.0 && self.row.speed == 0.0 {
                self.run_us = MAX_US;
                self.quiet_ms = 0;
                return heard.filter(|_| elapsed_us <= 100_000);
            }
        }
        self.run_us = end;
        if !self.moving() {
            self.seat(model);
            self.quiet_ms = 0;
        }
        heard.filter(|_| elapsed_us <= 100_000)
    }

    fn step(&mut self, model: &Mechanism) -> Option<(Contact, f64)> {
        let before = self.wheel.position;
        let friction = if self.winding { 0.016 } else { 0.003 };
        for rotor in [&mut self.row, &mut self.wheel] {
            let speed = rotor.speed;
            rotor.speed =
                speed.signum() * (speed.abs() * (1.0 - model.drag * 0.001) - friction).max(0.0);
        }
        // Spring-loaded detent pulls toward the nearest notch.
        let offset = before - before.round();
        self.wheel.speed -= 0.42 * offset;
        self.wheel.position += self.wheel.speed * 0.001;
        self.row.position += self.row.speed * 0.001;
        let gap = self.row.position - self.wheel.position;
        let limit = model.backlash * 0.5;
        let mut collision = None;
        if gap.abs() > limit {
            // Impulse conserves pitch-line momentum. A small restitution
            // separates the flanks so sustained contact doesn't keep ringing.
            let relative = self.row.speed - self.wheel.speed;
            let share = model.inertia / (1.0 + model.inertia);
            let overlap = gap - gap.signum() * limit;
            self.row.position -= overlap * share;
            self.wheel.position += overlap * (1.0 - share);
            if relative * gap > 0.0 {
                let impulse = 1.08 * relative * share;
                self.row.speed -= impulse;
                self.wheel.speed += impulse / model.inertia;
                collision = Some((Contact::Flank, impulse.abs()));
            }
        }
        // The pawl falls into a notch, absorbing a share of the wheel's
        // momentum. Below the escape speed it catches instead of passing.
        let now = self.wheel.position;
        if before != before.round() && before.floor() != now.floor() {
            let speed = self.wheel.speed;
            self.wheel.speed = if speed.abs() < 5.0 { 0.0 } else { speed * 0.89 };
            let impulse = model.inertia * (speed - self.wheel.speed).abs();
            if self.wheel.speed == 0.0 {
                self.wheel.position = now.round();
            }
            return Some((Contact::Pawl, impulse));
        }
        if (now - now.round()).abs() < 0.012
            && self.wheel.speed.abs() < 0.32
            && self.row.speed.abs() < 0.32
        {
            self.seat(model);
        }
        collision
    }

    fn seat(&mut self, model: &Mechanism) {
        self.wheel.position = self.wheel.position.round();
        let limit = model.backlash * 0.5;
        self.row.position = self
            .row
            .position
            .clamp(self.wheel.position - limit, self.wheel.position + limit);
        self.row.speed = 0.0;
        self.wheel.speed = 0.0;
    }
}

fn phase(index: usize, pitch: f64) -> f64 {
    if index.is_multiple_of(2) {
        pitch
    } else {
        0.5 - pitch
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::appearance::theme::{tests::shipped_themes, Reactions};

    fn example() -> Mechanism {
        Mechanism {
            teeth: vec![14, 10, 12],
            flywheel_teeth: 16,
            inertia: 0.92,
            backlash: 0.46,
            drag: 1.55,
            drive: 24.0,
            colours: [Color::BLACK; 4],
            gain: 0.16,
            resonance_hz: 680,
        }
    }

    #[test]
    fn refuses_bad_gearing_and_drops_only_an_unknown_mechanism_on_publication() {
        let mut bad = example();
        bad.teeth = vec![8; 7];
        assert!(bad.validate().is_err());
        bad.teeth = vec![8, 9];
        assert!(bad.validate().is_err());
        bad.teeth = vec![8, 18];
        bad.drag = f64::NAN;
        assert!(bad.validate().is_err());
        let mut reactions = serde_json::json!({
            "desktop":{"volume":{"act":"sweep","duration_ms":100}},
            "mechanism":example()
        });
        let valid = Reactions::readable(&reactions);
        assert_eq!(valid.mechanism, Some(example()));
        reactions["mechanism"]["inertia"] = 0.into();
        let invalid = serde_json::from_value::<Reactions>(reactions.clone()).unwrap();
        assert!(invalid.validate().is_err());
        let older = Reactions::readable(&reactions);
        assert_eq!(older.mechanism, None);
        assert!(!older.is_empty());
        assert_eq!(older.desktop, valid.desktop);
    }

    #[test]
    fn spinning_mass_takes_up_play_and_rings_differently_on_reversal() {
        for model in [
            example(),
            Mechanism {
                teeth: vec![10, 18],
                inertia: 0.58,
                drag: 2.1,
                backlash: 0.75,
                drive: 21.0,
                ..example()
            },
        ] {
            let mut train = Train::default();
            train.push(&model, 0, false);
            assert_eq!(train.advance(&model, 5_000), None);
            assert_eq!(train.wheel, Rotor::default());
            assert!(train.pinion(0) > 0.0 && train.pinion(1) < 0.5);
            let first = train.advance(&model, 30_000).unwrap();
            assert_eq!(first.contact, Contact::Flank);
            assert!(train.wheel.speed > 0.0);
            train.advance(&model, 110_000);
            let mut forward = train.clone();
            let mut reverse = train.clone();
            reverse.push(&model, 1, true);
            forward.push(&model, 1, false);
            assert_eq!(forward.wheel, reverse.wheel);
            assert!(reverse.row.speed < 0.0);
            let trace = |train: &mut Train| {
                (0..2000)
                    .filter_map(|_| {
                        let event = train.advance(&model, 1_000);
                        assert!(
                            (train.row.position - train.wheel.position).abs()
                                <= model.backlash * 0.5 + 0.01
                        );
                        event
                    })
                    .collect::<Vec<_>>()
            };
            let normal = trace(&mut forward);
            let changed = trace(&mut reverse);
            assert!(normal.iter().any(|s| s.contact == Contact::Pawl));
            assert_ne!(normal, changed);
            assert!(forward.wheel.position > reverse.wheel.position);
            assert!(!reverse.moving());
            let resting = reverse.clone();
            assert_eq!(reverse.advance(&model, u64::MAX), None);
            assert_eq!(resting, reverse);
            assert_eq!(resting.wheel.position.fract(), 0.0);
        }
    }

    #[test]
    fn contacts_and_positions_follow_elapsed_time_across_refresh_rates() {
        let model = example();
        let run = |hz: u64| {
            let mut train = Train::default();
            let mut strikes = Vec::new();
            for (index, micros) in [137_300, 215_400, 421_260, MAX_US].into_iter().enumerate() {
                train.push(&model, index % 3, index % 2 == 1);
                let mut left = micros;
                while left > 0 {
                    let frame = left.min(1_000_000 / hz);
                    strikes.extend(train.advance(&model, frame));
                    left -= frame;
                }
            }
            (train, strikes)
        };
        let mut winding = Train::engage(&model, 1);
        assert!(winding.moving());
        assert_eq!(winding.active(), 1);
        for _ in 0..10 {
            assert_eq!(winding.advance(&model, 16_000), None);
        }
        assert!(winding.pinion(0) > 0.0);
        assert!(winding.flywheel(2) > 0.0);
        let mut interrupted = winding.clone();
        interrupted.push(&model, 0, true);
        assert_eq!(interrupted.pinion(0), winding.pinion(0));
        assert_eq!(interrupted.wheel, winding.wheel);
        assert!(interrupted.advance(&model, 65_000).is_some());
        for _ in 0..125 {
            assert_eq!(winding.advance(&model, 16_000), None);
        }
        assert!(!winding.moving());
        let seated = winding.clone();
        winding.push(&model, 0, true);
        assert_eq!(winding.pinion(0), seated.pinion(0));
        assert_eq!(winding.wheel, seated.wheel);
        assert!(winding.advance(&model, 65_000).is_some());
        let slow = run(48);
        assert!(!slow.0.moving() && !slow.1.is_empty());
        assert_eq!(slow, run(60));
        assert_eq!(slow, run(165));
        assert_eq!(slow, run(240));
        let mut train = Train::default();
        train.push(&model, 2, true);
        assert_eq!(train.advance(&model, u64::MAX), None);
        assert!(!train.moving());
    }

    #[test]
    fn impact_resonances_are_reproducible_and_grow_with_impulse() {
        let listen = |model: &Mechanism, name: &str| {
            for contact in [Contact::Flank, Contact::Pawl] {
                let mut prior = 0;
                for level in 0..8 {
                    let strike = Strike { contact, level };
                    let sound = model.sound(strike);
                    let sample = sound.render().unwrap().unwrap();
                    assert_eq!(sample, sound.render().unwrap().unwrap());
                    let peak = sample
                        .samples
                        .iter()
                        .map(|x| x.unsigned_abs())
                        .max()
                        .unwrap();
                    assert!(peak > prior);
                    prior = peak;
                    assert_eq!(sample.samples.first(), Some(&0));
                    assert_eq!(sample.samples.last(), Some(&0));
                    if let Some(root) = std::env::var_os("SEEDDESK_APP_FRAME_DIR") {
                        let dir = std::path::PathBuf::from(root).join(name);
                        std::fs::create_dir_all(&dir).unwrap();
                        let mut out = seeddesk_atomic_file::Replacing::create(
                            dir.join(format!("{}.wav", strike.name())),
                        )
                        .unwrap();
                        sample.write_wav(std::io::BufWriter::new(&mut out)).unwrap();
                        out.commit().unwrap();
                    }
                }
            }
        };
        listen(&example(), "sample-train");
        for theme in shipped_themes() {
            if let Some(model) = &theme.reactions.mechanism {
                if model.gain > 0.0 {
                    listen(model, &theme.name);
                }
            }
        }
    }
}
