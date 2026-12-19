//! Pointer-swing preferences: the pointer hangs from its fixed hotspot like a sign on a nail.
//! All physical parameters are percentages of a designed baseline so Settings stays unit-free while
//! the desktop translates them for the broker.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PointerSwing {
    pub enabled: bool,
    /// How many jointed pieces the drawing swings as: one is a rigid
    /// pendulum, two the chaotic double pendulum, and more a dangling chain.
    pub links: u32,
    /// Pointer weight in percent of the designed weight; higher values resist air/return force and
    /// swing slower.
    pub weight: u32,
    /// Restoring force toward the ordinary slant, in percent (0 lets the pointer swing freely).
    pub return_force: u32,
    /// How much the air holds the pointer back, in percent.
    pub air: u32,
    /// How strongly the pointer is pulled downwards, in percent. With no
    /// return force it hangs straight down from its hotspot.
    pub gravity: u32,
    /// How far a click makes the pointer nod, in percent.
    pub click_nod: u32,
    /// How hard turning the scroll wheel spins the pointer, in percent.
    pub scroll_spin: u32,
    pub edge_bounce: bool,
    /// Simulation time-scale in percent of real time (50 is half speed, 200 is double); actual
    /// cursor movement keeps its own pace.
    pub speed: u32,
    /// Weight of each tail segment in percent of the pointer's own weight.
    pub tail_weight: u32,
    /// Restoring stiffness of each tail segment toward the previous segment, in percent of
    /// return_force (0 hangs loosely like a chain).
    pub tail_stiffness: u32,
    /// Joint friction between pointer and tail segments in percent, preventing chaotic
    /// multi-pendulum flailing so the tail behaves like a rope.
    pub joint_friction: u32,
    /// Pointer size in the physics simulation, in percent of its drawn size (400 swings as if 4x
    /// longer: half the gravity frequency and much higher rotational inertia).
    pub size: u32,
}

impl PointerSwing {
    /// Practical upper bound in percent (1_000_000), far beyond any visible difference; the physics
    /// simulation applies whatever value it is given.
    pub const UNLIMITED: u32 = 1_000_000;
    pub const WEIGHT: (u32, u32) = (1, Self::UNLIMITED);
    /// How many pieces the pointer may be jointed into: as many as the
    /// broker swings. A tail longer than a pointer may reach stops there.
    pub const LINKS: (u32, u32) = (1, 64);
    pub const STRENGTH: (u32, u32) = (0, Self::UNLIMITED);
    /// How slow and how fast the swing may run, in percent of real time:
    /// every frame of a faster swing simulates that much more of it, and
    /// must still be done within one refresh of the display.
    pub const SPEED: (u32, u32) = (1, 1_000);
    pub const TAIL_WEIGHT: (u32, u32) = (1, Self::UNLIMITED);
    pub const SIZE: (u32, u32) = (1, 100_000);

    pub const STANDARD: Self = Self {
        enabled: false,
        links: 1,
        weight: 100,
        return_force: 100,
        air: 100,
        gravity: 0,
        click_nod: 100,
        scroll_spin: 100,
        edge_bounce: true,
        // A quarter of real time on a pointer ten times its drawn size in the
        // physics: a slow, weighty swing that the hand turns gently, which
        // feels far better than a light pointer flicking about in real time.
        speed: 25,
        tail_weight: 100,
        tail_stiffness: 100,
        joint_friction: 0,
        size: 1_000,
    };

    #[must_use]
    pub fn is_standard(&self) -> bool {
        *self == Self::STANDARD
    }

    #[must_use]
    pub fn swings(&self) -> bool {
        self.enabled
    }

    /// The same choices, each brought into the range Settings offers, so a
    /// profile written by hand cannot ask the physics for nonsense.
    #[must_use]
    pub fn bounded(self) -> Self {
        let strength = |value: u32| value.clamp(Self::STRENGTH.0, Self::STRENGTH.1);
        Self {
            enabled: self.enabled,
            links: self.links.clamp(Self::LINKS.0, Self::LINKS.1),
            weight: self.weight.clamp(Self::WEIGHT.0, Self::WEIGHT.1),
            return_force: strength(self.return_force),
            air: strength(self.air),
            gravity: strength(self.gravity),
            click_nod: strength(self.click_nod),
            scroll_spin: strength(self.scroll_spin),
            edge_bounce: self.edge_bounce,
            speed: self.speed.clamp(Self::SPEED.0, Self::SPEED.1),
            tail_weight: self
                .tail_weight
                .clamp(Self::TAIL_WEIGHT.0, Self::TAIL_WEIGHT.1),
            tail_stiffness: strength(self.tail_stiffness),
            joint_friction: strength(self.joint_friction),
            size: self.size.clamp(Self::SIZE.0, Self::SIZE.1),
        }
    }

    #[must_use]
    pub fn with_feel(self, preset: SwingPreset) -> Self {
        let feel = preset.feel();
        Self {
            weight: feel.weight,
            return_force: feel.return_force,
            air: feel.air,
            gravity: feel.gravity,
            ..self
        }
    }

    #[must_use]
    pub fn preset(&self) -> Option<SwingPreset> {
        SwingPreset::ALL.into_iter().find(|preset| {
            let feel = preset.feel();
            feel.weight == self.weight
                && feel.return_force == self.return_force
                && feel.air == self.air
                && feel.gravity == self.gravity
        })
    }
}

impl Default for PointerSwing {
    fn default() -> Self {
        Self::STANDARD
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SwingPreset {
    /// The designed feel every share is a percent of.
    Balanced,
    Feather,
    Rubber,
    Steel,
    Lead,
    Clock,
    Jelly,
    Propeller,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SwingFeel {
    pub weight: u32,
    pub return_force: u32,
    pub air: u32,
    pub gravity: u32,
}

impl SwingPreset {
    pub const ALL: [Self; 8] = [
        Self::Balanced,
        Self::Feather,
        Self::Rubber,
        Self::Steel,
        Self::Lead,
        Self::Clock,
        Self::Jelly,
        Self::Propeller,
    ];

    #[must_use]
    pub const fn feel(self) -> SwingFeel {
        let (weight, return_force, air, gravity) = match self {
            Self::Balanced => (100, 100, 100, 0),
            Self::Feather => (20, 60, 220, 40),
            Self::Rubber => (80, 260, 50, 0),
            Self::Steel => (400, 300, 60, 0),
            Self::Lead => (500, 20, 15, 160),
            Self::Clock => (150, 0, 8, 120),
            Self::Jelly => (100, 120, 6, 0),
            Self::Propeller => (60, 0, 3, 0),
        };
        SwingFeel {
            weight,
            return_force,
            air,
            gravity,
        }
    }

    /// The preset's stable name, which Settings uses for its controls.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Balanced => "balanced",
            Self::Feather => "feather",
            Self::Rubber => "rubber",
            Self::Steel => "steel",
            Self::Lead => "lead",
            Self::Clock => "clock",
            Self::Jelly => "jelly",
            Self::Propeller => "propeller",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_choices_round_trip_and_a_partial_profile_reads() {
        let swing = PointerSwing {
            enabled: true,
            links: 2,
            ..PointerSwing::STANDARD.with_feel(SwingPreset::Jelly)
        };
        let text = serde_json::to_string(&swing).unwrap();
        assert_eq!(serde_json::from_str::<PointerSwing>(&text).unwrap(), swing);
        let partial: PointerSwing = serde_json::from_str(r#"{"enabled":true}"#).unwrap();
        assert_eq!(
            partial,
            PointerSwing {
                enabled: true,
                ..PointerSwing::STANDARD
            }
        );
    }

    #[test]
    fn every_preset_lies_in_the_offered_range_and_is_recognised() {
        for preset in SwingPreset::ALL {
            let swing = PointerSwing::STANDARD.with_feel(preset);
            assert_eq!(swing.bounded(), swing, "{preset:?}");
            assert_eq!(swing.preset(), Some(preset));
        }
        assert_eq!(PointerSwing::STANDARD.preset(), Some(SwingPreset::Balanced));
        let custom = PointerSwing {
            weight: 123,
            ..PointerSwing::STANDARD
        };
        assert_eq!(custom.preset(), None);
    }

    #[test]
    fn hand_written_values_are_bounded() {
        let wild = PointerSwing {
            weight: 0,
            return_force: u32::MAX,
            links: 99,
            speed: 0,
            tail_weight: u32::MAX,
            joint_friction: u32::MAX,
            size: 0,
            ..PointerSwing::STANDARD
        }
        .bounded();
        assert_eq!(wild.links, PointerSwing::LINKS.1);
        assert_eq!(wild.weight, PointerSwing::WEIGHT.0);
        assert_eq!(wild.return_force, PointerSwing::STRENGTH.1);
        assert_eq!(wild.speed, PointerSwing::SPEED.0);
        assert_eq!(wild.tail_weight, PointerSwing::TAIL_WEIGHT.1);
        assert_eq!(wild.joint_friction, PointerSwing::STRENGTH.1);
        assert_eq!(wild.size, PointerSwing::SIZE.0);
    }
}
