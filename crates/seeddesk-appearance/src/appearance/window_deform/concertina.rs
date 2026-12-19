//! A chain of hinges. From the stop inwards, each pair uses up its
//! available travel before the next pair begins to close. No time state.

use super::Lattice;
use crate::appearance::theme::motion::Concertina;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContactSide {
    Left,
    Right,
}

impl Concertina {
    /// Press the edge against a vertical stop (logical px, local `grip`, positive `penetration`
    /// into stop on uncompressed outline); slips free smoothly once pushed past full travel.
    #[must_use]
    pub fn press(
        self,
        size: [i32; 2],
        grip: f32,
        side: ContactSide,
        penetration: f32,
        overlap: f32,
    ) -> Option<Lattice> {
        if self.validate().is_err()
            || size.iter().any(|&n| !(32..=16_384).contains(&n))
            || !penetration.is_finite()
            || penetration <= 0.0
            || !overlap.is_finite()
            || overlap <= 0.0
        {
            return None;
        }
        let [width, height] = size.map(|n| n as f32);
        if !(0.0..=width).contains(&grip) {
            return None;
        }
        let left = side == ContactSide::Left;
        let distance = if left { grip } else { width - grip };
        let span = width / f32::from(self.panels);
        // Leave the grip's entire cell, including its lighting, flat.
        let pairs = ((distance - 4.0) / (2.0 * span)).floor();
        if pairs < 1.0 {
            return None;
        }
        let capacity = 2.0 * span * self.compression;
        let limit = self.reach.min(pairs * capacity);
        // The visible leading edge is stationary up to the limit. Fade
        // continuously at the ends of the stop and past useful travel.
        let release = ((penetration - limit) / limit.min(96.0)).clamp(0.0, 1.0);
        let travel = penetration.min(limit)
            * (1.0 - release * release * (3.0 - 2.0 * release))
            * (overlap / 48.0).min(1.0);
        if travel <= 0.0 {
            return None;
        }
        let columns = self.panels + 1;
        let mut offsets = Vec::with_capacity(2 * usize::from(columns));
        let mut shade = Vec::with_capacity(offsets.capacity());
        for vertical in [-1.0, 1.0] {
            for column in 0..columns {
                let index = if left { column } else { self.panels - column };
                let remaining = (travel - f32::from(index / 2) * capacity).max(0.0);
                let shortening = remaining.min(capacity) * 0.5;
                let ridge = index % 2 == 1;
                // Equal rigid faces meet at their projected midpoint, setting highlight and
                // foreshortening from inclination; each panel keeps at least 1/4 width at max
                // pressure.
                let along = if ridge {
                    remaining - shortening
                } else {
                    remaining
                };
                let cosine = 1.0 - shortening / span;
                let sine = (1.0 - cosine * cosine).max(0.0).sqrt();
                let rise = if ridge {
                    sine * (0.26 * span).min(height * 0.04).min(14.0)
                } else {
                    0.0
                };
                offsets.push([if left { along } else { -along }, vertical * rise]);
                shade.push(self.shade * sine * if ridge { -0.48 } else { 1.0 });
            }
        }
        Some(Lattice {
            columns,
            rows: 2,
            smooth: false,
            offsets,
            shade,
        })
    }
}
