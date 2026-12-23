//! Particles the broker simulates and draws at every refresh by itself.
//!
//! A generation declares an emitter once — where its particles are born,
//! how many and how often, how they fly, grow, turn and change colour, and
//! which small sprite each is drawn as — and goes on naming it in every
//! answer while it runs, exactly as it names a presentation track. The broker
//! starts the emitter's clock when it first adopts a state naming its `id`
//! (the clock a track of the same identity runs on), and every frame works out
//! where each particle stands at the moment that frame is presented, from the
//! emitter, the seed and that moment alone ([`ParticleEmitter::particles_at`]).
//! No answer is needed while it runs and nothing is kept between frames:
//! two frames drawn at one moment draw one picture, which is what lets a
//! generation's reference drawing, the broker's GLES drawing and a test
//! agree particle for particle.
//!
//! Every count is bounded: emitters per scene, particles alive at once per
//! emitter and per scene, and every length, speed and time. A particle is
//! drawn as one small quad whose sprite is computed per pixel, so its cost is
//! its own area; nothing is drawn, and no frame is owed, once an emitter's
//! last particle has died.

use super::*;
use anyhow::ensure;

pub const MAX_PARTICLE_EMITTERS: usize = 32;
/// Maximum number of custom particle sprite bitmaps carried on a [`GpuScene`].
pub const MAX_CUSTOM_PARTICLE_SPRITES: usize = 16;
/// Minimum width or height (in texels) of a [`CustomParticleSprite`] bitmap (includes 1-texel
/// transparent border on every side).
pub const MIN_CUSTOM_PARTICLE_SPRITE_DIM: u32 = 4;
/// Maximum width or height (in texels) of a [`CustomParticleSprite`] bitmap.
pub const MAX_CUSTOM_PARTICLE_SPRITE_DIM: u32 = 64;
/// Maximum raw RGBA8 byte length of one [`CustomParticleSprite`] bitmap (`64 * 64 * 4`).
pub const MAX_CUSTOM_PARTICLE_SPRITE_BYTES: usize =
    (MAX_CUSTOM_PARTICLE_SPRITE_DIM * MAX_CUSTOM_PARTICLE_SPRITE_DIM * 4) as usize;
/// The most particles one emitter may have alive at once.
pub const MAX_EMITTER_PARTICLES: u32 = 256;
/// The most particles a whole scene may have alive at once.
pub const MAX_SCENE_PARTICLES: u32 = 1024;
pub const MAX_PARTICLE_LIFE_MICROS: u32 = 8_000_000;
/// The longest an emitter that does not loop may go on giving birth.
pub const MAX_EMISSION_MICROS: u32 = 8_000_000;
pub const MAX_EMITTER_DELAY_MICROS: u32 = 4_000_000;
pub const MIN_EMISSION_INTERVAL_MICROS: u32 = 1_000;
pub const MAX_PARTICLE_COLOURS: usize = 4;
pub const MAX_PARTICLE_SIZE: u32 = 192 * SCENE_UNITS_PER_PIXEL as u32;
/// The longest a particle stretched along its way may be drawn, in scene units.
pub const MAX_PARTICLE_LENGTH: f64 = 512.0 * SCENE_UNITS_PER_PIXEL as f64;
/// The fastest a particle may be born, in scene units per second.
pub const MAX_PARTICLE_SPEED: u32 = 8192 * SCENE_UNITS_PER_PIXEL as u32;
/// The strongest pull of gravity, in scene units per second per second.
pub const MAX_PARTICLE_GRAVITY: i32 = 16384 * SCENE_UNITS_PER_PIXEL;
/// The strongest drag, in thousandths of a particle's speed lost per second.
pub const MAX_PARTICLE_DRAG: u32 = 20_000;
pub const MAX_TURBULENCE: u32 = 256 * SCENE_UNITS_PER_PIXEL as u32;
/// The fastest a particle wanders or flutters, in millihertz.
pub const MAX_PARTICLE_FREQUENCY: u32 = 4_000;
/// The fastest a particle spins, in thousandths of a degree per second.
pub const MAX_PARTICLE_SPIN: i32 = 4 * 360_000;
/// The longest a particle is stretched along its way, in milliseconds of
/// its own travel.
pub const MAX_PARTICLE_STRETCH_MS: u16 = 1_000;
/// How far apart, in microseconds, the two moments are that a particle's
/// direction is taken between.
const DIRECTION_PROBE_MICROS: f64 = 2_000.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParticleSprite {
    #[default]
    Dot,
    Spark,
    Pixel,
    Scrap,
    Ash,
    Ember,
    Star,
    Bubble,
    Confetti,
    Ring,
    Zed,
    Prism,
}

impl ParticleSprite {
    /// Every sprite, in the order its number in the drawing program follows.
    pub const ALL: [Self; 12] = [
        Self::Dot,
        Self::Spark,
        Self::Pixel,
        Self::Scrap,
        Self::Ash,
        Self::Ember,
        Self::Star,
        Self::Bubble,
        Self::Confetti,
        Self::Ring,
        Self::Zed,
        Self::Prism,
    ];

    /// The number the drawing program knows this sprite by.
    #[must_use]
    pub fn number(self) -> u32 {
        Self::ALL
            .iter()
            .position(|sprite| *sprite == self)
            .unwrap_or(0) as u32
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParticleLayer {
    /// In front of every window and behind the shell's own art: bars, menus
    /// and notifications stand in front of them.
    #[default]
    Windows,
    /// On the desktop, behind every window.
    Desktop,
    /// In front of the shell's art too, behind only the pointer.
    Front,
}

/// Where an emitter's particles are born, in scene units.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ParticleSpawn {
    Point {
        at: [i32; 2],
    },
    Line {
        from: [i32; 2],
        to: [i32; 2],
    },
    /// Anywhere along the chosen edges of a rectangle: [`EDGE_TOP`],
    /// [`EDGE_RIGHT`], [`EDGE_BOTTOM`] and [`EDGE_LEFT`] together.
    Edges {
        rectangle: SceneRect,
        edges: u8,
    },
    Area {
        rectangle: SceneRect,
    },
}

pub const EDGE_TOP: u8 = 1;
pub const EDGE_RIGHT: u8 = 2;
pub const EDGE_BOTTOM: u8 = 4;
pub const EDGE_LEFT: u8 = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParticleColouring {
    /// Through every colour in turn, evenly spaced over its life.
    #[default]
    OverLife,
    /// One of the colours, picked for each particle and kept.
    Picked,
}

/// A point every particle is drawn toward over its life: by `pull`
/// thousandths of the way at its end, easing in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParticleTarget {
    pub at: [i32; 2],
    /// 0..1000.
    pub pull: u16,
}

/// Presentation track (id names no clock of its own; sampled on the emitter's clock) scaling/moving
/// the birthplace around pivot. Particles go on from where born unless rides carries them for their
/// whole life.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParticleCarrier {
    pub pivot: [i32; 2],
    pub track: PresentationTrack,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rides: bool,
}

/// One deterministic premultiplied RGBA8 template bitmap for a theme's declarative custom particle
/// sprite. Channels encode premultiplied `(tint * a, highlight * a, rim * a, a)` in `0..=255`,
/// with a 1-texel transparent outer border around normalized `[-1.0, 1.0]` sprite space.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomParticleSprite {
    /// Non-zero stable content hash identifying this template bitmap.
    pub id: u64,
    pub width: u32,
    pub height: u32,
    /// Whether tumbling particles darken on edge-on and back-face orientations (`flip < 0`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tumble_shade: bool,
    /// Tightly packed row-major premultiplied RGBA8 bytes (`width * height * 4`).
    #[serde(
        serialize_with = "crate::desktop_protocol::catalog::serialize_base64_arc_bytes",
        deserialize_with = "deserialize_custom_sprite_bytes"
    )]
    pub rgba: Arc<[u8]>,
}

fn deserialize_custom_sprite_bytes<'de, D>(
    deserializer: D,
) -> std::result::Result<Arc<[u8]>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    crate::desktop_protocol::catalog::deserialize_bounded_base64_arc_bytes::<
        D,
        MAX_CUSTOM_PARTICLE_SPRITE_BYTES,
    >(deserializer)
}

impl CustomParticleSprite {
    pub fn validate(&self) -> Result<()> {
        validate_custom_particle_sprite_bitmap(self.id, self.width, self.height, &self.rgba)
    }
}

/// Validates a custom particle sprite's identity, dimensions, byte length, premultiplied channel
/// invariant (`r, g, b <= a`), and strictly transparent 1-texel outer border.
pub fn validate_custom_particle_sprite_bitmap(
    id: u64,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Result<()> {
    ensure!(id != 0, "custom particle sprite id must be non-zero");
    ensure!(
        (MIN_CUSTOM_PARTICLE_SPRITE_DIM..=MAX_CUSTOM_PARTICLE_SPRITE_DIM).contains(&width)
            && (MIN_CUSTOM_PARTICLE_SPRITE_DIM..=MAX_CUSTOM_PARTICLE_SPRITE_DIM).contains(&height),
        "custom particle sprite dimensions {width}x{height} outside \
         {MIN_CUSTOM_PARTICLE_SPRITE_DIM}..={MAX_CUSTOM_PARTICLE_SPRITE_DIM}"
    );
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| anyhow::anyhow!("custom particle sprite byte size overflow"))?;
    ensure!(
        rgba.len() == expected && expected <= MAX_CUSTOM_PARTICLE_SPRITE_BYTES,
        "custom particle sprite carries {} bytes, expected {expected}",
        rgba.len()
    );
    let w = width as usize;
    let h = height as usize;
    for y in 0..h {
        let on_edge_y = y == 0 || y + 1 == h;
        for x in 0..w {
            let idx = (y * w + x) * 4;
            let [r, g, b, a] = [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]];
            ensure!(
                r <= a && g <= a && b <= a,
                "custom particle sprite texel at ({x},{y}) violates premultiplied invariant"
            );
            if on_edge_y || x == 0 || x + 1 == w {
                ensure!(
                    r == 0 && g == 0 && b == 0 && a == 0,
                    "custom particle sprite border texel at ({x},{y}) must be transparent"
                );
            }
        }
    }
    Ok(())
}

/// Units: scene units, microseconds, millidegrees clockwise from +X, permille shares, straight
/// RGBA.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParticleEmitter {
    /// The clock: started when a state first names it, kept while states go
    /// on naming it — shared with a presentation track of the same identity.
    pub id: u64,
    pub seed: u64,
    #[serde(default)]
    pub layer: ParticleLayer,
    pub sprite: ParticleSprite,
    /// Optional content ID into [`GpuScene::custom_particle_sprites`]; overrides `sprite` when
    /// present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_sprite: Option<u64>,
    pub spawn: ParticleSpawn,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carrier: Option<ParticleCarrier>,
    #[serde(default)]
    pub delay_micros: u32,
    pub burst: u16,
    /// The time between two births of a steady emission after the burst;
    /// none when zero.
    #[serde(default)]
    pub interval_micros: u32,
    /// How long a steady emission goes on, unless it loops.
    #[serde(default)]
    pub emit_micros: u32,
    /// Whether a steady emission goes on for as long as the emitter is
    /// declared: the display then draws every refresh while it is.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub looping: bool,
    /// The shortest and longest a particle lives.
    pub life_micros: [u32; 2],
    /// The slowest and fastest a particle is born.
    pub speed: [u32; 2],
    /// The direction a particle is born flying in, and how far either side
    /// of it it may stray (the whole spread, up to a full turn).
    pub direction: i32,
    pub spread: u32,
    /// Whether `direction` is measured from the way out of the birthplace —
    /// away from its middle, or out of the edge it was born on — rather than
    /// from the right.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub outward: bool,
    #[serde(default)]
    pub gravity: [i32; 2],
    /// Thousandths of its speed a particle loses each second.
    #[serde(default)]
    pub drag: u32,
    #[serde(default)]
    pub turbulence: u32,
    #[serde(default)]
    pub turbulence_millihertz: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<ParticleTarget>,
    /// Across at birth and at death.
    pub size: [u32; 2],
    /// The share of its size a particle may be born smaller by.
    #[serde(default)]
    pub size_spread: u16,
    /// How long, in milliseconds of its own travel, a particle is drawn
    /// along its way: a streak.
    #[serde(default)]
    pub stretch_ms: u16,
    /// The slowest and fastest a particle spins.
    #[serde(default)]
    pub spin: [i32; 2],
    /// Whether a particle is turned along its way rather than spinning.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub align: bool,
    /// How often a particle tumbles over, showing its edge, in millihertz.
    #[serde(default)]
    pub flutter_millihertz: u32,
    /// 1..=4 colours.
    pub colours: Vec<[u8; 4]>,
    #[serde(default)]
    pub colouring: ParticleColouring,
    /// The shares of its life a particle takes to fade in and to fade out.
    #[serde(default)]
    pub fade: [u16; 2],
    #[serde(default)]
    pub glow: u16,
    /// Built-in user-enabled desktop particles (such as typing sparks) rather
    /// than theme-declared particles: kept running over non-exclusive cards,
    /// dialogs and bar notices even while an Asset Repository theme is active.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub built_in: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Particle {
    pub sprite: ParticleSprite,
    /// Optional content ID into [`GpuScene::custom_particle_sprites`]; overrides `sprite`.
    pub custom_sprite: Option<u64>,
    pub layer: ParticleLayer,
    /// Its middle, in scene units.
    pub centre: [f64; 2],
    /// Its length along `axis` and its size across, in scene units.
    pub length: f64,
    pub size: f64,
    /// The unit direction its length lies along.
    pub axis: [f64; 2],
    /// How far it shows its face as it tumbles: 1 flat, 0 edge on,
    /// negative its back.
    pub flip: f64,
    /// Straight RGBA, 0..1.
    pub rgba: [f64; 4],
    /// 0..1.
    pub glow: f64,
    /// A number of its own, 0..1, a sprite may vary its shape by.
    pub variant: f64,
}

impl Particle {
    /// How far from its middle, in scene units, its quad reaches along each
    /// axis of the scene: halo included.
    #[must_use]
    pub fn reach(&self) -> [f64; 2] {
        let grow = if self.glow > 0.0 { 2.0 } else { 1.0 };
        let (along, across) = (self.length / 2.0 * grow, self.size / 2.0 * grow);
        [
            self.axis[0].abs() * along + self.axis[1].abs() * across,
            self.axis[1].abs() * along + self.axis[0].abs() * across,
        ]
    }
}

fn random(seed: u64, index: u64, draw: u64) -> f64 {
    let mut x =
        seed ^ index.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ draw.wrapping_mul(0xD1B5_4A32_D192_ED03);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 31;
    (x >> 11) as f64 / (1_u64 << 53) as f64
}

fn mix(from: f64, to: f64, along: f64) -> f64 {
    from + (to - from) * along
}

fn smoothstep(along: f64) -> f64 {
    let along = along.clamp(0.0, 1.0);
    along * along * (3.0 - 2.0 * along)
}

impl ParticleEmitter {
    fn steady(&self) -> bool {
        self.interval_micros > 0 && (self.looping || self.emit_micros > 0)
    }

    /// The most particles it has alive at once.
    #[must_use]
    pub fn capacity(&self) -> u32 {
        let burst = u32::from(self.burst);
        if !self.steady() {
            return burst;
        }
        let interval = u64::from(self.interval_micros.max(1));
        let living = u64::from(self.life_micros[1]) / interval + 1;
        let born = if self.looping {
            living
        } else {
            (u64::from(self.emit_micros) / interval + 1).min(living)
        };
        burst.saturating_add(u32::try_from(born).unwrap_or(u32::MAX))
    }

    /// Whether nothing of it is drawn from `elapsed_micros` on. An emitter
    /// that loops never finishes.
    #[must_use]
    pub fn finished(&self, elapsed_micros: u64) -> bool {
        if self.looping && self.steady() {
            return false;
        }
        let emitting = if self.steady() { self.emit_micros } else { 0 };
        elapsed_micros
            >= u64::from(self.delay_micros) + u64::from(emitting) + u64::from(self.life_micros[1])
    }

    /// Every particle alive `elapsed_micros` after its clock started, as a
    /// frame presented then draws it, front to back: the youngest in front.
    #[must_use]
    pub fn particles_at(&self, elapsed_micros: u64) -> Vec<Particle> {
        let mut particles = Vec::new();
        let Some(age) = elapsed_micros.checked_sub(u64::from(self.delay_micros)) else {
            return particles;
        };
        let longest = u64::from(self.life_micros[1]);
        if self.steady() {
            let interval = u64::from(self.interval_micros);
            let last = if self.looping {
                age / interval
            } else {
                age.min(u64::from(self.emit_micros)) / interval
            };
            let first = age.saturating_sub(longest) / interval;
            for born in (first..=last).rev() {
                let index = u64::from(self.burst) + born;
                if let Some(particle) = self.particle(index, born * interval, age) {
                    particles.push(particle);
                }
            }
        }
        if age < longest {
            for index in (0..u64::from(self.burst)).rev() {
                if let Some(particle) = self.particle(index, 0, age) {
                    particles.push(particle);
                }
            }
        }
        particles
    }

    /// Where the carrier stands `micros` after the emitter's start: the
    /// presentation's share of scale and its translation, in scene units.
    fn carried(&self, micros: u64, point: [f64; 2]) -> [f64; 2] {
        let Some(carrier) = &self.carrier else {
            return point;
        };
        let sample = carrier.track.at(micros);
        [0, 1].map(|axis| {
            let pivot = f64::from(carrier.pivot[axis]);
            pivot
                + (point[axis] - pivot) * f64::from(sample.scale[axis]) / 1000.0
                + f64::from(sample.translation[axis])
        })
    }

    /// Where on its birthplace particle `index` is born, before any carrier,
    /// and the way out of the birthplace there, in radians.
    fn birthplace(&self, index: u64) -> ([f64; 2], f64) {
        let draw = |n| random(self.seed, index, n);
        let point = |at: [i32; 2]| [f64::from(at[0]), f64::from(at[1])];
        let away = |from: [f64; 2], to: [f64; 2], otherwise: f64| {
            let (x, y) = (to[0] - from[0], to[1] - from[1]);
            if x.hypot(y) < 1.0 {
                otherwise
            } else {
                y.atan2(x)
            }
        };
        let base = f64::from(self.direction) / 1000.0 * std::f64::consts::PI / 180.0;
        match &self.spawn {
            ParticleSpawn::Point { at } => (point(*at), 0.0),
            ParticleSpawn::Line { from, to } => {
                let (from, to) = (point(*from), point(*to));
                let along = draw(0);
                let at = [mix(from[0], to[0], along), mix(from[1], to[1], along)];
                // Out of a line is across it, to its right as it runs.
                (at, away(from, to, base) + std::f64::consts::FRAC_PI_2)
            }
            ParticleSpawn::Area { rectangle } => {
                let at = [
                    f64::from(rectangle.x) + f64::from(rectangle.width) * draw(0),
                    f64::from(rectangle.y) + f64::from(rectangle.height) * draw(1),
                ];
                let middle = [
                    f64::from(rectangle.x) + f64::from(rectangle.width) / 2.0,
                    f64::from(rectangle.y) + f64::from(rectangle.height) / 2.0,
                ];
                (at, away(middle, at, 0.0))
            }
            ParticleSpawn::Edges { rectangle, edges } => {
                let (x, y) = (f64::from(rectangle.x), f64::from(rectangle.y));
                let (w, h) = (f64::from(rectangle.width), f64::from(rectangle.height));
                // Each chosen edge in turn, as long as it is, from the top
                // clockwise.
                let sides = [
                    (EDGE_TOP, [x, y], [x + w, y], -std::f64::consts::FRAC_PI_2),
                    (EDGE_RIGHT, [x + w, y], [x + w, y + h], 0.0),
                    (
                        EDGE_BOTTOM,
                        [x + w, y + h],
                        [x, y + h],
                        std::f64::consts::FRAC_PI_2,
                    ),
                    (EDGE_LEFT, [x, y + h], [x, y], std::f64::consts::PI),
                ];
                let chosen = sides
                    .iter()
                    .filter(|(edge, ..)| edges & edge != 0)
                    .collect::<Vec<_>>();
                let total: f64 = chosen
                    .iter()
                    .map(|(_, from, to, _)| (to[0] - from[0]).hypot(to[1] - from[1]))
                    .sum();
                let mut left = draw(0) * total;
                for (index, (_, from, to, out)) in chosen.iter().enumerate() {
                    let length = (to[0] - from[0]).hypot(to[1] - from[1]);
                    if left <= length || index + 1 == chosen.len() {
                        let along = if length > 0.0 {
                            (left / length).min(1.0)
                        } else {
                            0.0
                        };
                        return (
                            [mix(from[0], to[0], along), mix(from[1], to[1], along)],
                            *out,
                        );
                    }
                    left -= length;
                }
                ([x, y], 0.0)
            }
        }
    }

    /// Particle `index`, born `born` after the first birth, as it stands
    /// `age` after the first birth: nothing while it is not alive.
    fn particle(&self, index: u64, born: u64, age: u64) -> Option<Particle> {
        let lived = age.checked_sub(born)?;
        let draw = |n| random(self.seed, index, n);
        let life = mix(
            f64::from(self.life_micros[0]),
            f64::from(self.life_micros[1]),
            draw(2),
        )
        .max(1.0);
        let lived = lived as f64;
        if lived >= life {
            return None;
        }
        let share = lived / life;
        let place = self.course(index, born, life);
        let centre = place(lived);
        let probe = DIRECTION_PROBE_MICROS.min(life / 4.0).max(1.0);
        let (before, after) = (place((lived - probe).max(0.0)), place(lived + probe));
        let (dx, dy) = (after[0] - before[0], after[1] - before[1]);
        let travelled = dx.hypot(dy);
        let speed = travelled / ((lived + probe) - (lived - probe).max(0.0)) * 1_000_000.0;
        let turned = if self.align {
            if travelled > f64::EPSILON {
                dy.atan2(dx)
            } else {
                draw(3) * std::f64::consts::TAU
            }
        } else {
            let spin = mix(f64::from(self.spin[0]), f64::from(self.spin[1]), draw(4)) / 1000.0
                * std::f64::consts::PI
                / 180.0;
            draw(3) * std::f64::consts::TAU + spin * lived / 1_000_000.0
        };
        let flip = if self.flutter_millihertz == 0 {
            1.0
        } else {
            (draw(5) * std::f64::consts::TAU
                + std::f64::consts::TAU * f64::from(self.flutter_millihertz) / 1000.0 * lived
                    / 1_000_000.0)
                .cos()
        };
        let size = mix(f64::from(self.size[0]), f64::from(self.size[1]), share)
            * (1.0 - f64::from(self.size_spread) / 1000.0 * draw(6));
        let length = (size + speed * f64::from(self.stretch_ms) / 1000.0).min(MAX_PARTICLE_LENGTH);
        let colours = &self.colours;
        let mut rgba = match self.colouring {
            ParticleColouring::Picked => {
                let pick = ((draw(7) * colours.len() as f64) as usize).min(colours.len() - 1);
                colours[pick].map(|channel| f64::from(channel) / 255.0)
            }
            ParticleColouring::OverLife if colours.len() == 1 => {
                colours[0].map(|channel| f64::from(channel) / 255.0)
            }
            ParticleColouring::OverLife => {
                let at = share * (colours.len() - 1) as f64;
                let from = (at.floor() as usize).min(colours.len() - 2);
                let along = at - from as f64;
                let (a, b) = (colours[from], colours[from + 1]);
                std::array::from_fn(|channel| {
                    mix(f64::from(a[channel]), f64::from(b[channel]), along) / 255.0
                })
            }
        };
        let (fade_in, fade_out) = (
            f64::from(self.fade[0]) / 1000.0,
            f64::from(self.fade[1]) / 1000.0,
        );
        if fade_in > 0.0 {
            rgba[3] *= (share / fade_in).min(1.0);
        }
        if fade_out > 0.0 {
            rgba[3] *= ((1.0 - share) / fade_out).min(1.0);
        }
        Some(Particle {
            sprite: self.sprite,
            custom_sprite: self.custom_sprite,
            layer: self.layer,
            centre,
            length: length.max(size),
            size,
            axis: [turned.cos(), turned.sin()],
            flip,
            rgba,
            glow: f64::from(self.glow) / 1000.0,
            variant: draw(8),
        })
    }

    /// Where particle `index`, born `born` after the first birth to live
    /// `life`, stands each moment of its life.
    fn course(&self, index: u64, born: u64, life: f64) -> impl Fn(f64) -> [f64; 2] + '_ {
        let draw = |n| random(self.seed, index, n);
        let birth = u64::from(self.delay_micros) + born;
        let (start, out) = self.birthplace(index);
        let start = self.carried(birth, start);
        let degrees = std::f64::consts::PI / 180.0;
        let base = if self.outward { out } else { 0.0 };
        let angle = base
            + f64::from(self.direction) / 1000.0 * degrees
            + (draw(9) - 0.5) * f64::from(self.spread) / 1000.0 * degrees;
        let speed = mix(f64::from(self.speed[0]), f64::from(self.speed[1]), draw(10));
        let velocity = [angle.cos() * speed, angle.sin() * speed];
        let gravity = self.gravity.map(f64::from);
        let drag = f64::from(self.drag) / 1000.0;
        let wander = f64::from(self.turbulence);
        let pace = std::f64::consts::TAU * f64::from(self.turbulence_millihertz) / 1000.0;
        let phases = [draw(11), draw(12)].map(|phase| phase * std::f64::consts::TAU);
        let target = self.target.as_ref().map(|target| {
            (
                [f64::from(target.at[0]), f64::from(target.at[1])],
                f64::from(target.pull) / 1000.0,
            )
        });
        let rides = self.carrier.as_ref().is_some_and(|carrier| carrier.rides);
        move |lived: f64| {
            let t = lived / 1_000_000.0;
            // Flight under gravity, slowed by drag in proportion to speed:
            // the closed form, so any moment is found without the ones
            // before it.
            let (reach, fall) = if drag > 1e-6 {
                let kept = (-drag * t).exp();
                let reach = (1.0 - kept) / drag;
                (reach, (t - reach) / drag)
            } else {
                (t, t * t / 2.0)
            };
            let mut at =
                [0, 1].map(|axis| start[axis] + velocity[axis] * reach + gravity[axis] * fall);
            if wander > 0.0 && pace > 0.0 {
                at[0] += wander * ((pace * t + phases[0]).sin() - phases[0].sin());
                at[1] += wander * ((pace * 1.37 * t + phases[1]).sin() - phases[1].sin());
            }
            if rides {
                // Carried for its whole life: born at the carrier's place,
                // it moves with the carrier from there.
                let now = self.carried(birth + lived as u64, at);
                let then = self.carried(birth, at);
                at = [at[0] + now[0] - then[0], at[1] + now[1] - then[1]];
            }
            if let Some((to, pull)) = target {
                let drawn = pull * smoothstep(lived / life);
                at = [mix(at[0], to[0], drawn), mix(at[1], to[1], drawn)];
            }
            at
        }
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.custom_sprite != Some(0),
            "particle emitter custom_sprite id must be non-zero"
        );
        let grid = i64::from(MAX_DESKTOP_COORDINATE) * i64::from(SCENE_UNITS_PER_PIXEL);
        let on_grid = |point: &[i32; 2]| point.iter().all(|value| i64::from(*value).abs() <= grid);
        let rectangle_fits = |rectangle: &SceneRect| {
            rectangle.width >= 0
                && rectangle.height >= 0
                && rectangle.width <= MAX_PRIMITIVE_EXTENT
                && rectangle.height <= MAX_PRIMITIVE_EXTENT
                && on_grid(&[rectangle.x, rectangle.y])
        };
        ensure!(
            match &self.spawn {
                ParticleSpawn::Point { at } => on_grid(at),
                ParticleSpawn::Line { from, to } => on_grid(from) && on_grid(to),
                ParticleSpawn::Edges { rectangle, edges } =>
                    rectangle_fits(rectangle) && *edges != 0 && *edges <= 15,
                ParticleSpawn::Area { rectangle } => rectangle_fits(rectangle),
            },
            "particle birthplace is empty or exceeds the desktop grid"
        );
        if let Some(carrier) = &self.carrier {
            ensure!(
                on_grid(&carrier.pivot),
                "particle carrier pivot exceeds the desktop grid"
            );
            carrier.track.validate()?;
        }
        if let Some(target) = &self.target {
            ensure!(
                on_grid(&target.at) && target.pull <= 1000,
                "particle target exceeds the desktop grid or its pull"
            );
        }
        ensure!(
            self.delay_micros <= MAX_EMITTER_DELAY_MICROS
                && self.emit_micros <= MAX_EMISSION_MICROS
                && (self.interval_micros == 0
                    || self.interval_micros >= MIN_EMISSION_INTERVAL_MICROS)
                && self.life_micros[0] >= 1
                && self.life_micros[0] <= self.life_micros[1]
                && self.life_micros[1] <= MAX_PARTICLE_LIFE_MICROS,
            "particle emitter exceeds its time limits"
        );
        ensure!(
            !self.looping || self.interval_micros > 0,
            "a looping particle emitter needs a steady emission"
        );
        ensure!(
            self.capacity() >= 1 && self.capacity() <= MAX_EMITTER_PARTICLES,
            "particle emitter has no particles or too many alive at once"
        );
        ensure!(
            self.speed[0] <= self.speed[1]
                && self.speed[1] <= MAX_PARTICLE_SPEED
                && self.spread <= 360_000
                && self.direction.unsigned_abs() <= 360_000
                && self
                    .gravity
                    .iter()
                    .all(|value| value.abs() <= MAX_PARTICLE_GRAVITY)
                && self.drag <= MAX_PARTICLE_DRAG
                && self.turbulence <= MAX_TURBULENCE
                && self.turbulence_millihertz <= MAX_PARTICLE_FREQUENCY
                && self.flutter_millihertz <= MAX_PARTICLE_FREQUENCY
                && self.spin[0] <= self.spin[1]
                && self
                    .spin
                    .iter()
                    .all(|value| value.abs() <= MAX_PARTICLE_SPIN),
            "particle emitter exceeds its motion limits"
        );
        ensure!(
            self.size.iter().all(|size| *size <= MAX_PARTICLE_SIZE)
                && self.size.iter().any(|size| *size > 0)
                && self.size_spread <= 1000
                && self.stretch_ms <= MAX_PARTICLE_STRETCH_MS
                && self.glow <= 1000
                && self.fade.iter().all(|share| *share <= 1000),
            "particle emitter exceeds its size or appearance limits"
        );
        ensure!(
            !self.colours.is_empty() && self.colours.len() <= MAX_PARTICLE_COLOURS,
            "particle emitter needs one to four colours"
        );
        Ok(())
    }
}

pub fn validate_particles(emitters: &[ParticleEmitter]) -> Result<()> {
    validate_particles_with_sprites(emitters, &[])
}

pub fn validate_particles_with_sprites(
    emitters: &[ParticleEmitter],
    sprites: &[CustomParticleSprite],
) -> Result<()> {
    ensure!(
        sprites.len() <= MAX_CUSTOM_PARTICLE_SPRITES,
        "GPU scene exceeds its custom particle sprite limit ({MAX_CUSTOM_PARTICLE_SPRITES})"
    );
    let mut seen_sprites = BTreeSet::new();
    for sprite in sprites {
        sprite.validate()?;
        ensure!(
            seen_sprites.insert(sprite.id),
            "GPU scene declares duplicate custom particle sprite id {}",
            sprite.id
        );
    }
    ensure!(
        emitters.len() <= MAX_PARTICLE_EMITTERS,
        "GPU scene exceeds its particle emitter limit"
    );
    let mut alive = 0_u32;
    for emitter in emitters {
        emitter.validate()?;
        if let Some(sprite_id) = emitter.custom_sprite {
            ensure!(
                seen_sprites.contains(&sprite_id),
                "particle emitter references undefined custom particle sprite id {sprite_id}"
            );
        }
        alive = alive.saturating_add(emitter.capacity());
    }
    ensure!(
        alive <= MAX_SCENE_PARTICLES,
        "GPU scene could have too many particles alive at once"
    );
    Ok(())
}
